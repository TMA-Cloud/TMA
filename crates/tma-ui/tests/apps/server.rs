//! A stand-in server in memory. It answers with the shared API types, applies
//! changes to its files and keeps every request for the checks.

use std::sync::{Arc, Mutex, MutexGuard};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State as Shared;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tma_core::api::{FileInfo, FileItem, FolderInfo, ItemType, StorageStatus, StorageUsage, User};

pub struct State {
    pub user: User,
    pub first_user: bool,
    pub storage: bool,
    pub desktop_only: bool,
    pub mfa: bool,
    /// Requests ("POST /api/files/move") that are refused with `REFUSAL`.
    pub refused: Vec<&'static str>,
    /// Requests that get no answer while they are listed here; "POST /api/files/rename Second"
    /// holds only the one that sends this name or cursor.
    pub held: Vec<&'static str>,
    /// How long every page of a folder takes.
    pub page_time: std::time::Duration,
    /// The list of users goes on after its first page.
    pub more_users: bool,
    /// How many accounts are listed besides the signed-in one.
    pub other_users: usize,
    /// Lists of people and devices have someone in them, with long names.
    pub people: bool,
    /// Sessions are refused, as after signing out everywhere.
    pub signed_out: bool,
    pub files: Vec<FileItem>,
    /// "METHOD /path?query" and the body of every request, in order.
    pub requests: Vec<(String, Value)>,
}

pub const REFUSAL: &str = "The stand-in server refused this";

pub struct Server {
    pub base: String,
    events: tokio::sync::broadcast::Sender<()>,
    state: Arc<Mutex<State>>,
    _runtime: tokio::runtime::Runtime,
}

pub fn item(id: &str, name: &str, parent: Option<&str>) -> FileItem {
    let mime = match name.rsplit('.').next() {
        Some("png") => Some("image/png".to_string()),
        _ => None,
    };
    FileItem {
        id: id.into(),
        name: name.into(),
        item_type: if name.contains('.') { ItemType::File } else { ItemType::Folder },
        size: Some(1024),
        modified: "2026-01-02T03:04:05Z".parse().unwrap(),
        mime_type: mime,
        parent_id: parent.map(String::from),
        ..FileItem::default()
    }
}

impl Server {
    pub fn start() -> Self {
        let state = Arc::new(Mutex::new(State {
            user: User { id: "ada".into(), email: "ada@example.test".into(), ..User::default() },
            first_user: true,
            storage: true,
            desktop_only: false,
            mfa: false,
            refused: Vec::new(),
            held: Vec::new(),
            page_time: std::time::Duration::ZERO,
            more_users: false,
            other_users: 0,
            people: false,
            signed_out: false,
            files: vec![
                item("folder", "Projects", None),
                item("sheet", "Budget.xlsx", None),
                item("photo", "Holiday.png", None),
                item("zip", "Backup.zip", None),
                item("inner", "Plan.docx", Some("folder")),
            ],
            requests: Vec::new(),
        }));
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (events, _) = tokio::sync::broadcast::channel(1024);
        let sender = events.clone();
        let changes = axum::routing::get(move || async move { changes(sender.subscribe()) });
        let app = Router::new().route("/api/files/events", changes).fallback(answer).with_state(state.clone());
        runtime.spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base, events, state, _runtime: runtime }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Tell the apps that something changed, as after a change on another device.
    pub fn changed(&self) {
        self.events.send(()).unwrap();
    }

    /// The bodies sent to `request` ("POST /api/files/rename"), in order.
    pub fn sent(&self, request: &str) -> Vec<Value> {
        self.state().requests.iter().filter(|(r, _)| r == request).map(|(_, body)| body.clone()).collect()
    }

    /// How many pages of a folder were asked for.
    pub fn pages(&self) -> usize {
        self.state().requests.iter().filter(|(r, _)| r.starts_with("GET /api/files?")).count()
    }

    pub fn asked(&self, request: &str) -> bool {
        self.state().requests.iter().any(|(r, _)| r == request)
    }
}

fn changes(events: tokio::sync::broadcast::Receiver<()>) -> Response {
    let stream = futures::stream::unfold(events, |mut events| async {
        events.recv().await.ok()?;
        Some((Ok::<_, std::io::Error>("data: {\"type\":\"file.renamed\"}\n\n"), events))
    });
    ([(header::CONTENT_TYPE, "text/event-stream")], axum::body::Body::from_stream(stream)).into_response()
}

fn ids(body: &Value) -> Vec<String> {
    serde_json::from_value(body["ids"].clone()).unwrap_or_default()
}

