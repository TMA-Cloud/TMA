//! Reading an upload's form without trusting its sender: how much may wait in
//! memory, how much text it may carry, and how slowly it may arrive.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::multipart::Field;
use axum::extract::{FromRequest, Multipart, Request};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use tokio::time::Instant;

use crate::error::ApiError;

/// Bytes that may arrive without the reader getting anything out of them. The
/// parser collects a part's headers until they end, however long that takes.
const MAX_UNREAD: usize = 32 * 1024 * 1024;
/// The least a sender must deliver in each `PATIENCE`, so a stalled or trickling
/// upload cannot sit on the memory reserved for its parts.
const LEAST: usize = 64 * 1024;
const PATIENCE: Duration = Duration::from_secs(60);
/// One text value (a path, a time, an id), and all of a form's text together.
const MAX_VALUE: usize = 64 * 1024;
const MAX_TEXT: usize = 8 * 1024 * 1024;
const MAX_VALUES: usize = 20_000;

/// A multipart body, counting what the parser has taken but not handed on.
pub struct Form {
    parts: Multipart,
    unread: Arc<AtomicUsize>,
}

impl<S: Send + Sync> FromRequest<S> for Form {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let unread = Arc::new(AtomicUsize::new(0));
        let count = unread.clone();
        let req = req.map(|body| {
            Body::from_stream(body.into_data_stream().map(move |chunk| {
                let chunk = chunk?;
                if count.fetch_add(chunk.len(), Ordering::Relaxed) > MAX_UNREAD {
                    return Err(axum::Error::new("a part's headers never ended"));
                }
                Ok(chunk)
            }))
        });
        let parts = Multipart::from_request(req, state).await.map_err(IntoResponse::into_response)?;
        Ok(Self { parts, unread })
    }
}

impl Form {
    /// The next part and the pace its contents are read at. Read a part to its end first
    /// (`Pace::skip`): one left half read is skipped here, against the time for its headers.
    pub async fn next(&mut self) -> Result<Option<(Field<'_>, Pace)>, String> {
        self.unread.store(0, Ordering::Relaxed);
        let field = tokio::time::timeout(PATIENCE, self.parts.next_field()).await.map_err(|_| STALLED.to_string())?;
        let pace = Pace::new(self.unread.clone());
        Ok(field.map_err(|e| format!("Upload failed: {e}"))?.map(|field| (field, pace)))
    }
}

const STALLED: &str = "Upload failed: the data stopped arriving";

/// Reads chunks, refusing a sender slower than `LEAST` in `PATIENCE`. Only time spent
/// waiting for the sender counts, not time this server takes to store what came.
pub struct Pace {
    left: Duration,
    got: usize,
    unread: Arc<AtomicUsize>,
}

impl Default for Pace {
    fn default() -> Self {
        Self::new(Arc::default())
    }
}

impl Pace {
    fn new(unread: Arc<AtomicUsize>) -> Self {
        Self { left: PATIENCE, got: 0, unread }
    }

    pub async fn next<S, E>(&mut self, chunks: &mut S) -> Result<Option<Bytes>, String>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let asked = Instant::now();
        let chunk = tokio::time::timeout(self.left, chunks.next()).await.map_err(|_| STALLED.to_string())?;
        self.left = self.left.saturating_sub(asked.elapsed());
        self.unread.store(0, Ordering::Relaxed);
        let Some(chunk) = chunk else { return Ok(None) };
        let chunk = chunk.map_err(|e| format!("Upload failed: {e}"))?;
        self.got += chunk.len();
        if self.got >= LEAST {
            (self.left, self.got) = (PATIENCE, 0);
        }
        Ok(Some(chunk))
    }

    /// Read a part to its end without keeping it: a client reads the answer only after sending it all.
    pub async fn skip(&mut self, field: &mut Field<'_>) -> Result<(), String> {
        while self.next(field).await?.is_some() {}
        Ok(())
    }
}

fn too_much() -> ApiError {
    ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, "The upload form is too large")
}

/// How much text a form has carried so far.
#[derive(Default)]
pub struct Text {
    bytes: usize,
    values: usize,
}

impl Text {
    /// Count what a part's own headers say: its names are kept for as long as the form.
    pub fn count_names(&mut self, field: &Field<'_>) -> Result<(), ApiError> {
        let named: usize =
            [field.name(), field.file_name(), field.content_type()].into_iter().flatten().map(str::len).sum();
        self.bytes += named;
        if named > MAX_VALUE || self.bytes > MAX_TEXT { Err(too_much()) } else { Ok(()) }
    }

    pub async fn read(&mut self, field: &mut Field<'_>, pace: &mut Pace) -> Result<String, ApiError> {
        self.values += 1;
        let mut value = Vec::new();
        while let Some(chunk) = pace.next(field).await.map_err(ApiError::bad_request)? {
            self.bytes += chunk.len();
            if value.len() + chunk.len() > MAX_VALUE || self.bytes > MAX_TEXT {
                return Err(too_much());
            }
            value.extend_from_slice(&chunk);
        }
        if self.values > MAX_VALUES {
            return Err(too_much());
        }
        String::from_utf8(value).map_err(|_| ApiError::bad_request("Upload failed: a form value is not UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chunk of `size` bytes every `every` seconds, `count` times.
    fn sender(size: usize, every: u64, count: usize) -> impl Stream<Item = Result<Bytes, String>> + Unpin {
        Box::pin(futures::stream::unfold(0, move |n| async move {
            if n == count {
                return None;
            }
            tokio::time::sleep(Duration::from_secs(every)).await;
            Some((Ok(Bytes::from(vec![0u8; size])), n + 1))
        }))
    }

    async fn read_all(mut chunks: impl Stream<Item = Result<Bytes, String>> + Unpin, storing: u64) -> bool {
        let mut pace = Pace::default();
        loop {
            match pace.next(&mut chunks).await {
                Ok(Some(_)) => tokio::time::sleep(Duration::from_secs(storing)).await,
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_sender_that_stalls_is_dropped() {
        assert!(read_all(sender(LEAST, 50, 100), 0).await, "slow, but arriving");
        assert!(!read_all(sender(LEAST, 61, 2), 0).await, "stalled");
        assert!(!read_all(sender(1, 30, 100), 0).await, "a trickle holds memory as a stall does");
        assert!(read_all(sender(1, 1, 50), 600).await, "waiting for the bucket is not the sender's fault");
    }

    #[tokio::test]
    async fn a_part_whose_headers_never_end_is_cut_off() {
        let start = Bytes::from_static(b"--b\r\nContent-Disposition: form-data; name=\"");
        let filler = futures::stream::repeat(Bytes::from(vec![b'x'; 1 << 20])).take(64);
        let sent = Arc::new(AtomicUsize::new(0));
        let count = sent.clone();
        let body = futures::stream::iter([start]).chain(filler).map(move |chunk| {
            count.fetch_add(chunk.len(), Ordering::Relaxed);
            Ok::<_, std::io::Error>(chunk)
        });
        let request = Request::builder().header("content-type", "multipart/form-data; boundary=b");
        let request = request.body(Body::from_stream(body)).unwrap();
        let mut form = Form::from_request(request, &()).await.unwrap();
        assert!(form.next().await.is_err());
        assert!(sent.load(Ordering::Relaxed) <= MAX_UNREAD + (2 << 20), "read {sent:?} of it");
    }
}
