//! Uploads (streamed from disk on desktop, by the browser on the web) and, on
//! desktop, downloads to a file, both with progress and cancellation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tma_core::api::{BulkUploadResponse, FileItem};

use crate::error::{ApiError, ApiResult};
use crate::http::Client;

/// How often a transfer looks whether it was cancelled.
pub(crate) const CANCEL_CHECK: std::time::Duration = std::time::Duration::from_millis(100);

/// Shared counters a transfer updates and the UI reads.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancelled: AtomicBool,
}

impl Progress {
    pub fn new(total: u64) -> Arc<Self> {
        Arc::new(Self { total: AtomicU64::new(total), ..Default::default() })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Ends once the transfer is cancelled, and never otherwise.
    #[cfg(not(target_arch = "wasm32"))]
    async fn cancelled(&self) {
        while !self.is_cancelled() {
            crate::rt::sleep(CANCEL_CHECK).await;
        }
    }

    /// `work`, dropped as soon as the transfer is cancelled, whatever it is waiting for.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) async fn unless_cancelled<T>(&self, work: impl Future<Output = ApiResult<T>>) -> ApiResult<T> {
        tokio::select! {
            biased;
            () = self.cancelled() => Err(ApiError::cancelled()),
            result = work => result,
        }
    }

    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 { 0.0 } else { (self.done.load(Ordering::Relaxed) as f64 / total as f64).min(1.0) as f32 }
    }
}

/// Where an upload's bytes come from.
#[derive(Debug, Clone)]
pub enum Source {
    Bytes(bytes::Bytes),
    #[cfg(not(target_arch = "wasm32"))]
    Path(std::path::PathBuf),
    /// A picked or dropped file: the browser reads it as it sends it, so it never fills the page's memory.
    #[cfg(target_arch = "wasm32")]
    Blob(web_sys::Blob),
}

/// One file to upload.
#[derive(Debug, Clone)]
pub struct UploadFile {
    pub name: String,
    pub size: u64,
    pub source: Source,
    /// Last-modified time in Unix milliseconds, kept as the file's date.
    pub modified_ms: Option<i64>,
    /// Folder path inside an uploaded folder ("Photos/2026"), created on the server.
    pub relative_dir: Option<String>,
}

/// Where uploads go.
#[derive(Debug, Clone, Default)]
pub struct UploadOptions {
    pub parent_id: Option<String>,
}

pub(crate) fn mime_for(name: &str) -> String {
    mime_guess::from_path(name).first_raw().unwrap_or("application/octet-stream").to_string()
}

/// An upload's form, in the order the server reads it: the text values, then the file.
pub(crate) struct Form<'a> {
    pub texts: Vec<(&'static str, String)>,
    pub part: &'static str,
    pub file: &'a UploadFile,
}

impl Client {
    /// Upload one file (into a folder path when `relative_dir` is set) and return its row.
    pub async fn upload(
        &self,
        file: &UploadFile,
        options: &UploadOptions,
        progress: Arc<Progress>,
    ) -> ApiResult<FileItem> {
        let mut texts = Vec::new();
        if let Some(parent) = &options.parent_id {
            texts.push(("parentId", parent.clone()));
        }
        let relative = match &file.relative_dir {
            Some(dir) if !dir.is_empty() => format!("{}/{}", dir.trim_matches('/'), file.name),
            _ => file.name.clone(),
        };
        texts.extend([("relativePaths", relative), ("clientIds", "0".into())]);
        if let Some(ms) = file.modified_ms {
            texts.push(("lastModifiedTimes", ms.to_string()));
        }
        let form = Form { texts, part: "files", file };
        let response: BulkUploadResponse = self.send_form("/api/files/upload/bulk", form, progress).await?;
        if let Some(item) = response.files.into_iter().next() {
            return Ok(item);
        }
        let reason = response
            .failed
            .and_then(|f| f.into_iter().next())
            .map(|f| f.error)
            .unwrap_or_else(|| "Upload failed".into());
        Err(ApiError::local(reason))
    }

    /// Replace a file's contents (desktop edits, and Replace when an upload's name is taken).
    pub async fn replace(&self, id: &str, file: &UploadFile, progress: Arc<Progress>) -> ApiResult<FileItem> {
        self.replace_from(id, file, None, progress).await
    }

    /// Replace a file's contents only if it is still at content version `base`;
    /// otherwise the server answers 409 (`ApiError::is_conflict`) and keeps its copy.
    pub async fn replace_from(
        &self,
        id: &str,
        file: &UploadFile,
        base: Option<i64>,
        progress: Arc<Progress>,
    ) -> ApiResult<FileItem> {
        let mut texts = Vec::new();
        if let Some(ms) = file.modified_ms {
            texts.push(("lastModifiedTimes", ms.to_string()));
        }
        if let Some(base) = base {
            texts.push(("baseVersion", base.to_string()));
        }
        let path = format!("/api/files/{}/replace", crate::http::enc(id));
        self.send_form(&path, Form { texts, part: "file", file }, progress).await
    }

    /// Hand a file's bytes to `sink` as they arrive, without writing them anywhere first.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn download_with(
        &self,
        id: &str,
        mut sink: impl FnMut(&[u8]) -> Result<(), String> + Send,
    ) -> ApiResult<()> {
        use futures::StreamExt;
        let response = self
            .send(self.request(reqwest::Method::GET, &format!("/api/files/{}/download", crate::http::enc(id))))
            .await?;
        let mut body = response.bytes_stream();
        while let Some(chunk) = body.next().await {
            sink(&chunk.map_err(ApiError::network)?).map_err(ApiError::local)?;
        }
        Ok(())
    }

    /// Stream a download to `dest`.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn download_to(&self, id: &str, dest: &std::path::Path, progress: Arc<Progress>) -> ApiResult<()> {
        let path = format!("/api/files/{}/download", crate::http::enc(id));
        self.save(self.request(reqwest::Method::GET, &path), dest, progress).await
    }

    /// Stream several items as one ZIP to `dest`.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn download_bulk_to(
        &self,
        ids: &[String],
        dest: &std::path::Path,
        progress: Arc<Progress>,
    ) -> ApiResult<()> {
        let request =
            self.request(reqwest::Method::POST, "/api/files/download/bulk").json(&serde_json::json!({ "ids": ids }));
        self.save(request, dest, progress).await
    }

    /// A one-minute ticket the browser posts to `bulk_download_form_url`, so its own
    /// download manager streams the ZIP instead of the page holding it in memory.
    pub async fn bulk_download_ticket(&self, ids: &[String]) -> ApiResult<String> {
        let value: serde_json::Value =
            self.post("/api/files/download/bulk/ticket", &serde_json::json!({ "ids": ids })).await?;
        value
            .get("ticket")
            .and_then(serde_json::Value::as_str)
            .map(String::from)
            .ok_or_else(|| ApiError::local("The server did not return a download ticket"))
    }

    pub fn bulk_download_form_url(&self) -> String {
        self.url("/api/files/download/bulk/form")
    }
}
