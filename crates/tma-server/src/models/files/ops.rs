//! Moving and copying trees. A move re-parents rows (name clashes keep both);
//! a copy plans the tree in one recursive read, copies objects server-side in
//! the bucket, then inserts every row in one transaction.

use std::collections::{HashMap, HashSet};

use sqlx::{PgPool, Postgres, Transaction};

use super::{allocate_name, assert_live_folders, clash_pattern};
use crate::error::DomainError;
use crate::jobs::{JobQueue, queues};
use crate::models::shares;
use crate::storage::Storage;

/// A free name in the target folder for each incoming item, in order; files and
/// folders are de-duplicated against their own type, as uploads are.
async fn allocate_target_names(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    parent: Option<&str>,
    items: &[(Option<String>, String, String)],
) -> anyhow::Result<Vec<String>> {
    let idx: Vec<i32> = (0..items.len() as i32).collect();
    let desired: Vec<&str> = items.iter().map(|(_, n, _)| n.as_str()).collect();
    let patterns: Vec<String> = items.iter().map(|(_, n, t)| clash_pattern(n, t == "file")).collect();
    let types: Vec<&str> = items.iter().map(|(_, _, t)| t.as_str()).collect();
    let exclude: Vec<&str> = items.iter().filter_map(|(id, _, _)| id.as_deref()).collect();
    let occupied: Vec<(i32, String)> = sqlx::query_as(
        r"WITH requested(idx, desired, pattern, type) AS (SELECT * FROM unnest($1::int[], $2::text[], $3::text[], $4::text[]))
          SELECT requested.idx, f.name FROM requested JOIN files f
            ON f.user_id = $5 AND f.parent_id IS NOT DISTINCT FROM $6 AND f.type = requested.type AND f.deleted_at IS NULL
           AND NOT f.id = ANY($7::text[])
           AND (LOWER(f.name) = LOWER(requested.desired) OR LOWER(f.name) LIKE LOWER(requested.pattern) ESCAPE '\')",
    )
    .bind(&idx)
    .bind(&desired)
    .bind(&patterns)
    .bind(&types)
    .bind(owner)
    .bind(parent)
    .bind(&exclude)
    .fetch_all(&mut **tx)
    .await?;
    let mut taken_by: HashMap<i32, HashSet<String>> = HashMap::new();
    for (i, name) in occupied {
        taken_by.entry(i).or_default().insert(name.to_lowercase());
    }
    let mut batch: HashMap<&str, HashSet<String>> = HashMap::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, (_, name, kind)) in items.iter().enumerate() {
        let used = batch.entry(kind.as_str()).or_default();
        let mut taken = taken_by.remove(&(i as i32)).unwrap_or_default();
        taken.extend(used.iter().cloned());
        let chosen = allocate_name(name, &taken, kind == "file")?;
        used.insert(chosen.to_lowercase());
        out.push(chosen);
    }
    Ok(out)
}

