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
        // One letter over and over, slowly enough for two to run at once.
        "slow-a" | "slow-b" => {
            let part = Bytes::from(id[5..].repeat(1000));
            let parts = futures::stream::unfold(0, move |n| {
                let part = part.clone();
                async move {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    (n < 8).then_some((Ok::<_, std::io::Error>(part), n + 1))
                }
            });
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
    let err = client.upload(&file, &options, stopped).await.unwrap_err();
    assert_eq!(err.message, tma_client::CANCELLED, "a cancelled upload is neither finished nor failed");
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

/// Every multi-selection is suggested as download.zip, so two downloads often share a name.
#[tokio::test]
async fn downloads_to_one_name_never_mix() {
    let (client, _) = serve(STORED).await;
    let dir = temp("same-name");
    let dest = dir.join("download.zip");
    std::fs::write(dir.join("download.zip.part"), "the user's own").unwrap();
    // Left by the app when it was closed during a download, and longer than what comes now.
    std::fs::write(dir.join("download.zip.tma.part"), "x".repeat(50_000)).unwrap();
    let (a, b) = tokio::join!(
        client.download_to("slow-a", &dest, Progress::new(0)),
        client.download_to("slow-b", &dest, Progress::new(0))
    );
    a.unwrap();
    b.unwrap();
    let saved = std::fs::read_to_string(&dest).unwrap();
    assert!(saved == "a".repeat(8000) || saved == "b".repeat(8000), "one of them, whole");
    assert_eq!(std::fs::read_to_string(dir.join("download.zip.part")).unwrap(), "the user's own");
    let mut left = names(&dir);
    left.sort();
    assert_eq!(left, ["download.zip", "download.zip.part"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// On Windows and macOS these are one file.
#[tokio::test]
async fn downloads_to_names_that_differ_in_case_never_mix() {
    let (client, _) = serve(STORED).await;
    let dir = temp("same-name-but-case");
    let (upper, lower) = (dir.join("Report.txt"), dir.join("report.txt"));
    let (a, b) = tokio::join!(
        client.download_to("slow-a", &upper, Progress::new(0)),
        client.download_to("slow-b", &lower, Progress::new(0))
    );
    a.unwrap();
    b.unwrap();
    for name in names(&dir) {
        let saved = std::fs::read_to_string(dir.join(&name)).unwrap();
        assert!(saved == "a".repeat(8000) || saved == "b".repeat(8000), "{name} holds a mix of {} bytes", saved.len());
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The file it is written to first has a longer name than the download itself.
#[tokio::test]
async fn the_longest_names_can_be_downloaded() {
    let (client, _) = serve(STORED).await;
    let dir = temp("long");
    // File systems count bytes on Linux: 125 letters of 2 are 250.
    for name in [format!("{}.txt", "n".repeat(251)), format!("{}.txt", "\u{44f}".repeat(125))] {
        client.download_to("whole", &dir.join(&name), Progress::new(0)).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(&name)).unwrap(), "all of it");
    }
    assert_eq!(names(&dir).len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_download_that_cannot_take_its_name_leaves_nothing() {
    let (client, _) = serve(STORED).await;
    let dir = temp("taken");
    let dest = dir.join("a.txt");
    std::fs::create_dir_all(dest.join("a folder")).unwrap();
    assert!(client.download_to("whole", &dest, Progress::new(0)).await.is_err());
    assert_eq!(names(&dir), ["a.txt"]);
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

/// Whether this process still has the file at `path` open.
#[cfg(windows)]
fn is_open(path: &std::path::Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).share_mode(0).open(path).is_err()
}

#[cfg(target_os = "linux")]
fn is_open(path: &std::path::Path) -> bool {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .flatten()
        .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|p| p == path))
}

/// The connection cannot be given up before what it holds is sent, which such a server never lets happen.
#[cfg(any(windows, target_os = "linux"))]
#[tokio::test]
async fn an_upload_that_ends_lets_go_of_the_file_though_the_server_reads_nothing() {
    use std::time::Duration;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let held = tokio::spawn(async move {
        let mut connections = Vec::new();
        while let Ok((connection, _)) = listener.accept().await {
            connections.push(connection);
        }
    });
    let dir = std::fs::canonicalize(temp("held")).unwrap();
    let path = dir.join("big.bin");
    let size = 64 * 1024 * 1024;
    std::fs::File::create(&path).unwrap().set_len(size).unwrap();
    let source = Source::Path(path.clone());
    let file = UploadFile { name: "big.bin".into(), size, source, modified_ms: None, relative_dir: None };

    let stall = tma_client::Patience { stall: Duration::from_millis(500), ..Default::default() };
    for (patience, cancel) in [(tma_client::Patience::default(), true), (stall, false)] {
        let client = Client::with_patience(&address, patience).unwrap();
        let progress = Progress::new(size);
        let watched = progress.clone();
        let (path, file) = (path.clone(), file.clone());
        let upload = tokio::spawn(async move { client.upload(&file, &UploadOptions::default(), watched).await });
        while progress.done.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(is_open(&path));
        if cancel {
            tokio::time::sleep(Duration::from_millis(300)).await;
            progress.cancel();
        }
        assert!(upload.await.unwrap().is_err());
        assert!(progress.done.load(Ordering::Relaxed) < size, "the server read nothing");
        // A read under way is finished first.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!is_open(&path), "cancelled: {cancel}");
    }
    held.abort();
    let _ = std::fs::remove_dir_all(dir);
}
