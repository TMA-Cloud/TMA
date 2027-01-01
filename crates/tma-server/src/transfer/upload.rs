//! Multipart uploads streamed straight into the bucket: each file part is
//! sniffed, encrypted under its own data key and multipart-uploaded as it
//! arrives, with no temp files. Stored objects are tracked by a guard that
//! queues their deletion unless the handler commits rows for them.

use std::collections::HashMap;

use bytes::Bytes;

use crate::crypto::{Encryptor, plaintext_size_to_ciphertext_size};
use crate::error::ApiError;
use crate::models::files::crud::StreamedUpload;
use crate::services::cleanup;
use crate::state::AppState;
use crate::transfer::form::{Form, Pace, Text};
use crate::util::generate_id;

/// How much of a refused upload is read before answering, and for how long.
pub const DRAIN_LIMIT: usize = 32 * 1024 * 1024;
pub const DRAIN_TIME: std::time::Duration = std::time::Duration::from_secs(30);

/// Read and drop what is left of a refused upload, then hand back the refusal.
/// A client sends the whole body before it reads the reply, so answering
/// mid-body drops the connection and it reports the server unreachable instead
/// of the reason. Past the limit the connection is cut as before.
pub async fn refuse(mut form: Form, err: ApiError) -> ApiError {
    let drain = async move {
        let mut read = 0usize;
        while let Ok(Some((mut field, mut pace))) = form.next().await {
            while let Ok(Some(chunk)) = pace.next(&mut field).await {
                read += chunk.len();
                if read > DRAIN_LIMIT {
                    return;
                }
            }
        }
    };
    let _ = tokio::time::timeout(DRAIN_TIME, drain).await;
    err
}

/// `refuse` for a body no handler has parsed yet: read as much, and keep none of it.
pub async fn discard(body: axum::body::Body) {
    use futures::StreamExt;
    let mut chunks = body.into_data_stream();
    let drain = async move {
        let mut read = 0usize;
        while let Some(Ok(chunk)) = chunks.next().await {
            read += chunk.len();
            if read > DRAIN_LIMIT {
                return;
            }
        }
    };
    let _ = tokio::time::timeout(DRAIN_TIME, drain).await;
}

/// Files one request may carry; the apps send one, scripts send folders.
const MAX_FILES: usize = 5000;
const TOO_LARGE: &str = "File too large";
const OVER_LIMIT: &str = "Storage limit exceeded";
const SNIFF_BYTES: usize = 4100;

/// A file the server refused, with the ordinal of its part.
#[derive(Debug, Clone)]
pub struct PartFailure {
    pub index: usize,
    pub file_name: String,
    pub error: String,
}

/// How long the store may take over an upload nobody waits for any more.
const LANDING_SECS: i64 = 60;

/// Objects written by a request; deleted (via the worker) unless disarmed.
pub struct UploadedKeys {
    state: AppState,
    keys: Vec<String>,
    /// Those whose last request was sent and not answered: they may yet turn up in the bucket.
    landing: Vec<String>,
}

impl UploadedKeys {
    pub fn new(state: AppState) -> Self {
        Self { state, keys: Vec::new(), landing: Vec::new() }
    }

    /// The handler stored rows for these keys; they are no longer orphans.
    pub fn keep(&mut self, keys: &[String]) {
        self.keys.retain(|k| !keys.contains(k));
    }

    pub fn keep_all(&mut self) {
        self.keys.clear();
    }
}

impl Drop for UploadedKeys {
    fn drop(&mut self) {
        for (keys, delay) in [(std::mem::take(&mut self.keys), 0), (std::mem::take(&mut self.landing), LANDING_SECS)] {
            if keys.is_empty() {
                continue;
            }
            let state = self.state.clone();
            tokio::spawn(async move {
                tracing::info!(
                    count = keys.len(),
                    "[StreamUpload] Cleaning up objects of a failed or abandoned upload"
                );
                cleanup::enqueue_object_cleanup(&state, keys, "stream-upload-abandoned", delay).await;
            });
        }
    }
}