/// Move items under `parent` (root when `None`). Hierarchy changes of one
/// account are serialised across processes by an advisory lock. Returns the shares some joined.
pub async fn move_items(
    pool: &PgPool,
    ids: &[String],
    parent: Option<&str>,
    owner: &str,
) -> anyhow::Result<Vec<String>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(owner).execute(&mut *tx).await?;
    super::crud::lock_account(&mut tx, owner).await?;
    let rows: Vec<(String, Option<String>, String, String)> = sqlx::query_as(
        "SELECT id, parent_id, type, name FROM files WHERE id = ANY($1::text[]) AND user_id = $2 AND deleted_at IS NULL
          ORDER BY array_position($1::text[], id) FOR NO KEY UPDATE",
    )
    .bind(ids)
    .bind(owner)
    .fetch_all(&mut *tx)
    .await?;
    let unique: HashSet<&String> = ids.iter().collect();
    if rows.len() != unique.len() {
        return Err(DomainError::NotFound("Some items no longer exist or are in the trash".into()).into());
    }
    if let Some(target) = parent {
        let found: Option<String> = sqlx::query_scalar(
            "SELECT id FROM files WHERE id = $1 AND user_id = $2 AND type = 'folder' AND deleted_at IS NULL FOR NO KEY UPDATE",
        )
        .bind(target)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await?;
        if found.is_none() {
            return Err(DomainError::NotFound("Target folder not found".into()).into());
        }
        let cycle: Option<i32> = sqlx::query_scalar(
            "WITH RECURSIVE descendants(id, visited) AS (
               SELECT id, ARRAY[id] FROM files WHERE id = ANY($1::text[]) AND user_id = $2
               UNION ALL
               SELECT child.id, descendants.visited || child.id FROM files child JOIN descendants ON child.parent_id = descendants.id
                WHERE child.user_id = $2 AND NOT child.id = ANY(descendants.visited)
             ) SELECT 1 FROM descendants WHERE id = $3 LIMIT 1",
        )
        .bind(ids)
        .bind(owner)
        .bind(target)
        .fetch_optional(&mut *tx)
        .await?;
        if cycle.is_some() {
            return Err(DomainError::BadRequest(
                "A folder cannot be moved into itself or one of its descendants".into(),
            )
            .into());
        }
    }
    // Items already in the target stay put, like a paste back into the same folder.
    let moving: Vec<&(String, Option<String>, String, String)> =
        rows.iter().filter(|r| r.1.as_deref() != parent).collect();
    let mut joining = Vec::new();
    if !moving.is_empty() {
        let levels = super::depth::levels(&mut tx, ids, owner).await?;
        super::depth::check(&mut tx, parent, levels).await?;
        let items: Vec<(Option<String>, String, String)> =
            moving.iter().map(|r| (Some(r.0.clone()), r.3.clone(), r.2.clone())).collect();
        let names = allocate_target_names(&mut tx, owner, parent, &items).await?;
        let moved: Vec<String> = moving.iter().map(|r| r.0.clone()).collect();
        // Before the move: a share the item is already under may lack it for a reason.
        joining = shares::shares_to_join(&mut tx, &moved, parent, owner).await?;
        // One old folder per statement. A folder and something inside it in the same one would
        // count that twice in the target, where the inner row happens to come first.
        let mut by_folder: HashMap<Option<&str>, (Vec<&str>, Vec<&str>)> = HashMap::new();
        for (row, name) in moving.iter().zip(&names) {
            let (ids, new_names) = by_folder.entry(row.1.as_deref()).or_default();
            ids.push(&row.0);
            new_names.push(name);
        }
        for (ids, new_names) in by_folder.values() {
            sqlx::query(
                "UPDATE files f SET parent_id = $1, name = incoming.name FROM unnest($2::text[], $3::text[]) AS incoming(id, name)
                  WHERE f.id = incoming.id AND f.user_id = $4",
            )
            .bind(parent)
            .bind(ids)
            .bind(new_names)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        }
        shares::leave_old_shares(&mut tx, &moved, owner).await?;
        shares::join_shares(&mut tx, &joining, owner).await?;
    }
    tx.commit().await?;
    Ok(joining.into_iter().map(|(_, share)| share).collect())
}

/// Reserve quota for a long object copy without holding the account row lock during I/O. An
/// `operation` tried again replaces the reservation a killed attempt left.
async fn reserve(
    pool: &PgPool,
    owner: &str,
    bytes: i64,
    purpose: &str,
    operation: Option<uuid::Uuid>,
) -> anyhow::Result<Option<String>> {
    if bytes <= 0 {
        return Ok(None);
    }
    let id = operation.map_or_else(crate::util::generate_id, |op| op.to_string());
    let mut tx = pool.begin().await?;
    super::crud::lock_account(&mut tx, owner).await?;
    release(&mut *tx, Some(&id)).await;
    super::crud::check_quota(&mut tx, owner, bytes).await?;
    sqlx::query("INSERT INTO storage_reservations(id, user_id, bytes, purpose, expires_at) VALUES($1, $2, $3, $4, NOW() + INTERVAL '24 hours')")
        .bind(&id)
        .bind(owner)
        .bind(bytes)
        .bind(purpose)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(id))
}