async fn answer(
    Shared(state): Shared<Arc<Mutex<State>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = serde_json::from_slice(&body).unwrap_or_else(|_| Value::from(String::from_utf8_lossy(&body)));
    let query = uri.query().unwrap_or_default().to_string();
    let request = format!("{method} {}", uri.path());
    state.lock().unwrap().requests.push((format!("{method} {uri}"), body.clone()));
    let named = format!("{request} {}", body["name"].as_str().or(param(&query, "cursor")).unwrap_or_default());
    while state.lock().unwrap().held.iter().any(|h| *h == request || *h == named) {
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    if request == "GET /api/files" {
        let time = state.lock().unwrap().page_time;
        tokio::time::sleep(time).await;
    }
    let mut s = state.lock().unwrap();
    let refuse =
        |status: StatusCode, message: &str| (status, axum::Json(json!({ "message": message }))).into_response();
    match request.as_str() {
        "GET /api/signup-status" => return axum::Json(json!({ "signupEnabled": true })).into_response(),
        "POST /api/login" | "POST /api/signup" => {
            if body["password"] != "right-password" {
                return refuse(StatusCode::UNAUTHORIZED, "Invalid credentials");
            }
            if s.mfa && body["mfaCode"].is_null() {
                return refuse(StatusCode::BAD_REQUEST, "MFA code required");
            }
            if s.mfa && body["mfaCode"] != "123456" {
                return refuse(StatusCode::UNAUTHORIZED, "Invalid MFA code");
            }
            s.signed_out = false;
            let cookie = [(header::SET_COOKIE, "token=signed-in; Path=/; HttpOnly")];
            return (cookie, axum::Json(json!({ "user": s.user }))).into_response();
        }
        _ => {}
    }
    let cookie = headers.get(header::COOKIE).and_then(|c| c.to_str().ok()).unwrap_or_default();
    if s.signed_out || !cookie.contains("token=signed-in") {
        return refuse(StatusCode::UNAUTHORIZED, "Not authenticated");
    }
    if s.refused.contains(&request.as_str()) {
        return refuse(StatusCode::CONFLICT, REFUSAL);
    }
    if request == "GET /api/files" {
        return folder_page(&s, &query);
    }
    match signed_in(&mut s, &request, &query, &body) {
        Some(value) => axum::Json(value).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "Not in the stand-in server"),
    }
}

fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('='))
}

/// A folder's items in the order they were made, one page at a time; the cursor is where the next begins.
fn folder_page(s: &State, query: &str) -> Response {
    let number = |name: &str| param(query, name).and_then(|v| v.parse::<usize>().ok());
    let (from, limit) = (number("cursor").unwrap_or(0), number("limit").unwrap_or(200).min(500));
    let inside = |f: &&FileItem| f.deleted_at.is_none() && f.parent_id.as_deref() == param(query, "parentId");
    let files: Vec<&FileItem> = s.files.iter().filter(inside).collect();
    let page: Vec<&FileItem> = files.iter().copied().skip(from).take(limit).collect();
    let next = (from + page.len() < files.len()).then(|| [("x-next-cursor", (from + page.len()).to_string())]);
    (next, axum::Json(page)).into_response()
}

/// Get Info's answer, with the folders above the item.
fn info(s: &State, id: &str) -> Option<FileInfo> {
    let find = |id: &str| s.files.iter().find(|f| f.id == id);
    let file = find(id)?;
    let mut above = Vec::new();
    let mut parent = file.parent_id.as_deref();
    while let Some(folder) = parent.and_then(find) {
        above.insert(0, folder);
        parent = folder.parent_id.as_deref();
    }
    Some(FileInfo {
        id: file.id.clone(),
        name: file.name.clone(),
        size: file.size,
        folder_info: file.is_folder().then(|| FolderInfo { file_count: 1, folder_count: 1, ..FolderInfo::default() }),
        location_path: above.iter().map(|f| f.name.clone()).collect(),
        location_ids: above.iter().map(|f| f.id.clone()).collect(),
        ..FileInfo::default()
    })
}

fn change(s: &mut State, body: &Value, apply: impl Fn(&mut FileItem)) -> Option<Value> {
    let ids = ids(body);
    s.files.iter_mut().filter(|f| ids.contains(&f.id)).for_each(apply);
    Some(json!({ "message": "Done" }))
}

