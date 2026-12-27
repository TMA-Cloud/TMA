//! The durable background job queue in Postgres (migration 055). A job is
//! committed with the request that created it; workers claim rows with
//! FOR UPDATE SKIP LOCKED and are woken by NOTIFY. A singleton key keeps one
//! account's file operations in strict FIFO order and de-duplicates schedules.

pub mod handlers;
pub mod schedule;
pub mod worker;

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::{ApiError, DomainError};

pub const NOTIFY_CHANNEL: &str = "tma_jobs";
/// A worker not heard of for this long is taken for dead; it says it is alive every 20 seconds.
const SILENT_SECONDS: f64 = 120.0;

pub mod queues {
    pub const MAINTENANCE: &str = "background-maintenance";
    pub const ONLYOFFICE_FORCESAVE: &str = "onlyoffice-forcesave";
    pub const ORPHANS: &str = "orphan-maintenance";
    pub const FILE_OPERATIONS: &str = "account-file-operations";
    pub const OBJECT_CLEANUP: &str = "object-cleanup";
    pub const SHARE_LINKING: &str = "share-linking";
    pub const ALL: [&str; 6] =
        [MAINTENANCE, ONLYOFFICE_FORCESAVE, ORPHANS, FILE_OPERATIONS, OBJECT_CLEANUP, SHARE_LINKING];
}

/// Retry and retention policy of a queue.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub retry_limit: i32,
    pub retry_delay: i32,
    pub backoff: bool,
    pub retry_delay_max: i32,
    pub expire_seconds: i32,
    pub keep_seconds: i32,
    /// Jobs worked at once by one worker process.
    pub concurrency: usize,
}

pub fn policy(queue: &str) -> Policy {
    const DAY: i32 = 86_400;
    match queue {
        queues::MAINTENANCE => Policy {
            retry_limit: 3,
            retry_delay: 60,
            backoff: true,
            retry_delay_max: 3600,
            expire_seconds: 3600,
            keep_seconds: 7 * DAY,
            concurrency: 1,
        },
        queues::ONLYOFFICE_FORCESAVE => Policy {
            retry_limit: 3,
            retry_delay: 60,
            backoff: true,
            retry_delay_max: 3600,
            expire_seconds: 300,
            keep_seconds: DAY,
            concurrency: 4,
        },
        queues::ORPHANS => Policy {
            retry_limit: 2,
            retry_delay: 60,
            backoff: true,
            retry_delay_max: 3600,
            expire_seconds: 3600,
            keep_seconds: DAY,
            concurrency: 1,
        },
        queues::FILE_OPERATIONS => Policy {
            retry_limit: 3,
            retry_delay: 30,
            backoff: true,
            retry_delay_max: 1800,
            expire_seconds: 6 * 3600,
            keep_seconds: DAY,
            concurrency: 4,
        },
        queues::SHARE_LINKING => Policy {
            retry_limit: 5,
            retry_delay: 15,
            backoff: true,
            retry_delay_max: 900,
            expire_seconds: 900,
            keep_seconds: 3600,
            concurrency: 4,
        },
        // What its keys name is in no table any more, so it tries for two weeks before it gives up.
        queues::OBJECT_CLEANUP => Policy {
            retry_limit: 340,
            retry_delay: 30,
            backoff: true,
            retry_delay_max: 3600,
            expire_seconds: 1800,
            keep_seconds: 30 * DAY,
            concurrency: 4,
        },
        _ => Policy {
            retry_limit: 5,
            retry_delay: 30,
            backoff: true,
            retry_delay_max: 3600,
            expire_seconds: 1800,
            keep_seconds: DAY,
            concurrency: 4,
        },
    }
}

/// A claimed job.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Job {
    pub id: Uuid,
    pub queue: String,
    pub data: Value,
    pub retry_count: i32,
}

/// A job's state as reported to the client that queued it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct JobState {
    pub id: Uuid,
    pub state: String,
    pub data: Value,
    /// The result, or the `DomainError` that refused the job.
    pub output: Option<Value>,
    pub error: Option<String>,
}

impl JobState {
    /// What to answer about a job that failed: the reason it was refused, else only `message`.
    pub fn failure(self, message: &str) -> ApiError {
        match self.output.and_then(|o| serde_json::from_value::<DomainError>(o).ok()) {
            Some(refusal) => refusal.into(),
            None => ApiError::internal_msg(message, self.error.unwrap_or_default()),
        }
    }
}

