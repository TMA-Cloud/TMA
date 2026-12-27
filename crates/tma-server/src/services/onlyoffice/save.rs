//! Saving an edited document: the document server hands us a URL, we stream it
//! through a fresh data key into a new object, then swap the row to it.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde_json::json;
use tma_core::api::FileItem;

use crate::crypto::{Encryptor, plaintext_size_to_ciphertext_size};
use crate::models::files::crud::{self, PlannedUpload, StreamedUpload};
use crate::models::files::locks;
use crate::services::cleanup::{enqueue_object_cleanup, link_new_items};
use crate::services::events::types;
use crate::state::AppState;
use crate::util::generate_id;

pub enum SaveOutcome {
    Saved {
        name: String,
        new_size: i64,
        old_size: i64,
    },
    /// Kept beside the file, which someone else changed or is editing now.
    Copied {
        name: String,
        size: i64,
    },
    /// As `Copied`, but the session is still open and keeps its edits itself.
    Outdated,
    /// The key's account does not own the file, or it is gone.
    NotFound,
    QuotaExceeded,
}

fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            // 0.0.0.0/8 "this network" and 100.64.0.0/10 shared (CGNAT, Tailscale).
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || a == 0
                || (a == 100 && (b & 0xc0) == 64)
        }
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_internal(IpAddr::V4(v4)),
            // fc00::/7 unique-local and fe80::/10 link-local.
            None => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        },
    }
}

fn host_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    parsed.host_str().map(|h| h.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase())
}

/// Resolves names but drops internal addresses, so a public-looking hostname
/// cannot point the fetch inward; the configured document server is exempt.
struct PublicOnly {
    trusted: Option<String>,
}

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_ascii_lowercase();
        let trusted = self.trusted.as_deref() == Some(host.as_str());
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| trusted || !is_internal(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} resolves only to internal addresses").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The save URL must be http(s), and internal hosts only when they are the
/// configured document server itself (a common same-network setup).
pub fn is_allowed_download_url(url: &str, onlyoffice_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = host_of(url) else { return false };
    let trusted = host_of(onlyoffice_url);
    if trusted.as_deref() == Some(host.as_str()) {
        return true;
    }
    if host == "localhost" || host.ends_with(".localhost") {
        return false;
    }
    host.parse::<IpAddr>().map(|ip| !is_internal(ip)).unwrap_or(true)
}

#[derive(sqlx::FromRow)]
struct QuotaRow {
    name: String,
    path: Option<String>,
    size: Option<i64>,
    parent_id: Option<String>,
    storage_used: i64,
    storage_reserved: i64,
    storage_limit: Option<i64>,
    mime_type: Option<String>,
    content_version: i64,
    editor_save: Option<String>,
}

/// The session whose edits are saved.
pub struct Session<'a> {
    pub key: &'a str,
    pub owner: &'a str,
    pub file_id: &'a str,
    /// It ends with this save, so what cannot go over the file has to go elsewhere.
    pub closing: bool,
}

impl Session<'_> {
    fn save_mark(&self, version: i64) -> String {
        format!("{}@{version}", self.key)
    }

    /// Whether the contents are the ones this session opened, or saved itself since. If its key
    /// doesn't say what it opened, nobody else can have saved while it is `holding` the file.
    fn knows(&self, row: &QuotaRow, holding: bool) -> bool {
        super::opened_version(self.key).map_or(holding, |opened| opened == row.content_version)
            || row.editor_save.as_ref() == Some(&self.save_mark(row.content_version))
    }
}

/// What came of pointing the file at its new contents.
enum Swapped {
    /// Done; the object it held before, if any.
    Done(Option<String>),
    OverQuota,
    /// The file has changed, and the session goes on.
    Outdated,
    /// The file has changed; the edits are this file beside it now, in this folder.
    Beside(Box<FileItem>, Option<String>),
}

const QUOTA_SQL: &str = "SELECT f.name, f.path, f.size, f.parent_id, f.mime_type, f.content_version, f.editor_save,
          u.storage_used, u.storage_reserved, u.storage_limit
   FROM files f JOIN users u ON u.id = f.user_id
  WHERE f.id = $1 AND f.user_id = $2 AND f.deleted_at IS NULL";

