//! Saving a download to disk: into a file of its own beside the destination,
//! which takes the destination's name once it is whole.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::fs::File;
use tokio::io::AsyncWriteExt;

use crate::error::{ApiError, ApiResult};
use crate::http::Client;
use crate::transfer::Progress;

/// Names tried beside a destination; each one taken is a download still running.
const MAX_PARTS: u32 = 1000;

/// The files being written now. One of these names that nobody here writes was left when
/// the app was closed or ended during a download, and is written over.
static WRITING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// The longest name file systems take, in bytes or, on Windows, in units of no more than those.
const MAX_NAME: usize = 255;

/// A name in `WRITING`, until the file has its final name or is gone.
struct Part(PathBuf);

/// Two names that differ only in case are one file on Windows and macOS.
fn key(path: &Path) -> PathBuf {
    path.to_string_lossy().to_lowercase().into()
}

/// `name` with `suffix`, less of its end when both would be too long.
fn part_name(name: &OsStr, suffix: &str) -> OsString {
    let text = name.to_string_lossy();
    let room = MAX_NAME - suffix.len();
    let mut whole = if text.len() <= room { name.to_owned() } else { text[..text.floor_char_boundary(room)].into() };
    whole.push(suffix);
    whole
}

impl Part {
    fn claim(path: PathBuf) -> Option<Self> {
        let free = WRITING.lock().unwrap_or_else(PoisonError::into_inner).insert(key(&path));
        free.then_some(Self(path))
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        WRITING.lock().unwrap_or_else(PoisonError::into_inner).remove(&key(&self.0));
    }
}

/// A file of this download's own beside `dest`: another one to the same name writes its own, and
/// the name says whose it is, as a plain `.part` may be the user's.
async fn create_part(dest: &Path) -> std::io::Result<(Part, File)> {
    let mut tried = 0;
    loop {
        tried += 1;
        let suffix = if tried == 1 { ".tma.part".into() } else { format!(".{tried}.tma.part") };
        let name = part_name(dest.file_name().unwrap_or_default(), &suffix);
        let Some(part) = Part::claim(dest.with_file_name(name)) else {
            if tried < MAX_PARTS {
                continue;
            }
            return Err(std::io::ErrorKind::AlreadyExists.into());
        };
        match File::create(&part.0).await {
            Ok(file) => return Ok((part, file)),
            // Held by another program.
            Err(err) if part.0.exists() && tried < MAX_PARTS => drop(err),
            Err(err) => return Err(err),
        }
    }
}

impl Client {
    /// Stream the answer to `request` to `dest`: all of it, or nothing.
    pub(crate) async fn save(
        &self,
        request: reqwest::RequestBuilder,
        dest: &Path,
        progress: Arc<Progress>,
    ) -> ApiResult<()> {
        let response = progress.unless_cancelled(self.send(request)).await?;
        if let Some(len) = response.content_length() {
            progress.total.store(len, Ordering::Relaxed);
        }
        let cannot_save = |e| ApiError::local(format!("Cannot save {}: {e}", dest.display()));
        let (part, mut out) = create_part(dest).await.map_err(cannot_save)?;
        let written = progress.unless_cancelled(write(response, &mut out, &progress)).await;
        // A write cut short still runs on its own thread: let it end, so the file is closed before it is moved or removed.
        let _ = out.flush().await;
        drop(out);
        let result = match written {
            Ok(()) => tokio::fs::rename(&part.0, dest).await.map_err(cannot_save),
            Err(err) => Err(err),
        };
        if result.is_err() {
            let _ = tokio::fs::remove_file(&part.0).await;
        }
        result
    }
}

async fn write(response: reqwest::Response, out: &mut File, progress: &Progress) -> ApiResult<()> {
    use futures::StreamExt;
    let cannot_write = |e| ApiError::local(format!("Cannot write file: {e}"));
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(ApiError::network)?;
        out.write_all(&chunk).await.map_err(cannot_write)?;
        progress.done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }
    out.flush().await.map_err(cannot_write)
}
