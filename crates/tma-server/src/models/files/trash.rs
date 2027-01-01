//! The trash: soft delete of whole trees, restore (with clash renames),
//! permanent deletion in bounded batches, and expiry after 15 days.

use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};

use crate::jobs::{JobQueue, queues};

const DELETED: &str = "deleted-files";

/// Move items and their subtrees to the trash; returns every trashed id.
pub async fn trash(pool: &PgPool, ids: &[String], owner: &str) -> anyhow::Result<Vec<String>> {
    let mut tx = pool.begin().await?;
    // First, so something being added to one of these folders is seen and goes along.
    super::crud::lock_account(&mut tx, owner).await?;
    let trashed = sqlx::query_scalar(
        "WITH RECURSIVE sub(id, visited) AS (
           SELECT id, ARRAY[id] FROM files WHERE id = ANY($1::text[]) AND user_id = $2 AND deleted_at IS NULL
           UNION ALL
           SELECT child.id, sub.visited || child.id FROM files child JOIN sub ON child.parent_id = sub.id
            WHERE child.user_id = $2 AND child.deleted_at IS NULL AND NOT child.id = ANY(sub.visited)
         )
         UPDATE files SET deleted_at = NOW() WHERE user_id = $2 AND id IN (SELECT id FROM sub) RETURNING id",
    )
    .bind(ids)
    .bind(owner)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(trashed)
}

/// Share tokens of every share that includes any of these items.
pub async fn shares_containing(pool: &PgPool, ids: &[String]) -> anyhow::Result<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar("SELECT DISTINCT share_id FROM share_link_files WHERE file_id = ANY($1::text[])")
        .bind(ids)
        .fetch_all(pool)
        .await?)
}

/// Items in the selected trees (live or trashed), or the whole trash.
pub async fn count_tree(
    pool: &PgPool,
    ids: &[String],
    owner: &str,
    deleted: bool,
    all_trash: bool,
) -> anyhow::Result<i64> {
    if all_trash {
        return Ok(sqlx::query_scalar("SELECT COUNT(*) FROM files WHERE user_id = $1 AND deleted_at IS NOT NULL")
            .bind(owner)
            .fetch_one(pool)
            .await?);
    }
    Ok(sqlx::query_scalar(
        "WITH RECURSIVE sub(id, visited) AS (
           SELECT f.id, ARRAY[f.id] FROM files f WHERE f.user_id = $2 AND f.id = ANY($1::text[])
              AND (($3 AND f.deleted_at IS NOT NULL) OR (NOT $3 AND f.deleted_at IS NULL))
           UNION ALL
           SELECT child.id, sub.visited || child.id FROM files child JOIN sub ON child.parent_id = sub.id
            WHERE child.user_id = $2 AND (($3 AND child.deleted_at IS NOT NULL) OR (NOT $3 AND child.deleted_at IS NULL))
              AND NOT child.id = ANY(sub.visited)
         ) SELECT COUNT(DISTINCT id) FROM sub",
    )
    .bind(ids)
    .bind(owner)
    .bind(deleted)
    .fetch_one(pool)
    .await?)
}

