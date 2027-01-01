//! Which items a share holds: joining the shares of the folder an item is put into,
//! leaving them again, and taking whole trees out of every share.

use sqlx::{PgPool, Postgres, Transaction};

/// Take the roots' trees out of every share and delete the links to anything in them;
/// returns the tokens affected.
pub async fn unshare_roots(pool: &PgPool, roots: &[String], owner: &str) -> anyhow::Result<Vec<String>> {
    let mut tx = pool.begin().await?;
    crate::models::files::crud::lock_account(&mut tx, owner).await?;
    sqlx::query(
        "CREATE TEMP TABLE unshare_stage ON COMMIT DROP AS
         WITH RECURSIVE tree(id, visited) AS (
           SELECT id, ARRAY[id] FROM files WHERE id = ANY($1::text[]) AND user_id = $2
           UNION ALL
           SELECT child.id, tree.visited || child.id FROM files child JOIN tree ON child.parent_id = tree.id
            WHERE child.user_id = $2 AND NOT child.id = ANY(tree.visited)
         ) SELECT DISTINCT id FROM tree",
    )
    .bind(roots)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    let affected: Vec<String> = sqlx::query_scalar(
        "SELECT slf.share_id FROM share_link_files slf JOIN share_links sl ON sl.id = slf.share_id
          WHERE sl.user_id = $1 AND slf.file_id IN (SELECT id FROM unshare_stage)
         UNION SELECT id FROM share_links WHERE user_id = $1 AND file_id IN (SELECT id FROM unshare_stage)",
    )
    .bind(owner)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM share_link_files slf USING share_links sl WHERE slf.share_id = sl.id AND sl.user_id = $1
            AND slf.file_id IN (SELECT id FROM unshare_stage)",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    // A link of something inside would still show its name, and open again once that is shared anew.
    sqlx::query("DELETE FROM share_links WHERE user_id = $1 AND file_id IN (SELECT id FROM unshare_stage)")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE files f SET shared = EXISTS (SELECT 1 FROM share_link_files slf WHERE slf.file_id = f.id),
                shared_at = CASE WHEN EXISTS (SELECT 1 FROM share_link_files slf WHERE slf.file_id = f.id) THEN COALESCE(f.shared_at, NOW()) END
          WHERE f.user_id = $1 AND f.id IN (SELECT id FROM unshare_stage)",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(affected)
}

/// One query of indexed lookups: is the folder of any of these items a member of a share?
pub async fn any_parent_shared(pool: &PgPool, items: &[String], owner: &str) -> anyhow::Result<bool> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM files f JOIN share_link_files slf ON slf.file_id = f.parent_id
           JOIN share_links sl ON sl.id = slf.share_id AND sl.user_id = $2
          WHERE f.id = ANY($1::text[]) AND f.user_id = $2 LIMIT 1",
    )
    .bind(items)
    .bind(owner)
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Take items that were just given another parent, with all they hold, out of the shares
/// of folders they are no longer in. A share rooted at one of them, or inside it, moves along.
pub async fn leave_old_shares(tx: &mut Transaction<'_, Postgres>, moved: &[String], owner: &str) -> anyhow::Result<()> {
    let left: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE tree(root_id, id, visited) AS (
           SELECT id, id, ARRAY[id] FROM files WHERE id = ANY($1::text[]) AND user_id = $2
              AND EXISTS (SELECT 1 FROM share_links WHERE user_id = $2)
           UNION ALL
           SELECT tree.root_id, child.id, tree.visited || child.id FROM files child JOIN tree ON child.parent_id = tree.id
            WHERE child.user_id = $2 AND NOT child.id = ANY(tree.visited)
         ), above(root_id, id, visited) AS (
           SELECT id, parent_id, ARRAY[id] FROM files WHERE id = ANY($1::text[]) AND user_id = $2 AND parent_id IS NOT NULL
           UNION ALL
           SELECT above.root_id, f.parent_id, above.visited || f.id FROM files f JOIN above ON f.id = above.id
            WHERE f.parent_id IS NOT NULL AND NOT f.id = ANY(above.visited)
         )
         DELETE FROM share_link_files slf USING share_links sl, tree
          WHERE sl.id = slf.share_id AND slf.file_id = tree.id
            AND NOT EXISTS (SELECT 1 FROM tree own WHERE own.root_id = tree.root_id AND own.id = sl.file_id)
            AND NOT EXISTS (SELECT 1 FROM above WHERE above.root_id = tree.root_id AND above.id = sl.file_id)
         RETURNING slf.file_id",
    )
    .bind(moved)
    .bind(owner)
    .fetch_all(&mut **tx)
    .await?;
    if !left.is_empty() {
        sqlx::query(
            "UPDATE files f SET shared = FALSE, shared_at = NULL WHERE f.id = ANY($1::text[])
                AND NOT EXISTS (SELECT 1 FROM share_link_files slf WHERE slf.file_id = f.id)",
        )
        .bind(&left)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// The (item, share) pairs to join once these items are moved into `target`: the shares it is in,
/// less those that cover the item where it is now. What such a share lacks was taken off it.
pub async fn shares_to_join(
    tx: &mut Transaction<'_, Postgres>,
    moving: &[String],
    target: Option<&str>,
    owner: &str,
) -> anyhow::Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "WITH RECURSIVE joining(share_id, root_id) AS (
           SELECT sl.id, sl.file_id FROM share_link_files slf JOIN share_links sl ON sl.id = slf.share_id
            WHERE slf.file_id = $2 AND sl.user_id = $3
         ), above(item_id, id, visited) AS (
           SELECT id, parent_id, ARRAY[id] FROM files WHERE id = ANY($1::text[]) AND user_id = $3 AND parent_id IS NOT NULL
              AND EXISTS (SELECT 1 FROM joining)
           UNION ALL
           SELECT above.item_id, f.parent_id, above.visited || f.id FROM files f JOIN above ON f.id = above.id
            WHERE f.parent_id IS NOT NULL AND NOT f.id = ANY(above.visited)
         ) SELECT item.id, joining.share_id FROM unnest($1::text[]) AS item(id) CROSS JOIN joining
            WHERE NOT EXISTS (SELECT 1 FROM above WHERE above.item_id = item.id AND above.id = joining.root_id)",
    )
    .bind(moving)
    .bind(target)
    .bind(owner)
    .fetch_all(&mut **tx)
    .await?)
}