#[derive(Clone)]
pub struct JobQueue {
    pool: PgPool,
}

/// Retry with (exponential) backoff, or give up, whichever active jobs `which` names.
/// Checked again once a row is free, so a job heard of or finished meanwhile stays as it is.
fn failing(which: &str) -> String {
    format!(
        "WITH done AS (
           UPDATE job_queue SET
             state = CASE WHEN $3 AND retry_count < retry_limit THEN 'created' ELSE 'failed' END,
             completed_at = CASE WHEN $3 AND retry_count < retry_limit THEN NULL ELSE NOW() END,
             start_after = NOW() + make_interval(secs => LEAST(retry_delay_max_seconds,
               CASE WHEN retry_backoff THEN retry_delay_seconds * POWER(2, retry_count) ELSE retry_delay_seconds END)),
             retry_count = retry_count + 1,
             started_at = NULL,
             heartbeat_at = NULL,
             error = $1,
             output = $4
           WHERE state = 'active' AND ({which})
           RETURNING queue, singleton_key
         ) SELECT CASE WHEN singleton_key IS NOT NULL THEN pg_notify($2, queue)::text END FROM done"
    )
}

impl JobQueue {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Queue a job; it is durable once this returns.
    pub async fn send(
        &self,
        queue: &str,
        data: Value,
        singleton_key: Option<&str>,
        delay_secs: i64,
    ) -> anyhow::Result<Uuid> {
        Self::send_with(&self.pool, queue, data, singleton_key, delay_secs).await
    }

