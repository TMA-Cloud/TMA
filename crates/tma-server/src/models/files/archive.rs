//! The entries of a ZIP download with their final archive paths, read a page at
//! a time. No connection is held between pages: a visitor who stops reading
//! would otherwise keep it, and everyone else's downloads waiting.

use futures::Stream;
use sqlx::PgPool;

const PAGE: usize = 20_000;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ArchiveEntry {
    pub id: String,
    #[sqlx(rename = "type")]
    pub item_type: String,
    pub archive_path: String,
    #[sqlx(try_from = "crate::db::Ts")]
    pub modified: jiff::Timestamp,
    /// Which of the items asked for it was found under.
    root: String,
}

const OWNER_TREE: &str = "WITH RECURSIVE tree(id, type, modified, archive_path, visited) AS (
    SELECT f.id, f.type, f.modified, f.name::text, ARRAY[f.id]
      FROM files f WHERE f.id = ANY($1::text[]) AND f.user_id = $2 AND f.deleted_at IS NULL
    UNION ALL
    SELECT f.id, f.type, f.modified, tree.archive_path || '/' || f.name, tree.visited || f.id
      FROM files f JOIN tree ON f.parent_id = tree.id
     WHERE f.user_id = $2 AND f.deleted_at IS NULL AND NOT f.id = ANY(tree.visited)
  ) SELECT id, type, archive_path, modified, visited[1] AS root FROM tree
   WHERE (id, visited[1]) > ($3, $5) ORDER BY id, visited[1] LIMIT $4";

const SHARED_TREE: &str = "WITH RECURSIVE tree(id, type, modified, archive_path, visited) AS (
    SELECT f.id, f.type, f.modified, f.name::text, ARRAY[f.id]
      FROM files f JOIN share_link_files slf ON slf.file_id = f.id AND slf.share_id = $2
     WHERE f.id = ANY($1::text[]) AND f.deleted_at IS NULL
    UNION ALL
    SELECT f.id, f.type, f.modified, tree.archive_path || '/' || f.name, tree.visited || f.id
      FROM files f JOIN share_link_files slf ON slf.file_id = f.id AND slf.share_id = $2
      JOIN tree ON f.parent_id = tree.id
     WHERE f.deleted_at IS NULL AND NOT f.id = ANY(tree.visited)
  ) SELECT id, type, archive_path, modified, visited[1] AS root FROM tree
   WHERE (id, visited[1]) > ($3, $5) ORDER BY id, visited[1] LIMIT $4";

/// A file's contents as they are now. A ZIP may take hours to reach a file it listed at the start.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CurrentFile {
    pub path: Option<String>,
    pub mime_type: Option<String>,
    #[sqlx(try_from = "crate::db::Ts")]
    pub modified: jiff::Timestamp,
    pub dek_wrapped: Option<Vec<u8>>,
    pub dek_kek_version: Option<i32>,
}

const OWNER_FILE: &str = "SELECT f.path, f.mime_type, f.modified, f.dek_wrapped, f.dek_kek_version FROM files f
   WHERE f.id = $1 AND f.user_id = $2 AND f.deleted_at IS NULL";

const SHARED_FILE: &str = "SELECT f.path, f.mime_type, f.modified, f.dek_wrapped, f.dek_kek_version FROM files f
    JOIN share_link_files slf ON slf.file_id = f.id AND slf.share_id = $2
   WHERE f.id = $1 AND f.deleted_at IS NULL";

/// What a ZIP is made of: some items and all they hold, as far as the owner or a share reaches.
pub struct Selection {
    pool: PgPool,
    roots: Vec<String>,
    /// The owner's id or the share's token, as the two statements want it.
    scope: String,
    tree: &'static str,
    file: &'static str,
}

impl Selection {
    /// Items on an owner's account.
    pub fn owned(pool: PgPool, roots: Vec<String>, owner: String) -> Self {
        Self { pool, roots, scope: owner, tree: OWNER_TREE, file: OWNER_FILE }
    }

    /// A subtree inside a share, limited to the share's members.
    pub fn shared(pool: PgPool, token: String, root: String) -> Self {
        Self { pool, roots: vec![root], scope: token, tree: SHARED_TREE, file: SHARED_FILE }
    }

    /// Read a listed file again, by its key; `None` once it is deleted or out of the share.
    pub async fn current(&self, id: &str) -> anyhow::Result<Option<CurrentFile>> {
        Ok(sqlx::query_as(self.file).bind(id).bind(&self.scope).fetch_optional(&self.pool).await?)
    }

    pub fn entries(&self) -> impl Stream<Item = anyhow::Result<ArchiveEntry>> + Send + use<> {
        pages(self.pool.clone(), self.tree, self.roots.clone(), self.scope.clone())
    }
}

fn pages(
    pool: PgPool,
    sql: &'static str,
    roots: Vec<String>,
    scope: String,
) -> impl Stream<Item = anyhow::Result<ArchiveEntry>> + Send {
    async_stream::try_stream! {
        // By id, which never changes: a folder renamed meanwhile would shift paths past each other.
        // And by root, as an item is there once for each folder around it that was asked for.
        let mut after = Some((String::new(), String::new()));
        while let Some((last, root)) = after.take() {
            let mut page = sqlx::query_as::<_, ArchiveEntry>(sql)
                .bind(&roots)
                .bind(&scope)
                .bind(last)
                .bind(PAGE as i64)
                .bind(root)
                .fetch_all(&pool)
                .await?;
            if page.len() == PAGE {
                after = page.last().map(|e| (e.id.clone(), e.root.clone()));
            }
            page.sort_by(|a, b| a.archive_path.cmp(&b.archive_path));
            for entry in page {
                yield entry;
            }
        }
    }
}