/// Add each item, with all it holds, to the share it is paired with.
pub async fn join_shares(
    tx: &mut Transaction<'_, Postgres>,
    joining: &[(String, String)],
    owner: &str,
) -> anyhow::Result<()> {
    if joining.is_empty() {
        return Ok(());
    }
    let (items, shares): (Vec<&str>, Vec<&str>) = joining.iter().map(|(i, s)| (i.as_str(), s.as_str())).unzip();
    sqlx::query(
        "WITH RECURSIVE tree(root_id, id, visited) AS (
           SELECT id, id, ARRAY[id] FROM files WHERE id = ANY($1::text[]) AND user_id = $3 AND deleted_at IS NULL
           UNION ALL
           SELECT tree.root_id, child.id, tree.visited || child.id FROM files child JOIN tree ON child.parent_id = tree.id
            WHERE child.user_id = $3 AND child.deleted_at IS NULL AND NOT child.id = ANY(tree.visited)
         ), linked AS (
           INSERT INTO share_link_files(share_id, file_id)
           SELECT joining.share_id, tree.id FROM tree
             JOIN unnest($1::text[], $2::text[]) AS joining(root_id, share_id) ON joining.root_id = tree.root_id
           ON CONFLICT DO NOTHING
         )
         UPDATE files SET shared = TRUE, shared_at = COALESCE(shared_at, NOW()) WHERE id IN (SELECT id FROM tree)",
    )
    .bind(&items)
    .bind(&shares)
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Add items (and their subtrees) to every share containing their parent.
/// Returns (root id, share id) pairs that changed.
pub async fn link_to_parent_shares(
    pool: &PgPool,
    roots: &[String],
    owner: &str,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut tx = pool.begin().await?;
    // So a move out of the shared folder cannot slip in between reading it and joining its shares.
    crate::models::files::crud::lock_account(&mut tx, owner).await?;
    let mappings: Vec<(String, String)> = sqlx::query_as(
        "SELECT root.id, sl.id FROM files root JOIN share_link_files slf ON slf.file_id = root.parent_id
           JOIN share_links sl ON sl.id = slf.share_id AND sl.user_id = $2
          WHERE root.id = ANY($1::text[]) AND root.user_id = $2 AND root.deleted_at IS NULL ORDER BY root.id, sl.id",
    )
    .bind(roots)
    .bind(owner)
    .fetch_all(&mut *tx)
    .await?;
    join_shares(&mut tx, &mappings, owner).await?;
    tx.commit().await?;
    Ok(mappings)
}