fn signed_in(s: &mut State, request: &str, query: &str, body: &Value) -> Option<Value> {
    let live = |keep: &dyn Fn(&FileItem) -> bool| {
        let files: Vec<&FileItem> = s.files.iter().filter(|f| f.deleted_at.is_none() && keep(f)).collect();
        Some(json!(files))
    };
    if let Some(id) = request.strip_prefix("GET /api/files/").and_then(|r| r.strip_suffix("/info")) {
        return info(s, id).map(|i| json!(i));
    }
    match request {
        "GET /api/profile" => Some(json!(s.user)),
        "POST /api/logout" => Some(json!({})),
        "GET /api/files/starred" => live(&|f| f.starred),
        "GET /api/files/shared" => live(&|f| f.shared),
        "GET /api/files/recent" => live(&|f| !f.is_folder()),
        "GET /api/files/search" => live(&|f| f.name.to_lowercase().contains(param(query, "q").unwrap_or("?"))),
        "GET /api/files/trash" => Some(json!(s.files.iter().filter(|f| f.deleted_at.is_some()).collect::<Vec<_>>())),
        "POST /api/files/folder" => {
            let made = item("made", body["name"].as_str()?, body["parentId"].as_str());
            s.files.push(made.clone());
            Some(json!(made))
        }
        "POST /api/files/rename" => {
            let file = s.files.iter_mut().find(|f| f.id == body["id"])?;
            file.name = body["name"].as_str()?.into();
            Some(json!(file))
        }
        "POST /api/files/delete" => change(s, body, |f| f.deleted_at = Some(jiff::Timestamp::now())),
        "POST /api/files/trash/restore" => change(s, body, |f| f.deleted_at = None),
        "POST /api/files/star" => change(s, body, |f| f.starred = body["starred"] == true),
        "POST /api/files/move" => change(s, body, |f| f.parent_id = body["parentId"].as_str().map(String::from)),
        "POST /api/files/copy" => Some(json!({ "message": "Queued", "jobId": "1" })),
        "GET /api/files/jobs/1" => Some(json!({ "jobId": "1", "status": "completed" })),
        "POST /api/files/trash/delete" | "POST /api/files/trash/empty" => {
            let ids = ids(body);
            s.files.retain(|f| f.deleted_at.is_none() || !ids.is_empty() && !ids.contains(&f.id));
            Some(json!({ "message": "Done" }))
        }
        "POST /api/files/share" => {
            let on = body["shared"] == true;
            let days = match body["expiry"].as_str() {
                Some("7d") => Some(7),
                Some("30d") => Some(30),
                _ => None,
            };
            let ends = days.map(|d| jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24 * d));
            change(s, body, |f| (f.shared, f.expires_at) = (on, ends.filter(|_| on)));
            Some(if on { links(body) } else { json!({}) })
        }
        "POST /api/files/share/links" => {
            let shared: Vec<&String> = s.files.iter().filter(|f| f.shared).map(|f| &f.id).collect();
            let asked = ids(body).into_iter().filter(|id| shared.contains(&id)).collect::<Vec<_>>();
            Some(links(&json!({ "ids": asked })))
        }
        "POST /api/files/upload/bulk" => {
            let text = body.as_str()?;
            let name = text.split("filename=\"").nth(1)?.split('"').next()?;
            let made = item("uploaded", name, None);
            s.files.push(made.clone());
            Some(json!({ "files": [made], "total": 1, "successful": 1, "failedCount": 0 }))
        }
        "GET /api/user/storage" => {
            Some(json!(StorageUsage { used: 1 << 20, total: Some(1 << 30), free: Some((1 << 30) - (1 << 20)) }))
        }
        "GET /api/user/storage-status" => {
            Some(json!(StorageStatus { configured: s.storage, can_configure: s.first_user }))
        }
        "GET /api/user/storage-config" => Some(json!({
            "configured": s.storage, "version": 1, "endpoint": "https://a-long-account-name.r2.cloudflarestorage.test",
            "bucket": "files", "region": "auto", "accessKeyIdMasked": "AKIA...WXYZ",
        })),
        "GET /api/user/signup-status" => Some(json!({
            "signupEnabled": true, "canToggle": s.first_user, "canToggleDesktopOnly": s.first_user,
            "desktopOnly": s.desktop_only,
        })),
        "PUT /api/user/desktop-only-config" => {
            s.desktop_only = body["enabled"] == true;
            Some(json!({ "enabled": s.desktop_only }))
        }
        "GET /api/user/max-upload-size-config" => Some(json!({ "maxBytes": 1 << 20 })),
        "GET /api/user/cloud-drive-config" => Some(json!({ "saveOnly": false, "canConfigure": s.first_user })),
        "GET /api/sessions" => Some(json!({ "sessions": listed(s, sessions()) })),
        "GET /api/user/sub-users" => Some(json!({ "subUsers": listed(s, sub_users()) })),
        "GET /api/user/active-clients" => Some(json!({ "clients": listed(s, clients()) })),
        "GET /api/user/all" => {
            let first = param(query, "cursor").is_none();
            let email = if first { s.user.email.as_str() } else { "grace@example.test" };
            let ids =
                std::iter::once(email.to_string()).chain((0..s.other_users).map(|n| format!("user{n}@example.test")));
            let user = |id: String| json!({ "id": id, "email": id, "createdAt": "2026-01-02T03:04:05Z" });
            let mut users: Vec<Value> = ids.map(user).collect();
            if s.people && first {
                // One with a limit of its own, and one who uses the first account's storage.
                let limited = json!({ "storageUsed": 900 << 20, "storageLimit": 1 << 30, "storageTotal": 1 << 30 });
                let sub = json!({ "name": "Bartholomew Featherstonehaugh", "parentUserId": s.user.email });
                for (id, more) in [("limited@example.test", limited), (LONG_EMAIL, sub)] {
                    let mut one = user(id.into());
                    one.as_object_mut()?.extend(more.as_object()?.clone());
                    users.push(one);
                }
            }
            Some(json!({
                "users": users,
                "nextCursor": (first && s.more_users).then_some("grace"),
            }))
        }
        "GET /api/user/orphans" => Some(json!({
            "scannedAt": "2026-01-02T03:04:05Z", "graceMinutes": 1440, "driver": "s3",
            "totals": { "storedObjects": 5, "databaseRows": 4, "skippedTooRecent": 0 },
            "storageOrphans": {
                "items": [{ "key": "lost-object", "size": 1024 }], "count": 1, "totalBytes": 1024, "truncated": false,
            },
            "databaseOrphans": { "items": [], "count": 0, "totalBytes": 0, "truncated": false },
        })),
        "POST /api/mfa/setup" => Some(json!({
            "secret": "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP",
            // One black pixel, drawn as large as a real code.
            "qrCode": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==",
        })),
        "GET /api/mfa/status" => Some(json!({ "enabled": s.mfa })),
        "GET /api/mfa/backup-codes/count" => Some(json!({ "count": 4 })),
        "POST /api/mfa/backup-codes/regenerate" => Some(json!({ "backupCodes": backup_codes() })),
        "POST /api/mfa/verify" => {
            s.mfa = true;
            Some(json!({ "message": "On", "backupCodes": backup_codes(), "shouldPromptSessions": true }))
        }
        "GET /api/version" => Some(json!({ "server": "1.0.0", "web": "1.0.0", "desktop": "1.0.0" })),
        "GET /api/version/latest" => Some(json!({ "server": "1.0.0", "web": "1.0.0", "desktop": "999.0.0" })),
        _ => None,
    }
}