/// Lock the account and file, recheck quota with the new size, and point the row at `key`,
/// unless that would undo or cut into what someone else does.
async fn swap(
    state: &AppState,
    session: &Session<'_>,
    key: &str,
    size: i64,
    dek: &crate::crypto::WrappedDek,
) -> anyhow::Result<Swapped> {
    let (owner, file_id) = (session.owner, session.file_id);
    let mut tx = state.pool.begin().await?;
    crate::models::files::crud::lock_account(&mut tx, owner).await?;
    let row = sqlx::query_as::<_, QuotaRow>(sqlx::AssertSqlSafe(format!("{QUOTA_SQL} FOR NO KEY UPDATE OF f, u")))
        .bind(file_id)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else { anyhow::bail!("File no longer exists") };
    let holder = locks::holder(&mut *tx, file_id).await?;
    let device = super::editing::device(session.key);
    let holding = holder.map(|lock| lock.device_id == Some(device));
    if holding == Some(false) || !session.knows(&row, holding == Some(true)) {
        if !session.closing {
            return Ok(Swapped::Outdated);
        }
        // While the account is locked, so that the folder stays as it is.
        let parent_id = row.parent_id.clone();
        let made = crud::insert_uploads_in(&mut tx, &[copy_of(row, key, size, dek)], owner, None).await?;
        let copy = made.into_iter().next().ok_or_else(|| anyhow::anyhow!("copy row missing"))?;
        tx.commit().await?;
        return Ok(Swapped::Beside(Box::new(copy), parent_id));
    }
    let used = row.storage_used + row.storage_reserved - row.size.unwrap_or(0);
    if row.storage_limit.is_some_and(|limit| used + size > limit) {
        return Ok(Swapped::OverQuota);
    }
    sqlx::query("UPDATE files SET path = $1, size = $2, modified = NOW(), dek_wrapped = $3, dek_kek_version = $4, content_version = content_version + 1, editor_save = $7 WHERE id = $5 AND user_id = $6")
        .bind(key)
        .bind(size)
        .bind(&dek.wrapped)
        .bind(dek.kek_version)
        .bind(file_id)
        .bind(owner)
        .bind(session.save_mark(row.content_version + 1))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Swapped::Done(row.path.filter(|p| p != key)))
}

/// The edits stored at `key` as a file of their own beside `row`, as Cloud Drive does.
fn copy_of(row: QuotaRow, key: &str, size: i64, dek: &crate::crypto::WrappedDek) -> PlannedUpload {
    let when = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H%M").to_string();
    let upload = StreamedUpload {
        id: generate_id(),
        storage_name: key.to_string(),
        name: tma_core::names::conflict_name(&row.name, &when),
        size,
        mime_type: row.mime_type.unwrap_or_default(),
        dek_wrapped: dek.wrapped.clone(),
        dek_kek_version: dek.kek_version,
        index: 0,
    };
    PlannedUpload { upload, parent_id: row.parent_id, modified: None, client_id: None }
}

/// Tell everyone about the copy `item` that holds the edits of `name`.
async fn announce_copy(
    state: &AppState,
    owner: &str,
    name: &str,
    item: FileItem,
    parent: Option<String>,
) -> SaveOutcome {
    tracing::warn!(file = name, copy = item.name, "[ONLYOFFICE] The file changed since; kept the edits as a copy");
    let event = json!({ "id": item.id, "name": item.name, "type": item.item_type, "size": item.size,
        "mimeType": item.mime_type, "parentId": parent, "userId": owner });
    state.events.publish(owner, types::FILE_UPLOADED, event).await;
    link_new_items(state, owner, parent.as_deref(), vec![item.id]).await;
    SaveOutcome::Copied { name: item.name, size: item.size.unwrap_or(0) }
}

