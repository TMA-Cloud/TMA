//! The HTTP plumbing every endpoint builds on: base URL, headers, cookies and
//! turning failed responses into `ApiError`.

use std::sync::{Arc, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{ApiError, ApiResult};

struct Inner {
    base: String,
    http: reqwest::Client,
    /// Uploads: `send_form` watches them itself, because reqwest's read timeout runs
    /// from the start of a request however fast its body goes out.
    #[cfg(not(target_arch = "wasm32"))]
    uploads: reqwest::Client,
    #[cfg(not(target_arch = "wasm32"))]
    patience: Patience,
    #[cfg(not(target_arch = "wasm32"))]
    jar: Arc<reqwest::cookie::Jar>,
}

/// How long the server may stay silent before a request is given up, so a connection
/// lost half way (sleep, Wi-Fi change) fails instead of hanging the app or Cloud Drive.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    /// Without a byte of an answer; well above the event stream's 30 s keep-alive.
    pub read: Duration,
    /// Without the connection taking another piece of an upload.
    pub stall: Duration,
    /// For the answer once a whole upload is sent: a proxy may only then pass it on, and the
    /// bucket may take minutes to put a large file's parts together.
    pub answer: Duration,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Patience {
    fn default() -> Self {
        Self { read: Duration::from_secs(120), stall: Duration::from_secs(120), answer: Duration::from_secs(10 * 60) }
    }
}

static DEVICE: OnceLock<String> = OnceLock::new();

/// This desktop install's id, sent with every request from now on.
pub fn set_device_id(id: &str) {
    let _ = DEVICE.set(id.to_string());
}

/// This install's id, if it has one (the web app has none).
pub fn device_id() -> Option<&'static str> {
    DEVICE.get().map(String::as_str)
}

