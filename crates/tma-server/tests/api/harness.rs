//! One throwaway server per test, and the helpers the tests share.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{MatchedPath, Request};
use axum::middleware::{Next, from_fn};
use axum::response::Response;
use reqwest::{Method, RequestBuilder};
use serde_json::Value;
use tma_client::{Client, ListQuery, Progress, Source, UploadFile, UploadOptions, View};
use tma_core::api::{CreateSubUserRequest, FileItem, StorageSettingsInput, SubUser};
use tma_server::config::Config;
use tma_server::crypto::{Keyring, generate_key};
use tma_server::server::{Role, build_state_with_keyring};
use tma_server::state::AppState;

pub const PASSWORD: &str = "correct-horse-battery";
pub const ADMIN: &str = "ada@example.test";
pub const BOB: &str = "bob@example.test";

/// Every route a test got a good answer from, as "GET /api/files".
static ANSWERED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Each server keeps a pool of database connections; more at once would use up PostgreSQL's.
static ROOM: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
/// Servers in use, so the route check can wait for the other tests.
static RUNNING: AtomicUsize = AtomicUsize::new(0);

pub fn answered_routes() -> BTreeSet<String> {
    ANSWERED.lock().unwrap().clone()
}

pub fn servers_running() -> usize {
    RUNNING.load(Ordering::SeqCst)
}

async fn record(request: Request, next: Next) -> Response {
    let path = request.extensions().get::<MatchedPath>().map(|p| p.as_str().trim_end_matches('/').to_string());
    let method = request.method().clone();
    let response = next.run(request).await;
    if let (Some(path), true) = (path, response.status().as_u16() < 400) {
        ANSWERED.lock().unwrap().insert(format!("{method} {path}"));
    }
    response
}

/// Whether a missing service is a failure rather than a skip.
pub fn required() -> bool {
    std::env::var("TMA_TEST_REQUIRED").is_ok_and(|v| !v.is_empty())
}

#[derive(Clone)]
pub struct Services {
    pub database: String,
    pub redis: String,
    pub endpoint: String,
    pub access_key: String,
    pub secret_key: String,
    pub bucket: String,
}

impl Services {
    fn from_env() -> Option<Self> {
        let var = |name: &str| {
            let value = std::env::var(name).ok().filter(|v| !v.is_empty());
            assert!(value.is_some() || !required(), "TMA_TEST_REQUIRED is set but {name} is not");
            value
        };
        Some(Self {
            database: var("TMA_TEST_DATABASE_URL")?,
            redis: var("TMA_TEST_REDIS_URL")?,
            endpoint: var("TMA_TEST_S3_ENDPOINT")?,
            access_key: var("TMA_TEST_S3_ACCESS_KEY")?,
            secret_key: var("TMA_TEST_S3_SECRET_KEY")?,
            bucket: var("TMA_TEST_S3_BUCKET")?,
        })
    }
}

/// Counts a server as running until its test ends, passed or failed.
struct Running {
    _room: Option<tokio::sync::SemaphorePermit<'static>>,
}