/// Restore trees to where they were (or the root when that folder is gone),
/// renaming any item whose name is now taken.
/// Returns how many came back and the shares some of them joined.
pub async fn restore(pool: &PgPool, ids: &[String], owner: &str) -> anyhow::Result<(i64, Vec<String>)> {
    let mut tx = pool.begin().await?;
    super::crud::lock_account(&mut tx, owner).await?;
    sqlx::query(
        "CREATE TEMP TABLE restore_stage ON COMMIT DROP AS
         WITH RECURSIVE sub(id, name, parent_id, deleted_at, depth, visited) AS (
           SELECT id, name, parent_id, deleted_at, 0, ARRAY[id] FROM files WHERE id = ANY($1::text[]) AND user_id = $2 AND deleted_at IS NOT NULL
           UNION ALL
           SELECT child.id, child.name, child.parent_id, child.deleted_at, sub.depth + 1, sub.visited || child.id
             FROM files child JOIN sub ON child.parent_id = sub.id
            WHERE child.user_id = $2 AND child.deleted_at IS NOT NULL AND NOT child.id = ANY(sub.visited)
         )
         SELECT DISTINCT ON (id) id, name, parent_id, deleted_at, depth, NULL::text AS new_parent_id, NULL::text AS new_name
           FROM sub ORDER BY id, depth",
    )
    .bind(ids)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    let staged: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM restore_stage").fetch_one(&mut *tx).await?;
    if staged == 0 {
        tx.commit().await?;
        return Ok((0, Vec::new()));
    }
    sqlx::query(
        "UPDATE restore_stage stage SET new_parent_id = CASE
           WHEN stage.parent_id IS NULL THEN NULL
           WHEN EXISTS (SELECT 1 FROM restore_stage parent WHERE parent.id = stage.parent_id) THEN stage.parent_id
           WHEN EXISTS (SELECT 1 FROM files parent WHERE parent.id = stage.parent_id AND parent.user_id = $1 AND parent.deleted_at IS NULL)
             THEN stage.parent_id
           ELSE NULL END",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        // Each side is read once: compared row by row, a folder of 20,000 items took over a minute.
        "UPDATE restore_stage stage
            SET new_name = CASE WHEN named.taken
                  THEN left(stage.name, 225) || ' (restored-' || stage.id || ')' ELSE stage.name END
           FROM (WITH active AS (
                   SELECT DISTINCT COALESCE(parent_id, '') AS parent, lower(name) AS name FROM files
                    WHERE user_id = $1 AND deleted_at IS NULL
                      AND (parent_id IS NULL OR parent_id IN (SELECT DISTINCT new_parent_id FROM restore_stage)))
                 SELECT s.id, active.name IS NOT NULL
                          OR row_number() OVER (PARTITION BY s.new_parent_id, lower(s.name) ORDER BY s.id) > 1 AS taken
                   FROM restore_stage s
                   LEFT JOIN active ON active.parent = COALESCE(s.new_parent_id, '') AND active.name = lower(s.name)
                ) named
          WHERE named.id = stage.id",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE files AS f SET deleted_at = NULL, parent_id = stage.new_parent_id, name = stage.new_name
           FROM restore_stage stage WHERE f.id = stage.id AND f.user_id = $1",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    let moved: Vec<String> =
        sqlx::query_scalar("SELECT id FROM restore_stage WHERE new_parent_id IS DISTINCT FROM parent_id")
            .fetch_all(&mut *tx)
            .await?;
    crate::models::shares::leave_old_shares(&mut tx, &moved, owner).await?;
    let joined = join_newer_shares(&mut tx, owner).await?;
    tx.commit().await?;
    Ok((staged, joined))
}

/// Add what `restore` brings back to the shares its folder got while it was in the trash, be that
/// folder restored with it or there already. An older share it is not in is one it was taken out
/// of, and stays so, with all it holds. Returns the shares joined.
async fn join_newer_shares(tx: &mut Transaction<'_, Postgres>, owner: &str) -> anyhow::Result<Vec<String>> {
    let joined: Vec<(String, String)> = sqlx::query_as(
        "WITH RECURSIVE inside(share_id, id, since) AS (
           SELECT slf.share_id, folder.id, GREATEST(sl.created_at, folder.shared_at) FROM files folder
             JOIN share_link_files slf ON slf.file_id = folder.id
             JOIN share_links sl ON sl.id = slf.share_id AND sl.user_id = $1
            WHERE folder.id IN (SELECT DISTINCT new_parent_id FROM restore_stage)
           UNION ALL
           SELECT inside.share_id, child.id, inside.since FROM restore_stage child
             JOIN inside ON child.new_parent_id = inside.id
            WHERE inside.since > child.deleted_at
              AND NOT EXISTS (SELECT 1 FROM share_link_files slf
                               WHERE slf.share_id = inside.share_id AND slf.file_id = child.id)
         )
         INSERT INTO share_link_files(share_id, file_id)
         SELECT share_id, id FROM inside ON CONFLICT DO NOTHING RETURNING share_id, file_id",
    )
    .bind(owner)
    .fetch_all(&mut **tx)
    .await?;
    let (mut shares, files): (Vec<String>, Vec<String>) = joined.into_iter().unzip();
    if !files.is_empty() {
        sqlx::query(
            "UPDATE files SET shared = TRUE, shared_at = COALESCE(shared_at, NOW()) WHERE id = ANY($1::text[])",
        )
        .bind(&files)
        .execute(&mut **tx)
        .await?;
    }
    shares.sort();
    shares.dedup();
    Ok(shares)
}