/// A handle to one server; cheap to clone.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    /// A client for `base_url` with its own cookie jar, identifying as the desktop app.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new(base_url: &str) -> ApiResult<Self> {
        Self::with_patience(base_url, Patience::default())
    }

    /// `new` with other waiting times.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_patience(base_url: &str, patience: Patience) -> ApiResult<Self> {
        use reqwest::header::{HeaderMap, HeaderValue};
        let base = normalize_base(base_url)?;
        let jar = Arc::new(reqwest::cookie::Jar::default());
        let mut headers = HeaderMap::new();
        headers.insert("x-requested-with", HeaderValue::from_static("XMLHttpRequest"));
        headers.insert(tma_core::DESKTOP_HEADER_NAME, HeaderValue::from_static(tma_core::DESKTOP_HEADER_VALUE));
        let transport = || {
            reqwest::Client::builder()
                .cookie_provider(jar.clone())
                .default_headers(headers.clone())
                .user_agent(concat!("TMA-Cloud-Desktop/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(15))
        };
        let http = transport().read_timeout(patience.read).build().map_err(ApiError::network)?;
        let uploads = transport().build().map_err(ApiError::network)?;
        Ok(Self { inner: Arc::new(Inner { base, http, uploads, patience, jar }) })
    }

    /// A client for the page's own origin, sending the page's cookies.
    #[cfg(target_arch = "wasm32")]
    pub fn same_origin() -> ApiResult<Self> {
        let origin = web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .ok_or_else(|| ApiError::local("No page origin"))?;
        let base = normalize_base(&origin)?;
        Ok(Self { inner: Arc::new(Inner { base, http: reqwest::Client::new() }) })
    }

    /// A client for `base_url`; the browser sends that origin's cookies.
    #[cfg(target_arch = "wasm32")]
    pub fn new(base_url: &str) -> ApiResult<Self> {
        let base = normalize_base(base_url)?;
        Ok(Self { inner: Arc::new(Inner { base, http: reqwest::Client::new() }) })
    }

    /// The browser keeps the session cookie itself.
    #[cfg(target_arch = "wasm32")]
    pub fn session_token(&self) -> Option<String> {
        None
    }

    #[cfg(target_arch = "wasm32")]
    pub fn restore_session(&self, _token: &str) {}

    /// The same server and sign-in on fresh connections, as after restarting the app.
    pub fn reconnected(&self) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(fresh) = Self::with_patience(&self.inner.base, self.inner.patience) {
            if let Some(token) = self.session_token() {
                fresh.restore_session(&token);
            }
            return fresh;
        }
        self.clone()
    }

    pub fn base_url(&self) -> &str {
        &self.inner.base
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.inner.base)
    }

    /// The session cookie, for keeping a desktop sign-in across restarts.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn session_token(&self) -> Option<String> {
        use reqwest::cookie::CookieStore;
        let url = url::Url::parse(&self.inner.base).ok()?;
        let header = self.inner.jar.cookies(&url)?;
        let text = header.to_str().ok()?;
        text.split(';')
            .map(str::trim)
            .find_map(|c| c.strip_prefix("token="))
            .filter(|t| !t.is_empty())
            .map(String::from)
    }

    /// Whose session it is, which the token says itself: known without asking the server.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn session_user(&self) -> Option<String> {
        use base64::Engine;
        let token = self.session_token()?;
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
        serde_json::from_slice::<serde_json::Value>(&claims).ok()?["id"].as_str().map(String::from)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn restore_session(&self, token: &str) {
        if let Ok(url) = url::Url::parse(&self.inner.base) {
            self.inner.jar.add_cookie_str(&format!("token={token}; Path=/; HttpOnly"), &url);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn patience(&self) -> Patience {
        self.inner.patience
    }

    /// A POST with a body that may take long to send; the caller bounds it by `patience`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn upload_request(&self, path: &str) -> RequestBuilder {
        self.identified(self.inner.uploads.post(self.url(path)))
    }

    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.identified(self.inner.http.request(method, self.url(path)))
    }

    fn identified(&self, mut builder: RequestBuilder) -> RequestBuilder {
        if let Some(id) = device_id() {
            builder = builder.header(tma_core::DEVICE_HEADER_NAME, id);
        }
        #[cfg(target_arch = "wasm32")]
        let builder = builder.header("x-requested-with", "XMLHttpRequest").fetch_credentials_include();
        builder
    }

    /// Send and turn non-2xx answers into the server's error message.
    pub(crate) async fn send(&self, builder: RequestBuilder) -> ApiResult<Response> {
        let response = builder.send().await.map_err(ApiError::network)?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        Err(refusal(status, response.json().await.unwrap_or(Value::Null)))
    }

    pub(crate) async fn json<T: DeserializeOwned>(&self, builder: RequestBuilder) -> ApiResult<T> {
        let response = self.send(builder).await?;
        parsed(&response.text().await.map_err(ApiError::network)?)
    }

    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
        self.json(self.request(Method::GET, path)).await
    }

    pub(crate) async fn post<B: Serialize + ?Sized, T: DeserializeOwned>(&self, path: &str, body: &B) -> ApiResult<T> {
        self.json(self.request(Method::POST, path).json(body)).await
    }

    pub(crate) async fn put<B: Serialize + ?Sized, T: DeserializeOwned>(&self, path: &str, body: &B) -> ApiResult<T> {
        self.json(self.request(Method::PUT, path).json(body)).await
    }

    pub(crate) async fn delete<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
        self.json(self.request(Method::DELETE, path)).await
    }
}

fn refusal(status: StatusCode, body: Value) -> ApiError {
    ApiError::from_body(status.as_u16(), body, status.canonical_reason().unwrap_or("Request failed"))
}

fn parsed<T: DeserializeOwned>(text: &str) -> ApiResult<T> {
    let text = if text.trim().is_empty() { "null" } else { text };
    serde_json::from_str(text).map_err(|e| ApiError::local(format!("Unexpected server response: {e}")))
}

/// A whole answer read as `T`, or as the server's refusal.
pub(crate) fn answered<T: DeserializeOwned>(status: StatusCode, text: &str) -> ApiResult<T> {
    if status.is_success() {
        parsed(text)
    } else {
        Err(refusal(status, serde_json::from_str(text).unwrap_or_default()))
    }
}

/// `https://host[:port][/prefix]` without a trailing slash.
fn normalize_base(raw: &str) -> ApiResult<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let with_scheme = if trimmed.contains("://") { trimmed.to_string() } else { format!("https://{trimmed}") };
    let url = url::Url::parse(&with_scheme)
        .map_err(|_| ApiError::local("Enter a valid server address, like https://cloud.example.com"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ApiError::local("The server address must start with http:// or https://"));
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// Percent-encode one path segment or query value.
pub(crate) fn enc(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls() {
        assert_eq!(normalize_base("cloud.example.com/").ok().as_deref(), Some("https://cloud.example.com"));
        assert_eq!(normalize_base("http://10.0.0.2:3000").ok().as_deref(), Some("http://10.0.0.2:3000"));
        assert!(normalize_base("ftp://x").is_err());
    }
}