async fn release<'e, E: sqlx::PgExecutor<'e>>(db: E, id: Option<&str>) {
    if let Some(id) = id {
        let _ = sqlx::query("DELETE FROM storage_reservations WHERE id = $1").bind(id).execute(db).await;
    }
}

#[derive(sqlx::FromRow)]
struct StageFile {
    source_path: Option<String>,
    new_path: Option<String>,
    size: Option<i64>,
}

/// Items one copy may make. The bytes count against the quota, but empty files and
/// folders do not, and picking a folder with what is inside it copies that twice.
const MAX_COPY: i64 = 100_000;

/// Copy items under `parent`. With an `operation` (a job and which attempt at it) the
/// copy is idempotent: a later attempt returns the IDs an earlier one committed. Each
/// attempt has object keys of its own, so one that fails deletes nothing of another's.
pub async fn copy_items(
    pool: &PgPool,
    storage: &Storage,
    ids: &[String],
    parent: Option<&str>,
    owner: &str,
    operation: Option<(uuid::Uuid, i32)>,
) -> anyhow::Result<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    if let Some((op, _)) = operation {
        let done: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT output FROM file_operation_results WHERE job_id = $1 AND user_id = $2 AND task = 'copy'",
        )
        .bind(op)
        .bind(owner)
        .fetch_optional(pool)
        .await?;
        if let Some(out) = done {
            return Ok(serde_json::from_value(out.get("ids").cloned().unwrap_or_default()).unwrap_or_default());
        }
    }
    assert_live_folders(pool, &[parent.map(String::from)], owner).await?;
    let mut conn = pool.acquire().await?;
    let seed = operation.map(|(op, _)| op.to_string());
    // One left behind when a copy was cut off mid-query, by a timeout or a shutdown.
    sqlx::query("DROP TABLE IF EXISTS copy_stage").execute(&mut *conn).await?;
    sqlx::query(
        r"CREATE TEMP TABLE copy_stage ON COMMIT PRESERVE ROWS AS
          WITH RECURSIVE tree AS (
            SELECT f.*, roots.ordinality::integer AS root_order, 0 AS depth, ARRAY[f.id]::text[] AS ancestors
              FROM unnest($1::text[]) WITH ORDINALITY AS roots(id, ordinality) JOIN files f ON f.id = roots.id
             WHERE f.user_id = $2 AND f.deleted_at IS NULL
            UNION ALL
            SELECT child.*, tree.root_order, tree.depth + 1, tree.ancestors || child.id
              FROM files child JOIN tree ON child.parent_id = tree.id
             WHERE child.user_id = $2 AND child.deleted_at IS NULL AND NOT child.id = ANY(tree.ancestors)
          ), planned AS (
            SELECT tree.*, SUBSTRING(MD5(COALESCE($3::text, RANDOM()::text) || ':' || id || ':' || root_order::text), 1, 16) AS new_id,
                   SUBSTRING(MD5(COALESCE($3::text || ':' || $5::int::text, RANDOM()::text) || ':' || id || ':' || root_order::text), 1, 16) AS new_key
              FROM tree
          )
          SELECT id AS source_id, parent_id AS source_parent_id, root_order, depth, new_id, name AS new_name, type, size, mime_type,
                 path AS source_path,
                 CASE WHEN type = 'file' THEN new_key || COALESCE(SUBSTRING(name FROM '^.+?(\.[^.]*)$'), '') ELSE NULL END AS new_path,
                 NULL::text AS new_parent_id, starred, modified, dek_wrapped, dek_kek_version
            FROM planned LIMIT $4",
    )
    .bind(ids)
    .bind(owner)
    .bind(seed)
    .bind(MAX_COPY + 1)
    .bind(operation.map(|(_, attempt)| attempt))
    .execute(&mut *conn)
    .await?;
    let result = copy_staged(pool, storage, &mut conn, parent, owner, operation).await;
    let _ = sqlx::query("DROP TABLE IF EXISTS copy_stage").execute(&mut *conn).await;
    result
}