/// Queue the objects of deleted or replaced rows for deletion, in the transaction that changes
/// the rows: whichever way it ends, no row is left without its bytes and no bytes are forgotten.
pub(super) async fn queue_objects(
    tx: &mut Transaction<'_, Postgres>,
    paths: Vec<Option<String>>,
    reason: &str,
) -> anyhow::Result<()> {
    let keys: Vec<String> = paths.into_iter().flatten().collect();
    if !keys.is_empty() {
        let job = json!({ "keys": keys, "reason": reason });
        JobQueue::send_with(&mut **tx, queues::OBJECT_CLEANUP, job, None, 0).await?;
    }
    Ok(())
}

/// Permanently delete trashed trees (or the whole trash), deepest rows first. Only what
/// is still in the trash goes: it may be restored while this waits or works.
pub async fn delete_forever(pool: &PgPool, ids: &[String], owner: &str, all_trash: bool) -> anyhow::Result<i64> {
    let mut conn = pool.acquire().await?;
    sqlx::query("DROP TABLE IF EXISTS delete_stage").execute(&mut *conn).await?;
    sqlx::query(
        "CREATE TEMP TABLE delete_stage ON COMMIT PRESERVE ROWS AS
         WITH RECURSIVE sub(id, depth, visited) AS (
           SELECT f.id, 0, ARRAY[f.id] FROM files f
            WHERE f.user_id = $2 AND f.deleted_at IS NOT NULL
              AND (($3 AND NOT EXISTS (SELECT 1 FROM files parent WHERE parent.id = f.parent_id AND parent.user_id = $2 AND parent.deleted_at IS NOT NULL))
                   OR (NOT $3 AND f.id = ANY($1::text[])))
           UNION ALL
           SELECT child.id, sub.depth + 1, sub.visited || child.id
             FROM files child JOIN sub ON child.parent_id = sub.id
            WHERE child.user_id = $2 AND child.deleted_at IS NOT NULL AND NOT child.id = ANY(sub.visited)
         )
         SELECT DISTINCT ON (id) id, depth FROM sub ORDER BY id, depth DESC",
    )
    .bind(ids)
    .bind(owner)
    .bind(all_trash)
    .execute(&mut *conn)
    .await?;
    let result = async {
        sqlx::query("CREATE INDEX delete_stage_depth_idx ON delete_stage(depth DESC, id)").execute(&mut *conn).await?;
        let mut total = 0i64;
        loop {
            let batch: Vec<String> =
                sqlx::query_scalar("SELECT id FROM delete_stage ORDER BY depth DESC, id LIMIT 4000")
                    .fetch_all(&mut *conn)
                    .await?;
            if batch.is_empty() {
                break;
            }
            let mut tx = sqlx::Connection::begin(&mut *conn).await?;
            super::crud::lock_account(&mut tx, owner).await?;
            // A folder that still holds something stays, and so does every folder above it.
            let paths: Vec<Option<String>> = sqlx::query_scalar(
                "WITH RECURSIVE held(id) AS (
                   SELECT child.parent_id FROM files child WHERE child.parent_id = ANY($1::text[])
                      AND (child.deleted_at IS NULL OR NOT child.id = ANY($1::text[]))
                   UNION
                   SELECT f.parent_id FROM files f JOIN held ON f.id = held.id WHERE f.parent_id = ANY($1::text[])
                 )
                 DELETE FROM files f WHERE f.id = ANY($1::text[]) AND f.user_id = $2 AND f.deleted_at IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM held WHERE held.id = f.id)
                 RETURNING f.path",
            )
            .bind(&batch)
            .bind(owner)
            .fetch_all(&mut *tx)
            .await?;
            total += paths.len() as i64;
            queue_objects(&mut tx, paths, DELETED).await?;
            sqlx::query("DELETE FROM delete_stage WHERE id = ANY($1::text[])").bind(&batch).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        anyhow::Ok(total)
    }
    .await;
    let _ = sqlx::query("DROP TABLE IF EXISTS delete_stage").execute(&mut *conn).await;
    result
}