/// Everything a multipart upload carried.
pub struct UploadOutcome {
    pub fields: HashMap<String, Vec<String>>,
    pub uploads: Vec<StreamedUpload>,
    pub failures: Vec<PartFailure>,
    pub keys: UploadedKeys,
}

impl UploadOutcome {
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields.get(name).and_then(|v| v.first()).map(String::as_str)
    }

    pub fn field_list(&self, name: &str) -> &[String] {
        self.fields.get(name).map(Vec::as_slice).unwrap_or(&[])
    }
}

fn failure(reason: String) -> ApiError {
    use axum::http::StatusCode;
    if reason == OVER_LIMIT {
        return ApiError::storage_limit(reason);
    }
    let status = if reason == TOO_LARGE {
        StatusCode::PAYLOAD_TOO_LARGE
    } else if reason.starts_with("Storage is temporarily unavailable") {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::BAD_REQUEST
    };
    ApiError::new(status, reason)
}

/// Read the whole form, storing every `file`/`files` part. `single` stops at the
/// first refused file (one-file endpoints); bulk keeps going and reports each.
/// `space` is what the account has left; the insert checks it again under a lock.
pub async fn receive(
    state: &AppState,
    mut form: Form,
    single: bool,
    mut space: Option<u64>,
) -> Result<UploadOutcome, ApiError> {
    let settings = state.settings.get().await;
    let max_bytes = settings.max_upload_bytes() as u64;
    // Refuse before storing anything when no bucket is connected.
    if let Err(err) = state.storage.active().await {
        return Err(refuse(form, err.into()).await);
    }
    let mut out = UploadOutcome {
        fields: HashMap::new(),
        uploads: Vec::new(),
        failures: Vec::new(),
        keys: UploadedKeys::new(state.clone()),
    };
    let mut text = Text::default();
    let mut index = 0usize;
    while let Some((mut field, mut pace)) = form.next().await.map_err(ApiError::bad_request)? {
        if let Err(err) = text.count_names(&field) {
            drop(field);
            return Err(refuse(form, err).await);
        }
        let name = field.name().unwrap_or_default().to_string();
        let Some(file_name) = field.file_name().map(String::from).filter(|n| !n.is_empty()) else {
            match text.read(&mut field, &mut pace).await {
                Ok(value) => out.fields.entry(name).or_default().push(value),
                Err(err) => {
                    drop(field);
                    return Err(refuse(form, err).await);
                }
            }
            continue;
        };
        if name != "file" && name != "files" {
            pace.skip(&mut field).await.map_err(ApiError::bad_request)?;
            continue;
        }
        if index == MAX_FILES {
            drop(field);
            let err = ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, "Too many files in one upload");
            return Err(refuse(form, err).await);
        }
        let declared = field.content_type().map(String::from);
        let this_index = index;
        index += 1;
        let allowed = space.map_or(max_bytes, |left| left.min(max_bytes));
        match store_stream(&mut out.keys, &mut field, &mut pace, &file_name, declared, allowed, this_index).await {
            Ok(upload) => {
                space = space.map(|left| left.saturating_sub(upload.size.max(0) as u64));
                out.uploads.push(upload);
            }
            Err(reason) => {
                let reason = if reason == TOO_LARGE && allowed < max_bytes { OVER_LIMIT.into() } else { reason };
                tracing::warn!(file = %file_name, %reason, "[StreamUpload] File refused");
                // Neither app asks before it sends, so one over its limit is heard out whatever the size.
                if !single || reason == OVER_LIMIT {
                    pace.skip(&mut field).await.map_err(ApiError::bad_request)?;
                }
                if single {
                    drop(field);
                    return Err(refuse(form, failure(reason)).await);
                }
                out.failures.push(PartFailure { index: this_index, file_name, error: reason });
            }
        }
    }
    Ok(out)
}

