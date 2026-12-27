//! A stand-in server in memory. It answers with the shared API types, applies
//! changes to its files and keeps every request for the checks.

use std::sync::{Arc, Mutex, MutexGuard};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State as Shared;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tma_core::api::{FileInfo, FileItem, ItemType, StorageStatus, StorageUsage, User};

pub struct State {
    pub user: User,
    pub first_user: bool,
    pub storage: bool,
    pub onlyoffice: bool,
    pub desktop_only: bool,
    pub mfa: bool,
    /// Sessions are refused, as after signing out everywhere.
    pub signed_out: bool,
    pub files: Vec<FileItem>,
    /// "METHOD /path?query" and the body of every request, in order.
    pub requests: Vec<(String, Value)>,
}

pub struct Server {
    pub base: String,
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
            onlyoffice: true,
            desktop_only: false,
            mfa: false,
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
        let app = Router::new().fallback(answer).with_state(state.clone());
        runtime.spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base, state, _runtime: runtime }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The bodies sent to `request` ("POST /api/files/rename"), in order.
    pub fn sent(&self, request: &str) -> Vec<Value> {
        self.state().requests.iter().filter(|(r, _)| r == request).map(|(_, body)| body.clone()).collect()
    }

    pub fn asked(&self, request: &str) -> bool {
        self.state().requests.iter().any(|(r, _)| r == request)
    }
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
    let mut s = state.lock().unwrap();
    s.requests.push((format!("{method} {uri}"), body.clone()));
    let query = uri.query().unwrap_or_default().to_string();
    let request = format!("{method} {}", uri.path());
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
    match signed_in(&mut s, &request, &query, &body) {
        Some(value) => axum::Json(value).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "Not in the stand-in server"),
    }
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
    let param = |name: &str| query.split('&').find_map(|p| p.strip_prefix(&format!("{name}=")));
    match request {
        "GET /api/profile" => Some(json!(s.user)),
        "POST /api/logout" => Some(json!({})),
        "GET /api/files" => live(&|f| f.parent_id.as_deref() == param("parentId")),
        "GET /api/files/starred" => live(&|f| f.starred),
        "GET /api/files/shared" => live(&|f| f.shared),
        "GET /api/files/recent" => live(&|f| !f.is_folder()),
        "GET /api/files/search" => live(&|f| f.name.to_lowercase().contains(param("q").unwrap_or("?"))),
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
            change(s, body, |f| f.shared = on);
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
        "GET /api/files/sheet/info" | "GET /api/files/inner/info" => {
            let id = request.split('/').nth(3)?;
            let file = s.files.iter().find(|f| f.id == id)?;
            let nested = file.parent_id.is_some();
            Some(json!(FileInfo {
                id: file.id.clone(),
                name: file.name.clone(),
                size: file.size,
                location_path: if nested { vec!["Projects".into()] } else { Vec::new() },
                location_ids: if nested { vec!["folder".into()] } else { Vec::new() },
                ..FileInfo::default()
            }))
        }
        "GET /api/user/storage" => {
            Some(json!(StorageUsage { used: 1 << 20, total: Some(1 << 30), free: Some((1 << 30) - (1 << 20)) }))
        }
        "GET /api/user/storage-status" => {
            Some(json!(StorageStatus { configured: s.storage, can_configure: s.first_user }))
        }
        "GET /api/user/signup-status" => Some(json!({
            "signupEnabled": true, "canToggle": s.first_user, "canToggleDesktopOnly": s.first_user,
            "desktopOnly": s.desktop_only,
        })),
        "PUT /api/user/desktop-only-config" => {
            s.desktop_only = body["enabled"] == true;
            Some(json!({ "enabled": s.desktop_only }))
        }
        "GET /api/user/onlyoffice-configured" => Some(json!({ "configured": s.onlyoffice })),
        "GET /api/user/max-upload-size-config" => Some(json!({ "maxBytes": 1 << 20 })),
        "GET /api/mfa/status" => Some(json!({ "enabled": s.mfa })),
        "GET /api/mfa/backup-codes/count" => Some(json!({ "count": 4 })),
        "POST /api/mfa/backup-codes/regenerate" => Some(json!({ "backupCodes": ["NEWC-ODES"] })),
        "GET /api/version" => Some(json!({ "server": "1.0.0", "web": "1.0.0", "desktop": "1.0.0" })),
        "GET /api/version/latest" => Some(json!({ "server": "1.0.0", "web": "1.0.0", "desktop": "999.0.0" })),
        "POST /api/onlyoffice/ticket/sheet" => Some(json!({ "url": "http://docs.test/open/sheet" })),
        _ => None,
    }
}

fn links(body: &Value) -> Value {
    let links: serde_json::Map<String, Value> =
        ids(body).into_iter().map(|id| (id.clone(), json!(format!("http://share.test/s/{id}")))).collect();
    json!({ "links": links })
}