    /// Queue a job in the caller's transaction, so it exists only if that commits.
    pub async fn send_with<'e, E: sqlx::PgExecutor<'e>>(
        db: E,
        queue: &str,
        data: Value,
        singleton_key: Option<&str>,
        delay_secs: i64,
    ) -> anyhow::Result<Uuid> {
        let p = policy(queue);
        let id = Uuid::new_v4();
        sqlx::query(
            "WITH queued AS (
               INSERT INTO job_queue (id, queue, data, singleton_key, retry_limit, retry_delay_seconds, retry_backoff,
                 retry_delay_max_seconds, expire_seconds, keep_seconds, start_after)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, NOW() + make_interval(secs => $11))
               RETURNING queue
             ) SELECT pg_notify($12, queue) FROM queued",
        )
        .bind(id)
        .bind(queue)
        .bind(&data)
        .bind(singleton_key)
        .bind(p.retry_limit)
        .bind(p.retry_delay)
        .bind(p.backoff)
        .bind(p.retry_delay_max)
        .bind(p.expire_seconds)
        .bind(p.keep_seconds)
        .bind(delay_secs as f64)
        .bind(NOTIFY_CHANNEL)
        .execute(db)
        .await?;
        Ok(id)
    }

    /// Queue a job unless one with the same key is already waiting or running.
    pub async fn send_unique(&self, queue: &str, data: Value, key: &str) -> anyhow::Result<Option<Uuid>> {
        let busy: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM job_queue WHERE queue = $1 AND singleton_key = $2 AND state IN ('created', 'active') LIMIT 1",
        )
        .bind(queue)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        if busy.is_some() {
            return Ok(None);
        }
        Ok(Some(self.send(queue, data, Some(key), 0).await?))
    }

    pub async fn get(&self, queue: &str, id: Uuid) -> anyhow::Result<Option<JobState>> {
        Ok(sqlx::query_as::<_, JobState>(
            "SELECT id, state, data, output, error FROM job_queue WHERE id = $1 AND queue = $2",
        )
        .bind(id)
        .bind(queue)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Claim up to `limit` ready jobs. A keyed job is only ready when no job with
    /// its key is active and no older job with its key is still waiting.
    pub async fn claim(&self, queue: &str, limit: i64) -> anyhow::Result<Vec<Job>> {
        Ok(sqlx::query_as::<_, Job>(
            "WITH next AS (
               SELECT j.id FROM job_queue j
                WHERE j.queue = $1 AND j.state = 'created' AND j.start_after <= NOW()
                  AND (j.singleton_key IS NULL OR NOT EXISTS (
                        SELECT 1 FROM job_queue o
                         WHERE o.queue = j.queue AND o.singleton_key = j.singleton_key
                           AND (o.state = 'active' OR (o.state = 'created' AND o.created_at < j.created_at))))
                ORDER BY j.created_at
                LIMIT $2
                FOR UPDATE SKIP LOCKED
             )
             UPDATE job_queue SET state = 'active', started_at = NOW(), heartbeat_at = NOW()
               FROM next WHERE job_queue.id = next.id
             RETURNING job_queue.id, job_queue.queue, job_queue.data, job_queue.retry_count",
        )
        .bind(queue)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Say that this worker still works on `job`; false once it is no longer its own.
    pub async fn beat(&self, job: &Job) -> anyhow::Result<bool> {
        // Every new attempt counts one more retry, so the pair names this one.
        let beat = sqlx::query(
            "UPDATE job_queue SET heartbeat_at = NOW() WHERE id = $1 AND state = 'active' AND retry_count = $2",
        )
        .bind(job.id)
        .bind(job.retry_count)
        .execute(&self.pool)
        .await?;
        Ok(beat.rows_affected() == 1)
    }

    /// Like `fail`, this leaves a job alone that another attempt has taken over.
    pub async fn complete(&self, job: &Job, output: Option<Value>) -> anyhow::Result<()> {
        sqlx::query(
            "WITH done AS (
               UPDATE job_queue SET state = 'completed', completed_at = NOW(), output = $2, error = NULL
                WHERE id = $1 AND state = 'active' AND retry_count = $4
               RETURNING queue, singleton_key
             ) SELECT pg_notify($3, queue) FROM done WHERE singleton_key IS NOT NULL",
        )
        .bind(job.id)
        .bind(output)
        .bind(NOTIFY_CHANNEL)
        .bind(job.retry_count)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Retry with (exponential) backoff, or mark the job failed when it was
    /// refused for good or retries run out.
    pub async fn fail(&self, job: &Job, error: &str, refusal: Option<&DomainError>) -> anyhow::Result<()> {
        sqlx::query(sqlx::AssertSqlSafe(failing("id = $5 AND retry_count = $6")))
            .bind(error)
            .bind(NOTIFY_CHANNEL)
            .bind(refusal.is_none())
            .bind(refusal.map(serde_json::to_value).transpose()?)
            .bind(job.id)
            .bind(job.retry_count)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// When the next delayed job of `queue` comes due; new and unblocked jobs announce themselves.
    pub async fn next_due(&self, queue: &str) -> anyhow::Result<Option<jiff::Timestamp>> {
        let due: Option<crate::db::Ts> = sqlx::query_scalar(
            "SELECT MIN(start_after) FROM job_queue WHERE queue = $1 AND state = 'created' AND start_after > NOW()",
        )
        .bind(queue)
        .fetch_one(&self.pool)
        .await?;
        Ok(due.map(crate::db::Ts::to_jiff))
    }

    /// Jobs whose worker went silent (it was killed), or that ran past their expiry, go back to waiting.
    pub async fn expire_stale(&self) -> anyhow::Result<u64> {
        let stale = failing(
            "started_at < NOW() - make_interval(secs => expire_seconds)
             OR heartbeat_at < NOW() - make_interval(secs => $5)",
        );
        let expired = sqlx::query(sqlx::AssertSqlSafe(stale))
            .bind("job expired")
            .bind(NOTIFY_CHANNEL)
            .bind(true)
            .bind(None::<Value>)
            .bind(SILENT_SECONDS)
            .fetch_all(&self.pool)
            .await?;
        Ok(expired.len() as u64)
    }

    /// Drop finished rows past their retention.
    pub async fn purge_finished(&self) -> anyhow::Result<u64> {
        Ok(sqlx::query(
            "DELETE FROM job_queue WHERE state IN ('completed', 'failed', 'cancelled')
               AND completed_at < NOW() - make_interval(secs => keep_seconds)",
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// Waiting and failed counts per queue, for the metrics endpoint.
    pub async fn depths(&self) -> anyhow::Result<Vec<(String, String, i64)>> {
        Ok(sqlx::query_as(
            "SELECT queue, state, COUNT(*) FROM job_queue WHERE state IN ('created', 'failed') GROUP BY queue, state",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Create or replace a cron schedule.
    pub async fn schedule(&self, name: &str, queue: &str, cron: &str, data: Value) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO job_schedules (name, queue, cron, data) VALUES ($1, $2, $3, $4)
             ON CONFLICT (name) DO UPDATE SET queue = EXCLUDED.queue, cron = EXCLUDED.cron, data = EXCLUDED.data, updated_at = NOW()",
        )
        .bind(name)
        .bind(queue)
        .bind(cron)
        .bind(&data)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn unschedule(&self, name: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM job_schedules WHERE name = $1").bind(name).execute(&self.pool).await?;
        Ok(())
    }
}
