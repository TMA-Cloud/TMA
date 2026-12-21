//! Cron schedules: the worker enqueues one job per due occurrence. Claiming a
//! schedule row with SKIP LOCKED makes two workers fire each occurrence once.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::{JobQueue, queues};
use crate::db::ToSqlx;

/// Maintenance tasks and their (UTC) crontab lines, spread so they never pile up.
pub const MAINTENANCE: [(&str, &str); 10] = [
    ("cleanup-expired-trash", "0 2 * * *"),
    ("cleanup-audit-log", "40 3 * * *"),
    ("cleanup-old-sessions", "20 4 * * *"),
    ("cleanup-file-operation-results", "50 4 * * *"),
    ("cleanup-bulk-import-manifests", "25 5 * * *"),
    ("cleanup-file-changes", "35 5 * * *"),
    ("reconcile-folder-aggregates", "15 1 * * Sun"),
    ("cleanup-expired-share-links", "10 6 * * Sun"),
    ("cleanup-client-heartbeats", "7 * * * *"),
    ("cleanup-storage-reservations", "37 * * * *"),
];

/// A five-field crontab line (day names allowed; times in UTC).
fn parse(cron: &str) -> Option<croner::Cron> {
    cron.parse().ok()
}

/// The first occurrence after `after`.
pub fn next_after(cron: &str, after: Timestamp) -> Option<Timestamp> {
    let after = after.to_zoned_datetime(TimeZone::UTC);
    parse(cron)?.find_next_occurrence(&after, false).ok().map(|at| at.timestamp())
}

/// Register the built-in maintenance schedules (idempotent).
pub async fn register_maintenance(queue: &JobQueue) -> anyhow::Result<()> {
    for (task, cron) in MAINTENANCE {
        queue.schedule(task, queues::MAINTENANCE, cron, json!({ "task": task })).await?;
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct ScheduleRow {
    name: String,
    queue: String,
    cron: String,
    data: Value,
    #[sqlx(try_from = "crate::db::OptTs")]
    last_run_at: Option<Timestamp>,
    #[sqlx(try_from = "crate::db::Ts")]
    created_at: Timestamp,
}

/// Whether `row`'s next occurrence has come by `now`.
fn is_due(row: &ScheduleRow, now: Timestamp) -> bool {
    match next_after(&row.cron, row.last_run_at.unwrap_or(row.created_at)) {
        Some(due) => due <= now,
        None => {
            tracing::warn!(name = %row.name, cron = %row.cron, "Invalid cron schedule");
            false
        }
    }
}

/// Enqueue every schedule whose next occurrence has come; returns how many fired.
/// Rows are read without locks and only a due one is locked and checked again:
/// locking them all on every tick wrote to the table while nothing was due.
pub async fn fire_due(pool: &PgPool, queue: &JobQueue) -> anyhow::Result<usize> {
    let now = Timestamp::now();
    let rows =
        sqlx::query_as::<_, ScheduleRow>("SELECT name, queue, cron, data, last_run_at, created_at FROM job_schedules")
            .fetch_all(pool)
            .await?;
    let mut fired = 0;
    for name in rows.iter().filter(|r| is_due(r, now)).map(|r| &r.name) {
        let mut tx = pool.begin().await?;
        let locked = sqlx::query_as::<_, ScheduleRow>(
            "SELECT name, queue, cron, data, last_run_at, created_at FROM job_schedules
              WHERE name = $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(name)
        .fetch_optional(&mut *tx)
        .await?;
        // Another worker holds it, or fired it after the read above.
        let Some(row) = locked.filter(|r| is_due(r, now)) else { continue };
        // Missed occurrences collapse into one run; the key keeps a slow job from stacking.
        queue.send_unique(&row.queue, row.data.clone(), &row.name).await?;
        sqlx::query("UPDATE job_schedules SET last_run_at = $2 WHERE name = $1")
            .bind(&row.name)
            .bind(now.to_sqlx())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        fired += 1;
    }
    Ok(fired)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crontab_lines() {
        for (_, cron) in MAINTENANCE {
            assert!(parse(cron).is_some(), "{cron}");
        }
        let at = |s: &str| s.parse::<Timestamp>().ok();
        let from = at("2026-01-01T01:00:00Z").unwrap();
        assert_eq!(next_after("0 2 * * *", from), at("2026-01-01T02:00:00Z"));
        assert_eq!(next_after("*/5 * * * *", from), at("2026-01-01T01:05:00Z"));
        // Day names, and an occurrence exactly at `after` is not the next one.
        assert_eq!(next_after("15 1 * * Sun", from), at("2026-01-04T01:15:00Z"));
        assert_eq!(next_after("0 1 * * *", from), at("2026-01-02T01:00:00Z"));
    }
}