async fn copy_staged(
    pool: &PgPool,
    storage: &Storage,
    conn: &mut sqlx::PgConnection,
    parent: Option<&str>,
    owner: &str,
    operation: Option<(uuid::Uuid, i32)>,
) -> anyhow::Result<Vec<String>> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM copy_stage").fetch_one(&mut *conn).await?;
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > MAX_COPY {
        return Err(DomainError::BadRequest(format!("A copy can hold at most {MAX_COPY} items")).into());
    }
    sqlx::query("CREATE INDEX copy_stage_parent_idx ON copy_stage(root_order, source_parent_id)")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE copy_stage child SET new_parent_id = parent.new_id FROM copy_stage parent
          WHERE child.depth > 0 AND parent.root_order = child.root_order AND parent.source_id = child.source_parent_id",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE copy_stage SET new_parent_id = $1 WHERE depth = 0").bind(parent).execute(&mut *conn).await?;
    let roots: Vec<(i32, String, String, String)> =
        sqlx::query_as("SELECT root_order, new_id, new_name, type FROM copy_stage WHERE depth = 0 ORDER BY root_order")
            .fetch_all(&mut *conn)
            .await?;
    let levels: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(depth) + 1, 0)::bigint FROM copy_stage WHERE type = 'folder'")
            .fetch_one(&mut *conn)
            .await?;
    // Before anything is stored, and once more below: the target may be moved meanwhile.
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    super::depth::check(&mut tx, parent, levels).await?;
    tx.commit().await?;
    let bytes: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(size), 0)::bigint FROM copy_stage WHERE type = 'file'")
        .fetch_one(&mut *conn)
        .await?;
    let reservation = reserve(pool, owner, bytes, "file-copy", operation.map(|(op, _)| op)).await?;

    let files = sqlx::query_as::<_, StageFile>(
        "SELECT source_path, new_path, size FROM copy_stage WHERE type = 'file' ORDER BY new_path",
    )
    .fetch_all(&mut *conn)
    .await?;
    let copied = copy_objects(storage, &files).await;
    if let Err(err) = copied {
        release(pool, reservation.as_deref()).await;
        let keys: Vec<String> = files.iter().filter_map(|f| f.new_path.clone()).collect();
        let _ = storage.delete_many(&keys).await;
        return Err(err);
    }

    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    let insert = async {
        super::crud::lock_account(&mut tx, owner).await?;
        // The target may have been trashed while the job waited in the queue.
        assert_live_folders(&mut *tx, &[parent.map(String::from)], owner).await?;
        super::depth::check(&mut tx, parent, levels).await?;
        name_copies(&mut tx, owner, parent, &roots).await?;
        sqlx::query(
            "INSERT INTO files (id, name, type, size, mime_type, path, parent_id, user_id, starred, shared, modified, dek_wrapped, dek_kek_version)
             SELECT new_id, new_name, type, size, mime_type, new_path, new_parent_id, $1, starred, FALSE, modified,
                    CASE WHEN type = 'file' THEN dek_wrapped END, CASE WHEN type = 'file' THEN dek_kek_version END
               FROM copy_stage",
        )
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        release(&mut *tx, reservation.as_deref()).await;
        let new_ids: Vec<String> = roots.iter().map(|r| r.1.clone()).collect();
        if let Some((op, attempt)) = operation {
            queue_earlier_attempts(&mut tx, op, attempt).await?;
            sqlx::query(
                "INSERT INTO file_operation_results(job_id, user_id, task, output) VALUES($1, $2, 'copy', $3) ON CONFLICT (job_id) DO NOTHING",
            )
            .bind(op)
            .bind(owner)
            .bind(serde_json::json!({ "ids": new_ids, "count": new_ids.len() }))
            .execute(&mut *tx)
            .await?;
        }
        anyhow::Ok(new_ids)
    }
    .await;
    match insert {
        Ok(ids) => {
            tx.commit().await?;
            Ok(ids)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            release(pool, reservation.as_deref()).await;
            let keys: Vec<String> = files.iter().filter_map(|f| f.new_path.clone()).collect();
            let _ = storage.delete_many(&keys).await;
            Err(err)
        }
    }
}

