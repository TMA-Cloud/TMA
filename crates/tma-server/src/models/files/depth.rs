//! How deep folders may nest. Every change walks the folders above it and every
//! listing of a tree the ones below, so a chain without end slows them all.

use sqlx::{Postgres, Transaction};

use crate::error::DomainError;

pub const MAX_DEPTH: i64 = 100;

/// Refuse to put folders `levels` deep under `parent` when that passes `MAX_DEPTH`.
pub async fn check(tx: &mut Transaction<'_, Postgres>, parent: Option<&str>, levels: i64) -> anyhow::Result<()> {
    if levels == 0 {
        return Ok(());
    }
    let above: i64 = match parent {
        None => 0,
        Some(parent) => {
            sqlx::query_scalar(
                "WITH RECURSIVE up(id, parent_id, visited) AS (
                   SELECT id, parent_id, ARRAY[id] FROM files WHERE id = $1
                   UNION ALL
                   SELECT f.id, f.parent_id, up.visited || f.id FROM files f JOIN up ON f.id = up.parent_id
                    WHERE NOT f.id = ANY(up.visited)
                 ) SELECT COUNT(*) FROM up",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?
        }
    };
    if above + levels > MAX_DEPTH {
        return Err(DomainError::BadRequest(format!("Folders can be at most {MAX_DEPTH} levels deep")).into());
    }
    Ok(())
}

/// The levels of folders in the deepest of these live trees; a file adds none. One that lies
/// inside another is a tree of its own: they are moved side by side.
pub async fn levels(tx: &mut Transaction<'_, Postgres>, ids: &[String], owner: &str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "WITH RECURSIVE down(id, level, visited) AS (
           SELECT id, 1::bigint, ARRAY[id] FROM files
            WHERE id = ANY($1::text[]) AND user_id = $2 AND type = 'folder' AND deleted_at IS NULL
           UNION ALL
           SELECT f.id, down.level + 1, down.visited || f.id FROM files f JOIN down ON f.parent_id = down.id
            WHERE f.user_id = $2 AND f.type = 'folder' AND f.deleted_at IS NULL AND NOT f.id = ANY(down.visited || $1::text[])
         ) SELECT COALESCE(MAX(level), 0) FROM down",
    )
    .bind(ids)
    .bind(owner)
    .fetch_one(&mut **tx)
    .await?)
}