/// Download the edited document from `url` and make it the file's content.
pub async fn save_document(
    state: &AppState,
    session: &Session<'_>,
    url: &str,
    onlyoffice_url: &str,
) -> anyhow::Result<SaveOutcome> {
    let (owner, file_id) = (session.owner, session.file_id);
    let row = sqlx::query_as::<_, QuotaRow>(QUOTA_SQL).bind(file_id).bind(owner).fetch_optional(&state.pool).await?;
    let Some(QuotaRow {
        name,
        path: Some(_),
        size: old_size,
        parent_id: parent,
        storage_used: used,
        storage_reserved: reserved,
        storage_limit: limit,
        ..
    }) = row
    else {
        return Ok(SaveOutcome::NotFound);
    };
    let old_size = old_size.unwrap_or(0);
    let allowance = limit.map(|l| (l - used - reserved + old_size).max(0) as u64).unwrap_or(u64::MAX);

    // Redirects are refused so an allowed host cannot bounce the fetch inward;
    // the read timeout stops a stalled body holding the save open forever.
    let client = super::document_server_client(state)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicOnly { trusted: host_of(onlyoffice_url) }))
        .read_timeout(Duration::from_secs(60))
        .build()?;
    let response = client.get(url).send().await?;
    if response.status() != reqwest::StatusCode::OK {
        anyhow::bail!("Failed to download: {}", response.status().as_u16());
    }

    let key = format!("{}{}", generate_id(), tma_core::names::extname(&name));
    let dek = state.keyring.new_dek()?;
    let mut encryptor = Encryptor::new(&dek.dek)?;
    let max_len = plaintext_size_to_ciphertext_size(allowance.min(crate::settings::MAX_MAX_UPLOAD_BYTES as u64));
    let mut sink = state.storage.upload_sink(&key, max_len).await?;
    let mut body = response.bytes_stream();
    let mut total = 0u64;
    let streamed: anyhow::Result<bool> = async {
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            total += chunk.len() as u64;
            if total > allowance {
                return Ok(false);
            }
            for part in encryptor.push(&chunk)? {
                sink.write(&part).await?;
            }
        }
        for part in encryptor.finish()? {
            sink.write(&part).await?;
        }
        Ok(true)
    }
    .await;
    match streamed {
        Ok(true) => {
            sink.finish().await?;
        }
        Ok(false) => {
            sink.abort().await;
            return Ok(SaveOutcome::QuotaExceeded);
        }
        Err(err) => {
            sink.abort().await;
            return Err(err);
        }
    }

    let size = total as i64;
    let refused = match swap(state, session, &key, size, &dek).await {
        Ok(Swapped::Done(replaced)) => Ok(replaced),
        Ok(Swapped::OverQuota) => Err(Ok(SaveOutcome::QuotaExceeded)),
        Ok(Swapped::Beside(copy, folder)) => return Ok(announce_copy(state, owner, &name, *copy, folder).await),
        Ok(Swapped::Outdated) => Err(Ok(SaveOutcome::Outdated)),
        Err(err) => Err(Err(err)),
    };
    let replaced = match refused {
        Ok(replaced) => replaced,
        Err(outcome) => {
            enqueue_object_cleanup(state, vec![key], "onlyoffice-failed-metadata-swap").await;
            return outcome;
        }
    };
    if let Some(old) = replaced {
        enqueue_object_cleanup(state, vec![old], "onlyoffice-superseded-object").await;
    }
    state
        .events
        .publish(
            owner,
            types::FILE_UPDATED,
            json!({ "id": file_id, "name": name, "size": size, "parentId": parent, "userId": owner }),
        )
        .await;
    Ok(SaveOutcome::Saved { name, new_size: size, old_size })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_url_policy() {
        let oo = "http://10.0.0.5:8080";
        assert!(is_allowed_download_url("https://docs.example.com/cache/files/x", oo));
        assert!(is_allowed_download_url("http://10.0.0.5:8080/cache/x", oo));
        assert!(!is_allowed_download_url("http://10.0.0.6/cache/x", oo));
        assert!(!is_allowed_download_url("http://127.0.0.1/x", oo));
        assert!(!is_allowed_download_url("http://[::1]/x", oo));
        assert!(!is_allowed_download_url("http://[::ffff:192.168.1.1]/x", oo));
        assert!(!is_allowed_download_url("http://localhost/x", oo));
        assert!(!is_allowed_download_url("file:///etc/passwd", oo));
        assert!(!is_allowed_download_url("http://169.254.169.254/latest", oo));
        assert!(!is_allowed_download_url("http://100.100.1.2/x", oo));
        assert!(!is_allowed_download_url("http://0.1.2.3/x", oo));
        assert!(is_allowed_download_url("http://100.128.0.1/x", oo));
    }

    #[tokio::test]
    async fn resolver_drops_internal_addresses() {
        use reqwest::dns::Resolve;
        use std::str::FromStr;
        let name = || reqwest::dns::Name::from_str("localhost").expect("valid name");
        assert!(PublicOnly { trusted: None }.resolve(name()).await.is_err());
        assert!(PublicOnly { trusted: Some("localhost".into()) }.resolve(name()).await.is_ok());
    }
}
