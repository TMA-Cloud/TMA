//! The first user's settings: what each accepts, and what it then changes.

use reqwest::Method;
use serde_json::{Value, json};
use sqlx::Row;
use tma_core::api::ActivitySettings;

use crate::harness::{ADMIN, PASSWORD, Server, eventually, plain_http, put, read};

/// Going back to 4.0.7 without restoring the database: a settings query that fails there leaves
/// sign-ups open and the share-only domain unguarded.
#[tokio::test(flavor = "multi_thread")]
async fn the_version_before_can_still_read_the_settings() {
    let Some(server) = Server::start("settings_before").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    admin.set_desktop_only(true).await.unwrap();
    let read_by_4_0_7 = "SELECT signup_enabled, first_user_id, onlyoffice_jwt_secret, onlyoffice_url, share_base_url,
        max_upload_size_bytes, hide_file_extensions, desktop_only, allow_password_change,
        COALESCE(known_proxies, ARRAY[]::text[]) AS known_proxies, session_idle_days, access_time_tracking,
        access_time_window_minutes, access_time_flush_seconds, cloud_drive_save_only, storage_config_version
        FROM app_settings WHERE id = 'app_settings'";
    let row = sqlx::query(read_by_4_0_7).fetch_one(&server.state.pool).await.unwrap();
    assert!(row.get::<Option<bool>, _>("desktop_only").unwrap(), "what the first user chose");
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_refuse_nonsense_and_survive_a_restart() {
    let Some(server) = Server::start("settings").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let bad = [
        ("POST", "signup-toggle", json!({ "enabled": "yes" })),
        ("PUT", "hide-file-extensions-config", json!({})),
        ("PUT", "desktop-only-config", json!({ "enabled": 1 })),
        ("PUT", "password-change-config", Value::Null),
        ("PUT", "cloud-drive-config", json!({ "saveOnly": "true" })),
        ("PUT", "share-base-url-config", json!({ "url": "not a url" })),
        ("PUT", "known-proxies-config", json!({ "knownProxies": ["999.1.1.1"] })),
        ("PUT", "known-proxies-config", json!({ "knownProxies": "10.0.0.1" })),
        ("PUT", "session-timeout-config", json!({ "idleDays": 0 })),
        ("PUT", "session-timeout-config", json!({ "idleDays": 366 })),
        ("PUT", "access-time-config", json!({ "enabled": true, "windowMinutes": 1441, "flushSeconds": 1 })),
        ("PUT", "access-time-config", json!({ "enabled": true, "windowMinutes": 0, "flushSeconds": 0 })),
    ];
    for (method, path, body) in bad {
        let (status, answer) = server.call(Some(&admin), method, &format!("/api/user/{path}"), body.clone()).await;
        assert!(status == 400 || status == 422, "{path} {body}: {status} {answer}");
    }
    let fresh = admin.activity_settings().await.unwrap();
    assert_eq!(fresh, ActivitySettings::DEFAULT, "nothing refused was kept");
    assert!(admin.cloud_drive_config().await.unwrap().save_only, "how a new server starts");

    admin.set_hide_extensions(true).await.unwrap();
    admin.set_cloud_drive_save_only(false).await.unwrap();
    admin.set_password_change(true).await.unwrap();
    admin.save_session_timeout(7).await.unwrap();
    admin.save_access_time(false, 5, 20).await.unwrap();
    let proxies = ["10.0.0.1".to_string(), " 10.0.0.1 ".into(), "192.168.0.0/16".into()];
    let saved = admin.save_known_proxies(&proxies).await.unwrap();
    assert_eq!(saved.known_proxies, ["10.0.0.1", "192.168.0.0/16"]);
    assert_eq!(saved.restart_required, Some(true));
    assert_eq!(admin.known_proxies().await.unwrap().known_proxies, saved.known_proxies);

    let again = server.restarted().await;
    let admin = again.sign_in(ADMIN).await;
    assert!(admin.hide_extensions().await.unwrap());
    assert!(!admin.cloud_drive_config().await.unwrap().save_only);
    assert!(admin.signup_status().await.unwrap().allow_password_change);
    let expected = ActivitySettings {
        session_idle_days: 7,
        access_time_tracking: false,
        access_time_window_minutes: 5,
        access_time_flush_seconds: 20,
    };
    assert_eq!(admin.activity_settings().await.unwrap(), expected);
    for path in ["desktop-only-config", "password-change-config", "hide-file-extensions-config"] {
        assert_eq!(again.call(Some(&admin), "GET", &format!("/api/user/{path}"), Value::Null).await.0, 200, "{path}");
    }
}

/// Desktop-only access turns the web app away, and leaves everyone else's links working.
#[tokio::test(flavor = "multi_thread")]
async fn desktop_only_shuts_the_web_app_out() {
    let Some((server, admin)) = Server::with_storage("desktop_only").await else { return };
    let file = put(&admin, "shared.txt", "shared", None).await.id;
    let link = admin.share(std::slice::from_ref(&file), true, None).await.unwrap().links[&file].clone();
    assert_eq!(server.call(Some(&admin), "GET", "/api/profile", Value::Null).await.0, 200);
    admin.set_desktop_only(true).await.unwrap();

    let (status, answer) = server.call(Some(&admin), "GET", "/api/profile", Value::Null).await;
    assert_eq!((status, answer["error"].as_str()), (403, Some("DESKTOP_ONLY_ACCESS")), "though signed in");
    let login = json!({ "email": ADMIN, "password": PASSWORD });
    assert_eq!(server.call(None, "POST", "/api/login", login).await.0, 403);
    let page = plain_http().get(&server.base).header("accept", "text/html").send().await.unwrap();
    assert_eq!(page.status().as_u16(), 403);
    assert!(page.text().await.unwrap().contains("desktop app"), "a browser is told why");

    assert_eq!(reqwest::get(&link).await.unwrap().status().as_u16(), 200);
    assert_eq!(reqwest::get(format!("{}/health", server.base)).await.unwrap().status().as_u16(), 200);
    admin.set_desktop_only(false).await.unwrap();
    assert_eq!(server.call(Some(&admin), "GET", "/api/profile", Value::Null).await.0, 200);
}

/// With a share domain, links use it and nothing else of the server answers there.
#[tokio::test(flavor = "multi_thread")]
async fn a_share_domain_serves_only_links() {
    let Some((server, admin)) = Server::with_storage("share_domain").await else { return };
    let file = put(&admin, "shared.txt", "shared", None).await.id;
    admin.save_share_base_url("https://share.test").await.unwrap();
    assert_eq!(admin.share_base_url().await.unwrap().url.as_deref(), Some("https://share.test"));
    let link = admin.share(std::slice::from_ref(&file), true, None).await.unwrap().links[&file].clone();
    let path = link.strip_prefix("https://share.test").expect("a link on the share domain").to_string();

    let ask = |host: &'static str, path: String| {
        let request = server.web(Some(&admin), Method::GET, &path).header("host", host);
        async move { request.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(ask("share.test", path.clone()).await, 200);
    assert_eq!(ask("SHARE.test", path.clone()).await, 200);
    for blocked in ["/", "/api/profile", "/api/signup-status"] {
        assert_eq!(ask("share.test", blocked.into()).await, 404, "{blocked}");
    }
    assert_eq!(ask("cloud.test", "/api/profile".into()).await, 200, "the main address is unchanged");
    let pretending = server.web(Some(&admin), Method::GET, "/api/profile").header("host", "share.test");
    let pretending = pretending.header("x-forwarded-host", "cloud.test").send().await.unwrap();
    assert_eq!(pretending.status().as_u16(), 404, "only a known proxy may name another host");

    // Behind a proxy that passes the visitor's own X-Forwarded-Host on, that header opens nothing either.
    admin.save_known_proxies(&["127.0.0.1".into()]).await.unwrap();
    let behind = server.restarted().await;
    let through = |host: &'static str, forwarded: &'static str| {
        let request = behind.web(Some(&admin), Method::GET, "/api/profile").header("host", host);
        async move { request.header("x-forwarded-host", forwarded).send().await.unwrap().status().as_u16() }
    };
    assert_eq!(through("cloud.test", "cloud.test").await, 200);
    for (host, forwarded) in [
        ("share.test", "cloud.test"),
        ("app:3000", "share.test"),
        ("app:3000", "share.test:443"),
        ("share.test.", "cloud.test"),
        // Apache adds the name it was asked for to what the visitor sent.
        ("app:3000", "cloud.test, share.test"),
    ] {
        assert_eq!(through(host, forwarded).await, 404, "{host} {forwarded}");
    }
}

/// A forwarded address counts only when it comes from a proxy the first user named.
#[tokio::test(flavor = "multi_thread")]
async fn forwarded_addresses_need_a_known_proxy() {
    let Some(server) = Server::start("proxies").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let address = |server: &Server| {
        let request = server
            .web(Some(&admin), Method::GET, "/api/sessions?refreshIp=true")
            .header("x-forwarded-for", "203.0.113.9");
        async move {
            let list: Value = request.send().await.unwrap().json().await.unwrap();
            list["sessions"][0]["ip_address"].as_str().unwrap().to_string()
        }
    };
    assert_eq!(address(&server).await, "127.0.0.1", "anyone can send the header");
    admin.save_known_proxies(&["127.0.0.1".into()]).await.unwrap();
    let again = server.restarted().await;
    // The write of the new address may land just after the first answer.
    eventually("the visitor's own address", || async { address(&again).await == "203.0.113.9" }).await;
    let metrics = plain_http().get(format!("{}/metrics", again.base)).header("x-forwarded-for", "203.0.113.9");
    assert_eq!(metrics.send().await.unwrap().status().as_u16(), 403, "metrics stay on this machine");
}

#[tokio::test(flavor = "multi_thread")]
async fn versions_clients_and_metrics() {
    let Some((server, admin)) = Server::with_storage("versions").await else { return };
    let current = admin.versions().await.unwrap();
    assert_eq!(current.server.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!((&current.web, &current.desktop), (&current.server, &current.server));
    let latest = admin.latest_versions().await.unwrap();
    assert_eq!(latest.server.as_deref(), Some("9.9.9"));
    assert_eq!(latest.desktop.as_deref(), Some("unknown"), "a component the feed leaves out");

    let bob = server.another_owner(&admin).await;
    bob.client_heartbeat("4.0.0", "windows", "install-1").await.unwrap();
    bob.client_heartbeat("4.0.1", "windows", "install-1").await.unwrap();
    let blank = json!({ "appVersion": " " });
    assert_eq!(server.call(Some(&bob), "POST", "/api/user/client-heartbeat", blank).await.0, 400);
    let clients = admin.active_clients().await.unwrap().clients;
    assert_eq!(clients.len(), 1, "one install is one line, however often it reports");
    assert_eq!(
        (clients[0].app_version.as_str(), clients[0].user_email.as_deref()),
        ("4.0.1", Some("bob@example.test"))
    );

    let id = put(&admin, "a.txt", "a", None).await.id;
    read(&admin, &id).await;
    let metrics = reqwest::get(format!("{}/metrics", server.base)).await.unwrap();
    assert_eq!(metrics.status().as_u16(), 200);
    assert!(metrics.text().await.unwrap().contains("# TYPE"));
}
