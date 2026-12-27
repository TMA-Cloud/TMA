//! What the document server reports about an editing session, saves above all.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::cors;
use crate::auth::jwt;
use crate::middleware::ReqCtx;
use crate::services::audit::Event;
use crate::services::onlyoffice::{self as oo, SaveOutcome, Session};
use crate::state::AppState;
use crate::util::is_valid_id;

/// The callback's verified payload: the JWT in the body or the Authorization header.
fn verified_payload(body: &Value, headers: &HeaderMap, secret: &str) -> Option<Value> {
    let token =
        body.get("token").and_then(Value::as_str).filter(|t| !t.is_empty()).map(String::from).or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
        })?;
    let claims = jwt::verify_value(secret, &token, false)?;
    match claims.get("payload") {
        Some(inner @ Value::Object(_)) => Some(inner.clone()),
        _ => Some(claims),
    }
}

/// Status 2 (closed with changes) and 6 (force-save) carry a URL to the new
/// version. On `{"error":0}` the document server drops its copy of the edits, so
/// a save that failed must answer 1; only one with nowhere to go answers 0.
pub async fn callback(
    State(state): State<AppState>,
    ctx: ReqCtx,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let reply = |status: StatusCode, error: i32| {
        cors((status, Json(json!({ "error": error }))).into_response(), "POST, OPTIONS")
    };
    let Some((oo_url, secret)) = state.settings.get().await.onlyoffice() else {
        tracing::error!("[ONLYOFFICE] Callback rejected - OnlyOffice JWT secret not configured");
        return reply(StatusCode::UNAUTHORIZED, 1);
    };
    let raw: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(payload) = verified_payload(&raw, &headers, &secret) else {
        tracing::warn!("[ONLYOFFICE] Callback rejected - missing or invalid JWT signature");
        return reply(StatusCode::UNAUTHORIZED, 1);
    };
    let status = payload.get("status").and_then(Value::as_i64).unwrap_or(-1);
    let key = payload.get("key").and_then(Value::as_str).unwrap_or_default().to_string();
    match status {
        2 | 4 => oo::unregister_open_document(&state, &key).await,
        // Someone joined or left: the session is still open.
        1 => oo::editing::renew(&state, &key).await,
        _ => {}
    }
    if status == 3 {
        tracing::error!(key, "[ONLYOFFICE] Document saving error");
    }
    let error = match payload.get("url").and_then(Value::as_str) {
        Some(url) if matches!(status, 2 | 6) => save(&state, ctx, &key, url, &oo_url, status == 2).await,
        _ => 0,
    };
    // Freed only once saved, or the next person could edit the version from before. A failed
    // save is held for as long as the document server may try again; then the lock runs out.
    match (status, error) {
        (2 | 4, 0) => oo::editing::end(&state, &key).await,
        (2, _) => oo::editing::renew(&state, &key).await,
        _ => {}
    }
    reply(StatusCode::OK, error)
}

/// Save the document at `url` over the file `key` names; the `error` to answer.
async fn save(state: &AppState, ctx: ReqCtx, key: &str, url: &str, oo_url: &str, closing: bool) -> i32 {
    let Some((owner, file_id)) = oo::parse_document_key(key).filter(|(o, f)| is_valid_id(o) && is_valid_id(f)) else {
        tracing::error!(key, "[ONLYOFFICE] Could not parse document key");
        return 0;
    };
    let ctx = ReqCtx { user_id: Some(owner.clone()), owner_id: Some(owner.clone()), role: Some("owner"), ..ctx };
    let failed = |reason: &str| {
        let event = Event::new("document.save").failure().resource("file", Some(&file_id));
        state.audit.log(&ctx, event.meta(json!({ "reason": reason, "savedVia": "onlyoffice" })));
    };
    if !oo::is_allowed_download_url(url, oo_url) {
        tracing::error!(url, "[ONLYOFFICE] Blocked save URL outside the document server");
        failed("blocked_url");
        return 1;
    }
    let session = Session { key, owner: &owner, file_id: &file_id, closing };
    match oo::save_document(state, &session, url, oo_url).await {
        Ok(SaveOutcome::Saved { name, new_size, old_size }) => {
            state.audit.log(
                &ctx,
                Event::new("document.save").resource("file", Some(&file_id)).meta(
                    json!({ "fileName": name, "fileSize": new_size, "oldSize": old_size, "savedVia": "onlyoffice" }),
                ),
            );
            tracing::info!(file_id, new_size, old_size, "Document saved via ONLYOFFICE");
            0
        }
        Ok(SaveOutcome::Copied { name, size }) => {
            let meta = json!({ "fileName": name, "fileSize": size, "savedVia": "onlyoffice", "conflictedCopy": true });
            state.audit.log(&ctx, Event::new("document.save").resource("file", Some(&file_id)).meta(meta));
            0
        }
        Ok(SaveOutcome::Outdated) => {
            tracing::warn!(file_id, "[ONLYOFFICE] The file changed since this session opened it");
            failed("outdated");
            1
        }
        Ok(SaveOutcome::NotFound) => {
            tracing::error!(file_id, "[ONLYOFFICE] File not found or key account does not own it");
            0
        }
        Ok(SaveOutcome::QuotaExceeded) => {
            tracing::warn!(file_id, "[ONLYOFFICE] Save rejected because storage quota would be exceeded");
            failed("storage_limit");
            1
        }
        Err(err) => {
            tracing::error!(error = %format!("{err:#}"), "[ONLYOFFICE] Callback error");
            failed("save_failed");
            1
        }
    }
}
