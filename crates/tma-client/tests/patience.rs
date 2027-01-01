//! How long a transfer waits: as long as it moves, and not much longer.
#![cfg(not(target_arch = "wasm32"))]
#![expect(clippy::unwrap_used, reason = "tests fail loudly on purpose")]

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::DefaultBodyLimit;
use axum::routing::post;
use futures::StreamExt;
use tma_client::{ApiError, CANCELLED, Client, Patience, Progress, Source, UploadFile, UploadOptions};

const MB: usize = 1024 * 1024;
const STORED: &str = r#"{"files":[{"id":"1","name":"a.bin","type":"file","modified":"2026-01-02T03:04:05Z"}],
        "total":1,"successful":1,"failedCount":0}"#;
const READ: Duration = Duration::from_millis(400);
const PATIENCE: Patience = Patience { read: READ, stall: READ, answer: Duration::from_millis(1200) };

/// What the server does with an upload.
#[derive(Clone, Copy)]
struct Server {
    /// The wait after each megabyte read; `None` reads nothing at all.
    per_mb: Option<Duration>,
    /// The wait between the last byte and the answer.
    before_answer: Duration,
}

async fn serve(server: Server) -> Client {
    let store = move |body: Body| async move {
        let mut chunks = body.into_data_stream();
        let Some(per_mb) = server.per_mb else { return std::future::pending().await };
        let mut read = 0;
        while let Some(chunk) = chunks.next().await {
            read += chunk.unwrap().len();
            while read >= MB {
                read -= MB;
                tokio::time::sleep(per_mb).await;
            }
        }
        tokio::time::sleep(server.before_answer).await;
        STORED
    };
    let app = Router::new().route("/api/files/upload/bulk", post(store)).layer(DefaultBodyLimit::disable());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::with_patience(&format!("http://{}", listener.local_addr().unwrap()), PATIENCE).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    client
}

/// How an upload of `size` bytes ends, and after how long.
async fn upload(server: Server, size: usize, progress: std::sync::Arc<Progress>) -> (Result<(), ApiError>, Duration) {
    let client = serve(server).await;
    let source = Source::Bytes(vec![0u8; size].into());
    let file = UploadFile { name: "a.bin".into(), size: size as u64, source, modified_ms: None, relative_dir: None };
    let started = Instant::now();
    let result = client.upload(&file, &UploadOptions::default(), progress).await;
    (result.map(drop), started.elapsed())
}

#[tokio::test]
async fn a_slow_upload_may_take_longer_than_any_wait() {
    let server = Server { per_mb: Some(Duration::from_millis(50)), before_answer: Duration::ZERO };
    let (result, took) = upload(server, 40 * MB, Progress::new(0)).await;
    result.unwrap();
    assert!(took > PATIENCE.answer + READ, "too quick to prove anything: {took:?}");
}

#[tokio::test]
async fn an_upload_that_stops_moving_fails() {
    let server = Server { per_mb: None, before_answer: Duration::ZERO };
    let (result, took) = upload(server, 64 * MB, Progress::new(0)).await;
    assert!(result.unwrap_err().message.contains("stopped moving"));
    assert!(took < READ * 5, "{took:?}");
}

/// The server stores a large file for a while after its last byte, but not for ever.
#[tokio::test]
async fn the_answer_to_a_whole_upload_has_its_own_wait() {
    let server = |wait| Server { per_mb: Some(Duration::ZERO), before_answer: wait };
    upload(server(READ * 2), 10, Progress::new(0)).await.0.unwrap();
    let (result, took) = upload(server(Duration::from_secs(60)), 10, Progress::new(0)).await;
    assert!(result.unwrap_err().message.contains("did not answer"));
    assert!(took < PATIENCE.answer * 3, "{took:?}");
}

#[tokio::test]
async fn cancelling_ends_an_upload_that_waits_for_the_server() {
    let progress = Progress::new(0);
    let cancel = progress.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });
    let server = Server { per_mb: Some(Duration::ZERO), before_answer: Duration::from_secs(60) };
    let (result, took) = upload(server, 10, progress).await;
    assert_eq!(result.unwrap_err().message, CANCELLED);
    assert!(took < PATIENCE.answer, "{took:?}");
}