/// Up to 500 files, or empty folders, past their time in the trash, with their accounts locked.
async fn expired_items(tx: &mut Transaction<'_, Postgres>, kind: &str) -> anyhow::Result<Vec<String>> {
    let expired: Vec<(String, String)> = sqlx::query_as(
        "SELECT f.id, f.user_id FROM files f WHERE f.type = $1 AND f.deleted_at < NOW() - INTERVAL '15 days'
            AND (f.type = 'file' OR NOT EXISTS (SELECT 1 FROM files child WHERE child.parent_id = f.id))
          ORDER BY f.deleted_at, f.id LIMIT 500",
    )
    .bind(kind)
    .fetch_all(&mut **tx)
    .await?;
    let (ids, owners): (Vec<String>, Vec<String>) = expired.into_iter().unzip();
    super::crud::lock_accounts(tx, &owners).await?;
    Ok(ids)
}

/// One slice of expired-trash cleanup (15 days); `has_more` asks for another slice.
pub async fn cleanup_expired(pool: &PgPool) -> anyhow::Result<(i64, i64, bool)> {
    let started = std::time::Instant::now();
    let max_runtime = std::time::Duration::from_secs(45 * 60);
    let (mut files, mut folders, mut batches) = (0i64, 0i64, 0);
    while batches < 100 && started.elapsed() < max_runtime {
        let mut tx = pool.begin().await?;
        let expired = expired_items(&mut tx, "file").await?;
        let paths: Vec<Option<String>> = sqlx::query_scalar(
            "DELETE FROM files WHERE id = ANY($1::text[]) AND deleted_at < NOW() - INTERVAL '15 days' RETURNING path",
        )
        .bind(&expired)
        .fetch_all(&mut *tx)
        .await?;
        files += paths.len() as i64;
        queue_objects(&mut tx, paths, DELETED).await?;
        tx.commit().await?;
        batches += 1;
        if expired.len() < 500 {
            break;
        }
    }
    // Folders go only once empty, so a cascade can never take a row whose object was not deleted.
    while batches < 100 && started.elapsed() < max_runtime {
        let mut tx = pool.begin().await?;
        let expired = expired_items(&mut tx, "folder").await?;
        let deleted = sqlx::query(
            "DELETE FROM files f WHERE f.id = ANY($1::text[]) AND f.deleted_at < NOW() - INTERVAL '15 days'
                AND NOT EXISTS (SELECT 1 FROM files child WHERE child.parent_id = f.id)",
        )
        .bind(&expired)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64;
        tx.commit().await?;
        folders += deleted;
        batches += 1;
        // Each pass empties the folders above, down to a pass that finds none.
        if deleted == 0 {
            break;
        }
    }
    let has_more = batches >= 100 || started.elapsed() >= max_runtime;
    tracing::info!(files, folders, batches, has_more, "[Trash] Cleanup slice completed");
    Ok((files, folders, has_more))
}