fn listed(s: &State, people: Value) -> Value {
    if s.people { people } else { json!([]) }
}

const LONG_EMAIL: &str = "bartholomew.featherstonehaugh@accounting.example.test";
const TIME: &str = "2026-01-02T03:04:05Z";

fn sessions() -> Value {
    let agent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0";
    let session = |id: &str, current: bool| {
        json!({
            "id": id, "user_agent": agent, "ip_address": "2001:db8:85a3:8d3:1319:8a2e:370:7348", "created_at": TIME,
            "last_activity": TIME, "is_online": true, "isCurrent": current,
        })
    };
    json!([session("this", true), session("other", false)])
}

fn sub_users() -> Value {
    let user = |id: &str, permissions: &[&str]| {
        json!({
            "id": id, "email": LONG_EMAIL, "name": "Bartholomew Featherstonehaugh", "permissions": permissions,
            "createdAt": TIME,
        })
    };
    json!([
        user("some", &["files.upload", "files.download", "files.edit"]),
        user("two", &["files.delete", "files.restore"])
    ])
}

fn clients() -> Value {
    json!([{
        "id": "1", "userId": "some", "userName": "Bartholomew Featherstonehaugh", "userEmail": LONG_EMAIL,
        "appVersion": "10.12.14", "platform": "windows", "ipAddress": "2001:db8:85a3:8d3:1319:8a2e:370:7348",
        "lastSeenAt": TIME, "connectedSince": TIME,
    }])
}

fn links(body: &Value) -> Value {
    let links: serde_json::Map<String, Value> =
        ids(body).into_iter().map(|id| (id.clone(), json!(format!("http://share.test/s/{id}")))).collect();
    json!({ "links": links })
}

fn backup_codes() -> Vec<String> {
    std::iter::once("NEWC-ODES".to_string()).chain((0..9).map(|n| format!("MWMW-WMW{n}"))).collect()
}
