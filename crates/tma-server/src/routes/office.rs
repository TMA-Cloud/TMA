//! `/office/`: the pages that show and edit office documents in the browser. The tma-office
//! container serves them, and they are passed on from here so they are part of this site: they use
//! the API with the person's own session.

use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{OriginalUri, Request, State};
use axum::http::{HeaderName, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use serde_json::json;

use crate::middleware::site_policy;
use crate::pages::office::not_running_page;
use crate::state::AppState;

/// What tma-office needs to know. Never the cookies: its files are the same for everyone.
const ASKED: [HeaderName; 5] =
    [header::ACCEPT, header::ACCEPT_ENCODING, header::IF_NONE_MATCH, header::IF_MODIFIED_SINCE, header::RANGE];
const ANSWERED: [HeaderName; 11] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONTENT_ENCODING,
    header::CONTENT_RANGE,
    header::CONTENT_SECURITY_POLICY,
    header::ACCEPT_RANGES,
    header::CACHE_CONTROL,
    header::ETAG,
    header::LAST_MODIFIED,
    header::LOCATION,
    header::VARY,
];
/// For a whole file, which someone on a slow line takes minutes to download.
const LONGEST: Duration = Duration::from_secs(3600);

pub async fn serve(State(state): State<AppState>, OriginalUri(uri): OriginalUri, req: Request) -> Response {
    let asked = uri.path_and_query().map_or(uri.path(), |p| p.as_str());
    let mut request = state.office_http.get(format!("{}{asked}", state.config.office_url)).timeout(LONGEST);
    for name in ASKED {
        // tma-office does not compare the version of a part that is asked for; the whole file is never wrong.
        if name == header::RANGE && req.headers().contains_key(header::IF_RANGE) {
            continue;
        }
        if let Some(value) = req.headers().get(&name) {
            request = request.header(name, value);
        }
    }
    let answer = match request.send().await {
        Ok(answer) => answer,
        Err(error) => {
            tracing::warn!(%error, "tma-office can't be reached");
            let page = req.headers().get(header::ACCEPT).is_some_and(|a| a.as_bytes().starts_with(b"text/html"));
            let status = StatusCode::SERVICE_UNAVAILABLE;
            return if page {
                (status, Html(not_running_page())).into_response()
            } else {
                (status, Json(json!({ "message": "tma-office is not running" }))).into_response()
            };
        }
    };
    let mut response = Response::builder().status(answer.status());
    for name in ANSWERED {
        if let Some(value) = answer.headers().get(&name) {
            response = response.header(name, value);
        }
    }
    // Only tma-office knows its inline scripts. A browser keeps to both policies, so it can't loosen this one.
    // A page prints from a frame that holds the PDF it made, which Safari shows only if this lets the page be
    // around it.
    if answer.headers().contains_key(header::CONTENT_SECURITY_POLICY) {
        response = response.header(header::CONTENT_SECURITY_POLICY, site_policy("'unsafe-inline'", "blob:", "'self'"));
    }
    response.body(Body::from_stream(answer.bytes_stream())).unwrap_or_else(|error| {
        tracing::error!(%error, "tma-office gave an answer that can't be passed on");
        StatusCode::BAD_GATEWAY.into_response()
    })
}