impl Running {
    fn new() -> Self {
        RUNNING.fetch_add(1, Ordering::SeqCst);
        Self { _room: None }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct Server {
    pub base: String,
    pub services: Services,
    pub state: AppState,
    pub keys: String,
    _worker: tokio::sync::watch::Sender<bool>,
    office: tokio::task::JoinHandle<()>,
    _running: Running,
}

/// An empty database of its own for `name`, next to the configured test one.
async fn fresh_database(url: &str, name: &str) -> String {
    let mut own = url::Url::parse(url).unwrap();
    let configured = own.path().trim_start_matches('/').to_string();
    assert!(configured.contains("test"), "refusing to create databases beside one whose name lacks \"test\"");
    let database = format!("{configured}_{name}");
    let pool = sqlx::PgPool::connect(url).await.unwrap();
    for sql in
        [format!("DROP DATABASE IF EXISTS \"{database}\" WITH (FORCE)"), format!("CREATE DATABASE \"{database}\"")]
    {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&pool).await.unwrap();
    }
    pool.close().await;
    own.set_path(&database);
    own.to_string()
}

/// Serve `services` on a free port, with the worker in the same process.
async fn serve(services: Services, keys: String, running: Running, reject_unauthorized: bool) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let office = office_stub().await;
    let config = Config {
        production: false,
        port: addr.port(),
        listen_address: None,
        backend_url: Some(format!("http://{addr}")),
        database_url: services.database.clone(),
        redis_url: services.redis.clone(),
        jwt_secret: "integration-test-secret".into(),
        force_insecure_cookies: true,
        metrics_allowed_ips: vec!["127.0.0.1".into()],
        versions_url: stub(vec![("/versions.json", r#"{"server":"9.9.9","web":"9.9.9"}"#.into())]).await
            + "/versions.json",
        worker_concurrency: 4,
        web_dist_dir: None,
        office_url: office.0,
        onlyoffice_reject_unauthorized: reject_unauthorized,
    };
    let state = build_state_with_keyring(config, Keyring::from_text(&keys, true).unwrap(), Role::Both).await.unwrap();
    // As `serve` does: opens are written behind by this flusher, and events arrive through Redis.
    state.access.spawn_flusher();
    state.events.spawn_listener(|_| {});
    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(tma_server::jobs::worker::run(state.clone(), stopped));
    let app = tma_server::routes::router(state.clone()).layer(from_fn(record));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    Server { base: format!("http://{addr}"), services, state, keys, _worker: stop, office: office.1, _running: running }
}

impl Server {
    /// A server on an empty database; `None` when the test services are not configured.
    pub async fn start(name: &str) -> Option<Self> {
        let Some(mut services) = Services::from_env() else {
            eprintln!("skipped: the TMA_TEST_* services are not configured");
            return None;
        };
        // Counted from here on: preparing the database takes a moment too.
        let mut running = Running::new();
        running._room = ROOM.acquire().await.ok();
        services.database = fresh_database(&services.database, name).await;
        services.bucket = format!("{}-{}", services.bucket, name.replace('_', "-"));
        Some(serve(services, format!("1:{}", generate_key()), running, true).await)
    }

    /// As `start`, with the first user signed up and an empty bucket connected.
    pub async fn with_storage(name: &str) -> Option<(Self, Client)> {
        let server = Self::start(name).await?;
        let admin = server.sign_up("Ada Admin", ADMIN).await;
        server.connect_bucket(&admin).await;
        Some((server, admin))
    }

    /// Another process on the same data, as after a restart.
    pub async fn restarted(&self) -> Self {
        serve(self.services.clone(), self.keys.clone(), Running::new(), true).await
    }

    /// As `restarted`, with `ONLYOFFICE_REJECT_UNAUTHORIZED=false`.
    pub async fn accepting_self_signed(&self) -> Self {
        serve(self.services.clone(), self.keys.clone(), Running::new(), false).await
    }

    pub fn client(&self) -> Client {
        Client::new(&self.base).unwrap()
    }

    pub async fn sign_up(&self, name: &str, email: &str) -> Client {
        let client = self.client();
        client.signup(Some(name), email, PASSWORD).await.unwrap();
        client
    }

    /// A second account; sign-up closes after the first user, so `admin` opens it.
    pub async fn another_owner(&self, admin: &Client) -> Client {
        admin.set_signup(true).await.unwrap();
        self.sign_up("Bob", BOB).await
    }

    pub async fn sign_in(&self, email: &str) -> Client {
        let client = self.client();
        client.login(email, PASSWORD, None).await.unwrap();
        client
    }

    /// A sub-user of `owner` holding exactly `permissions`, signed in.
    pub async fn sub_user(&self, owner: &Client, email: &str, permissions: &[&str]) -> (Client, SubUser) {
        let request = CreateSubUserRequest {
            email: email.into(),
            password: PASSWORD.into(),
            name: email.split('@').next().unwrap().into(),
            permissions: permissions.iter().map(|p| p.to_string()).collect(),
        };
        let created = owner.create_sub_user(&request).await.unwrap().sub_user;
        (self.sign_in(email).await, created)
    }

    pub fn s3(&self) -> aws_sdk_s3::Client {
        let s = &self.services;
        aws_sdk_s3::Client::from_conf(
            aws_sdk_s3::Config::builder()
                .behavior_version_latest()
                .region(aws_sdk_s3::config::Region::new("us-east-1"))
                .endpoint_url(&s.endpoint)
                .credentials_provider(aws_credential_types::Credentials::new(
                    &s.access_key,
                    &s.secret_key,
                    None,
                    None,
                    "test",
                ))
                .force_path_style(true)
                .build(),
        )
    }

    pub fn storage_input(&self) -> StorageSettingsInput {
        StorageSettingsInput {
            provider: "s3".into(),
            endpoint: Some(self.services.endpoint.clone()),
            region: Some("us-east-1".into()),
            bucket: Some(self.services.bucket.clone()),
            force_path_style: Some(true),
            access_key_id: Some(self.services.access_key.clone()),
            secret_access_key: Some(self.services.secret_key.clone()),
            expected_version: None,
        }
    }

    /// The names of every stored object.
    pub async fn objects(&self) -> BTreeSet<String> {
        let page = self.s3().list_objects_v2().bucket(&self.services.bucket).send().await.unwrap();
        page.contents().iter().filter_map(|o| o.key().map(String::from)).collect()
    }

    pub async fn connect_bucket(&self, admin: &Client) {
        let (s3, bucket) = (self.s3(), &self.services.bucket);
        let _ = s3.create_bucket().bucket(bucket).send().await;
        // An earlier run may have left the bucket and its objects.
        for key in self.objects().await {
            s3.delete_object().bucket(bucket).key(key).send().await.unwrap();
        }
        assert!(admin.test_storage_config(&self.storage_input()).await.unwrap().ok);
        admin.save_storage_config(&self.storage_input()).await.unwrap();
    }

    pub async fn stop_office(&self) {
        self.office.abort();
        eventually("tma-office is gone", || async { self.office.is_finished() }).await;
    }

    /// A request as the web app sends it, without the desktop app's header.
    pub fn web(&self, client: Option<&Client>, method: Method, path: &str) -> RequestBuilder {
        let request =
            plain_http().request(method, format!("{}{path}", self.base)).header("x-requested-with", "XMLHttpRequest");
        match client.and_then(Client::session_token) {
            Some(token) => request.header("cookie", format!("token={token}")),
            None => request,
        }
    }

    /// `web` with an optional JSON body, read as its status and JSON answer.
    pub async fn call(&self, client: Option<&Client>, method: &str, path: &str, body: Value) -> (u16, Value) {
        let mut request = self.web(client, method.parse().unwrap(), path);
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    /// Wait until at least `n` statements of this server stand behind a lock someone holds.
    pub async fn blocked(&self, n: i64) {
        let waiting =
            "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'";
        eventually("the lock is waited for", || async { self.count(waiting).await >= n }).await;
    }

    pub async fn sql(&self, sql: &str) -> u64 {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string())).execute(&self.state.pool).await.unwrap().rows_affected()
    }

    pub async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string())).fetch_one(&self.state.pool).await.unwrap()
    }
}

