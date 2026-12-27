//! Transfers and refusals against a stand-in server: what goes over the wire,
//! and what is left on disk when a transfer breaks.
#![cfg(not(target_arch = "wasm32"))]
#![expect(clippy::unwrap_used, reason = "tests fail loudly on purpose")]

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use tma_client::{ApiError, Client, Progress, Source, UploadFile, UploadOptions};

type Seen = Arc<Mutex<Vec<(HeaderMap, String)>>>;

async fn serve(answer: impl IntoResponse + Clone + Send + Sync + 'static) -> (Client, Seen) {
    let seen = Seen::default();
    let record = move |State(seen): State<Seen>, headers: HeaderMap, body: Bytes| async move {
        seen.lock().unwrap().push((headers, String::from_utf8_lossy(&body).to_string()));
        answer.into_response()
    };
    let app = Router::new()
        .route("/api/files/upload/bulk", post(record.clone()))
        .route("/api/files/{id}/replace", post(record.clone()))
        .route("/api/files/{id}/download", get(download))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (client, seen)
}

async fn download(Path(id): Path<String>) -> Response {
    match id.as_str() {
        "whole" => "all of it".into_response(),
        // Never ends, and does not say so.
        "endless" => {
            let part = Bytes::from(vec![0u8; 4 * 1024 * 1024]);
            let parts = futures::stream::repeat_with(move || Ok::<_, std::io::Error>(part.clone()));
            Body::from_stream(parts).into_response()
        }
        // Promises more than it sends, as when the connection is lost half way.
        "cut" => {
            let parts = futures::stream::iter([Ok("half"), Err(std::io::Error::other("lost"))]);
            ([(header::CONTENT_LENGTH, "100")], Body::from_stream(parts)).into_response()
        }
        _ => (StatusCode::NOT_FOUND, r#"{"message":"File not found"}"#).into_response(),
    }
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tma-client-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn names(dir: &PathBuf) -> Vec<String> {
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect()
}

/// The value of one text field of a multipart body.
fn field<'a>(body: &'a str, name: &str) -> Option<&'a str> {
    let rest = body.split(&format!("name=\"{name}\"")).nth(1)?;
    rest.split("\r\n\r\n").nth(1)?.split("\r\n").next()
}

const STORED: &str = r#"{"files":[{"id":"1","name":"a.txt","type":"file","modified":"2026-01-02T03:04:05Z"}],
        "total":1,"successful":1,"failedCount":0}"#;

#[tokio::test]
async fn uploads_stream_from_disk_with_their_place_and_date() {
    let (client, seen) = serve(STORED).await;
    let dir = temp("upload");
    std::fs::write(dir.join("a.txt"), "contents").unwrap();
    let file = UploadFile {
        name: "a.txt".into(),
        size: 8,
        source: Source::Path(dir.join("a.txt")),
        modified_ms: Some(1_700_000_000_000),
        relative_dir: Some("Photos/2026/".into()),
    };
    let progress = Progress::new(8);
    let options = UploadOptions { parent_id: Some("folder".into()) };
    client.upload(&file, &options, progress.clone()).await.unwrap();
    assert_eq!(progress.done.load(Ordering::Relaxed), 8);
    let (headers, body) = seen.lock().unwrap()[0].clone();
    // The server takes writes only with this header (CSRF), and lets the desktop app in by the other.
    assert_eq!(headers["x-requested-with"], "XMLHttpRequest");
    assert_eq!(headers[tma_core::DESKTOP_HEADER_NAME], tma_core::DESKTOP_HEADER_VALUE);
    assert_eq!(field(&body, "parentId"), Some("folder"));
    assert_eq!(field(&body, "relativePaths"), Some("Photos/2026/a.txt"));
    assert_eq!(field(&body, "lastModifiedTimes"), Some("1700000000000"));
    assert_eq!(field(&body, "files"), Some("contents"));

    let stopped = Progress::new(8);
    stopped.cancel();
    assert!(client.upload(&file, &options, stopped).await.is_err(), "a cancelled upload is not a finished one");
    let _ = std::fs::remove_dir_all(dir);
}

/// A 200 answer can still say that the file was refused.
#[tokio::test]
async fn a_refused_file_in_a_good_answer_is_an_error() {
    let refused = r#"{"files":[],"failed":[{"fileName":"a.txt","error":"Name taken"}],
        "total":1,"successful":0,"failedCount":1}"#;
    let (client, _) = serve(refused).await;
    let source = Source::Bytes(Bytes::from_static(b"x"));
    let file = UploadFile { name: "a.txt".into(), size: 1, source, modified_ms: None, relative_dir: None };
    let err = client.upload(&file, &UploadOptions::default(), Progress::new(1)).await.unwrap_err();
    assert_eq!(err.message, "Name taken");
}

#[tokio::test]
async fn a_save_from_an_old_copy_is_a_conflict() {
    let (client, seen) = serve((StatusCode::CONFLICT, r#"{"message":"Newer copy"}"#)).await;
    let source = Source::Bytes(Bytes::from_static(b"x"));
    let file = UploadFile { name: "a.txt".into(), size: 1, source, modified_ms: None, relative_dir: None };
    let err: ApiError = client.replace_from("1", &file, Some(7), Progress::new(1)).await.unwrap_err();
    assert!(err.is_conflict());
    assert_eq!(err.message, "Newer copy");
    assert_eq!(field(&seen.lock().unwrap()[0].1, "baseVersion"), Some("7"));
}

/// A broken download leaves the file that was there, and nothing half-written.
#[tokio::test]
async fn downloads_land_whole_or_not_at_all() {
    let (client, _) = serve(STORED).await;
    let dir = temp("download");
    let dest = dir.join("a.txt");
    client.download_to("whole", &dest, Progress::new(0)).await.unwrap();
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "all of it");

    let stopped = Progress::new(0);
    stopped.cancel();
    for (id, progress) in [("cut", Progress::new(0)), ("missing", Progress::new(0)), ("whole", stopped)] {
        assert!(client.download_to(id, &dest, progress).await.is_err(), "{id}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "all of it", "{id}");
        assert_eq!(names(&dir), ["a.txt"], "{id}");
    }
    assert!(client.download_with("cut", |_| Ok(())).await.is_err(), "Cloud Drive must not keep half a file");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_restored_session_is_sent_and_read_back() {
    let (client, seen) = serve(STORED).await;
    assert_eq!(client.session_token(), None);
    client.restore_session("abc");
    assert_eq!(client.reconnected().session_token().as_deref(), Some("abc"));
    let source = Source::Bytes(Bytes::from_static(b"x"));
    let file = UploadFile { name: "a.txt".into(), size: 1, source, modified_ms: None, relative_dir: None };
    client.reconnected().upload(&file, &UploadOptions::default(), Progress::new(1)).await.unwrap();
    assert_eq!(seen.lock().unwrap()[0].0[header::COOKIE], "token=abc");
}

/// The viewer holds a picture in memory, so a server cannot make it read without end.
#[tokio::test]
async fn reading_into_memory_stops_at_a_limit() {
    let (client, _) = serve("").await;
    assert_eq!(client.file_bytes("whole").await.unwrap(), "all of it");
    let refused = client.file_bytes("endless").await.unwrap_err();
    assert!(refused.message.contains("too large"), "{}", refused.message);
}
