//! Sending an upload's form from the desktop: read piece by piece as the
//! connection takes it, and given up when it stops moving.

use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use reqwest::multipart;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::watch;

use crate::error::{ApiError, ApiResult};
use crate::http::{Client, Patience, answered};
use crate::transfer::{Form, Progress, Source, UploadFile, mime_for};

const PIECE: usize = 256 * 1024;

type Reader = Box<dyn AsyncRead + Send + Unpin>;

/// The file being sent. A connection the server reads nothing from keeps the form until it is
/// closed, so the upload's end takes the file back itself.
#[derive(Clone, Default)]
struct Opened(Arc<Mutex<Option<Reader>>>);

impl Opened {
    fn reader(&self) -> MutexGuard<'_, Option<Reader>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn read(&self) -> std::io::Result<Vec<u8>> {
        let mut piece = vec![0u8; PIECE];
        let read = std::future::poll_fn(|cx| {
            let mut buf = ReadBuf::new(&mut piece);
            let mut reader = self.reader();
            let Some(reader) = reader.as_mut() else {
                return std::task::Poll::Ready(Err(std::io::Error::other("the upload ended")));
            };
            Pin::new(reader).poll_read(cx, &mut buf).map_ok(|()| buf.filled().len())
        });
        let read = read.await?;
        piece.truncate(read);
        Ok(piece)
    }
}

/// Closes the file when the upload ends, however it ends.
struct Closes(Opened);

impl Drop for Closes {
    fn drop(&mut self) {
        self.0.reader().take();
    }
}

/// The file's part of the form. `taken` is told of every piece the connection asks for,
/// and dropped once it has them all.
async fn file_part(
    file: &UploadFile,
    opened: Opened,
    progress: Arc<Progress>,
    taken: watch::Sender<()>,
) -> ApiResult<multipart::Part> {
    let (reader, len): (Reader, u64) = match &file.source {
        Source::Bytes(bytes) => (Box::new(std::io::Cursor::new(bytes.clone())), bytes.len() as u64),
        Source::Path(path) => {
            let handle = tokio::fs::File::open(path)
                .await
                .map_err(|e| ApiError::local(format!("Cannot read {}: {e}", path.display())))?;
            (Box::new(handle), file.size)
        }
    };
    *opened.reader() = Some(reader);
    let pieces = futures::stream::unfold((opened, progress, taken), |(opened, progress, taken)| async move {
        taken.send_replace(());
        let piece = opened.read().await;
        if let Ok(piece) = &piece {
            if piece.is_empty() {
                return None;
            }
            progress.done.fetch_add(piece.len() as u64, Ordering::Relaxed);
        }
        Some((piece.map(bytes::Bytes::from), (opened, progress, taken)))
    });
    let part = multipart::Part::stream_with_length(reqwest::Body::wrap_stream(pieces), len);
    part.file_name(file.name.clone()).mime_str(&mime_for(&file.name)).map_err(ApiError::network)
}

/// Ends when the upload has stopped moving, or the answer to a whole one does not come.
async fn given_up(mut taken: watch::Receiver<()>, patience: Patience) -> ApiError {
    loop {
        match tokio::time::timeout(patience.stall, taken.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => break,
            Err(_) => return ApiError::local("Cannot reach the server: the upload stopped moving"),
        }
    }
    tokio::time::sleep(patience.answer).await;
    ApiError::local("Cannot reach the server: it did not answer after the upload")
}

impl Client {
    pub(crate) async fn send_form<T: DeserializeOwned>(
        &self,
        path: &str,
        form: Form<'_>,
        progress: Arc<Progress>,
    ) -> ApiResult<T> {
        let (tell, taken) = watch::channel(());
        let work = async {
            let closes = Closes(Opened::default());
            let file = file_part(form.file, closes.0.clone(), progress.clone(), tell).await?;
            let texts = form.texts.into_iter().fold(multipart::Form::new(), |f, (name, value)| f.text(name, value));
            let request = self.upload_request(path).multipart(texts.part(form.part, file));
            let answer = async {
                let response = request.send().await.map_err(ApiError::network)?;
                let status = response.status();
                match response.text().await {
                    Err(err) if status.is_success() => Err(ApiError::network(err)),
                    text => answered(status, &text.unwrap_or_default()),
                }
            };
            tokio::select! {
                answer = answer => answer,
                err = given_up(taken, self.patience()) => Err(err),
            }
        };
        progress.unless_cancelled(work).await
    }
}