/// Give the staged roots (order, id, name, type) names that are free in the target. Under the
/// account's lock and only now: copying the objects took a while, in which others were taken.
async fn name_copies(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    parent: Option<&str>,
    roots: &[(i32, String, String, String)],
) -> anyhow::Result<()> {
    let items: Vec<(Option<String>, String, String)> = roots.iter().map(|r| (None, r.2.clone(), r.3.clone())).collect();
    let names = allocate_target_names(tx, owner, parent, &items).await?;
    let orders: Vec<i32> = roots.iter().map(|r| r.0).collect();
    sqlx::query(
        "UPDATE copy_stage stage SET new_name = incoming.name FROM unnest($1::int[], $2::text[]) AS incoming(root_order, name)
          WHERE stage.depth = 0 AND stage.root_order = incoming.root_order",
    )
    .bind(&orders)
    .bind(&names)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Queue what killed attempts at this copy stored; none of them can commit after this one.
async fn queue_earlier_attempts(
    tx: &mut Transaction<'_, Postgres>,
    operation: uuid::Uuid,
    attempt: i32,
) -> anyhow::Result<()> {
    if attempt < 1 {
        return Ok(());
    }
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT SUBSTRING(MD5($1::text || ':' || earlier::text || ':' || source_id || ':' || root_order::text), 1, 16)
                || SUBSTRING(new_path FROM 17)
           FROM copy_stage, generate_series(0, $2::int - 1) earlier WHERE type = 'file'",
    )
    .bind(operation.to_string())
    .bind(attempt)
    .fetch_all(&mut **tx)
    .await?;
    for keys in keys.chunks(4000) {
        let job = serde_json::json!({ "keys": keys, "reason": "copy-tried-again" });
        JobQueue::send_with(&mut **tx, queues::OBJECT_CLEANUP, job, None, 0).await?;
    }
    Ok(())
}

async fn copy_object(storage: &Storage, f: &StageFile) -> anyhow::Result<()> {
    let source = f.source_path.as_deref().ok_or_else(|| anyhow::anyhow!("Source object path is missing"))?;
    let dest = f.new_path.as_deref().ok_or_else(|| anyhow::anyhow!("Destination path is missing"))?;
    let size = crate::crypto::plaintext_size_to_ciphertext_size(f.size.unwrap_or(0).max(0) as u64);
    storage.copy(source, dest, Some(size)).await
}

/// Server-side copies at once. No bytes pass through this server, and object
/// stores take far more in parallel; 4 at a time made a 9,000-file copy take minutes.
const PARALLEL_COPIES: usize = 24;

async fn copy_objects(storage: &Storage, files: &[StageFile]) -> anyhow::Result<()> {
    use futures::StreamExt;
    // Futures are built up front: a closure returning an async block here makes the job future lose `Send`.
    let tasks: Vec<_> = files.iter().map(|f| copy_object(storage, f)).collect();
    let results: Vec<anyhow::Result<()>> =
        futures::stream::iter(tasks).buffer_unordered(PARALLEL_COPIES).collect().await;
    results.into_iter().collect()
}