/// Follows no redirects and keeps no cookies.
pub fn plain_http() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

/// A tiny web server answering fixed paths, standing in for an outside service.
pub async fn stub(pages: Vec<(&'static str, String)>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = fixed_pages(pages);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// Stands in for tma-office: answers with what it was asked, and a policy of its own.
async fn office_stub() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(async |request: Request| {
        let mut heard = serde_json::Map::from_iter([("asked".into(), request.uri().to_string().into())]);
        heard.extend(request.headers().iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap().into())));
        let headers = [("content-security-policy", "script-src 'office'"), ("set-cookie", "theirs=1")];
        (axum::http::StatusCode::PARTIAL_CONTENT, headers, axum::Json(heard))
    });
    let serving = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), serving)
}

struct Tls(tokio::net::TcpListener, tokio_rustls::TlsAcceptor);

impl axum::serve::Listener for Tls {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (tcp, addr) = self.0.accept().await.unwrap();
            // A client that refuses the certificate ends the handshake.
            if let Ok(tls) = self.1.accept(tcp).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// As `stub`, over HTTPS with a certificate nobody vouches for.
pub async fn self_signed_stub(pages: Vec<(&'static str, String)>) -> String {
    use tokio_rustls::rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivatePkcs8KeyDer};
    let made = rcgen::generate_simple_self_signed(["127.0.0.1".to_string()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(made.signing_key.serialize_der());
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key.into())
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = fixed_pages(pages);
    tokio::spawn(async move {
        let _ = axum::serve(Tls(listener, Arc::new(config).into()), app).await;
    });
    format!("https://{addr}")
}

fn fixed_pages(pages: Vec<(&'static str, String)>) -> axum::Router {
    let mut app = axum::Router::new();
    for (path, body) in pages {
        let body = Arc::new(body);
        app = app.route(path, axum::routing::any(move || async move { body.as_ref().clone() }));
    }
    app
}

pub fn text_file(name: &str, body: &str, dir: Option<&str>) -> UploadFile {
    UploadFile {
        name: name.into(),
        size: body.len() as u64,
        source: Source::Bytes(body.as_bytes().to_vec().into()),
        modified_ms: None,
        relative_dir: dir.map(String::from),
    }
}

/// Upload a text file into `parent`.
pub async fn put(client: &Client, name: &str, body: &str, parent: Option<&str>) -> FileItem {
    let options = UploadOptions { parent_id: parent.map(String::from) };
    client.upload(&text_file(name, body, None), &options, Progress::new(0)).await.unwrap()
}

pub async fn read(client: &Client, id: &str) -> String {
    String::from_utf8(client.file_bytes(id).await.unwrap().to_vec()).unwrap()
}

pub async fn names(client: &Client, view: View) -> Vec<String> {
    client.list(&view, &ListQuery::default()).await.unwrap().files.into_iter().map(|f| f.name).collect()
}

/// Poll `check` until it holds; work done behind a request takes a moment.
pub async fn eventually<F: Future<Output = bool>>(what: &str, check: impl Fn() -> F) {
    for _ in 0..100 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("never happened: {what}");
}