/// Stream `chunks` into a new encrypted object, noted in `keys`; the shared core of every upload.
pub async fn store_stream<S, E>(
    keys: &mut UploadedKeys,
    chunks: &mut S,
    pace: &mut Pace,
    file_name: &str,
    declared: Option<String>,
    max_bytes: u64,
    index: usize,
) -> Result<StreamedUpload, String>
where
    S: futures::Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    let state = keys.state.clone();
    let id = generate_id();
    let storage_name = format!("{id}{}", tma_core::names::extname(file_name));
    let dek = state.keyring.new_dek().map_err(|e| e.to_string())?;
    let mut encryptor = Encryptor::new(&dek.dek).map_err(|e| e.to_string())?;
    let unavailable = |err: anyhow::Error| {
        tracing::error!(error = %format!("{err:#}"), "[StreamUpload] Upload failed");
        "Storage is temporarily unavailable. Please try again.".to_string()
    };
    let mut sink = state
        .storage
        .upload_sink(&storage_name, plaintext_size_to_ciphertext_size(max_bytes))
        .await
        .map_err(unavailable)?;
    let mut sniff = Vec::with_capacity(SNIFF_BYTES);
    let mut detected: Option<String> = None;
    let mut total = 0u64;
    let result: Result<(), String> = async {
        while let Some(chunk) = pace.next(chunks).await? {
            total += chunk.len() as u64;
            if total > max_bytes {
                return Err(TOO_LARGE.into());
            }
            if detected.is_none() && sniff.len() < SNIFF_BYTES {
                sniff.extend_from_slice(&chunk[..chunk.len().min(SNIFF_BYTES - sniff.len())]);
                if sniff.len() >= SNIFF_BYTES {
                    detected = sniff_mime(&sniff);
                }
            }
            for part in encryptor.push(&chunk).map_err(|e| e.to_string())? {
                sink.write(&part).await.map_err(unavailable)?;
            }
        }
        Ok(())
    }
    .await;
    if let Err(reason) = result {
        sink.abort().await;
        return Err(reason);
    }
    if detected.is_none() {
        detected = sniff_mime(&sniff);
    }
    for part in encryptor.finish().map_err(|e| e.to_string())? {
        sink.write(&part).await.map_err(unavailable)?;
    }
    // Noted first: cut off here, or answered with an error, the object may still be stored.
    keys.landing.push(storage_name.clone());
    sink.finish().await.map_err(unavailable)?;
    keys.keys.extend(keys.landing.pop());
    // The stored type comes from the content when it is recognisable, never just the client's word.
    let mime_type =
        detected.or(declared).filter(|m| !m.is_empty()).unwrap_or_else(|| "application/octet-stream".into());
    Ok(StreamedUpload {
        id,
        storage_name,
        name: file_name.to_string(),
        size: total as i64,
        mime_type,
        dek_wrapped: dek.wrapped,
        dek_kek_version: dek.kek_version,
        index,
    })
}

pub fn sniff_mime(head: &[u8]) -> Option<String> {
    if head.len() < 256 {
        return None;
    }
    infer::get(head).map(|t| t.mime_type().to_string())
}

/// The folder part of a browser relative path: "Trip/Videos/clip.mp4" -> ["Trip", "Videos"].
pub fn folder_segments(relative_path: &str, file_name: &str) -> Vec<String> {
    let normalized = relative_path.replace('\\', "/");
    let parts: Vec<&str> = normalized.trim_start_matches('/').trim().split('/').filter(|p| !p.is_empty()).collect();
    let Some(last) = parts.last() else { return Vec::new() };
    let last_is_file = *last == file_name || last.contains('.');
    let folders = if last_is_file { &parts[..parts.len() - 1] } else { &parts[..] };
    folders.iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments() {
        assert_eq!(folder_segments("Trip/Videos/clip.mp4", "clip.mp4"), vec!["Trip", "Videos"]);
        assert_eq!(folder_segments("/a\\b/", "x"), vec!["a", "b"]);
        assert!(folder_segments("", "x").is_empty());
    }
}
