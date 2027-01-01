//! The first user's settings: what each accepts, and what it then changes.

use reqwest::Method;
use serde_json::{Value, json};
use tma_core::api::ActivitySettings;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::harness::{ADMIN, PASSWORD, Server, eventually, plain_http, put, read};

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
    assert_eq!(server.call(Some(&admin), "GET", "/office/word/edit/", Value::Null).await.0, 403, "documents too");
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
    for blocked in ["/", "/api/profile", "/api/signup-status", "/office/word/edit/"] {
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

/// The status of a GET sent as cleartext HTTP/2, which carries the host as `:authority` alone.
async fn over_http2(server: &Server, host: &str, path: &str) -> u16 {
    let mut socket = tokio::net::TcpStream::connect(server.base.trim_start_matches("http://")).await.unwrap();
    // Indexed `:method: GET` and `:scheme: http`, then `:path` and `:authority` as plain text.
    let mut block = vec![0x82, 0x86, 0x04, path.len() as u8];
    block.extend(path.bytes());
    block.extend([0x01, host.len() as u8]);
    block.extend(host.bytes());
    let mut sent = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    sent.extend([0, 0, 0, 4, 0, 0, 0, 0, 0]);
    sent.extend([0, 0, block.len() as u8, 1, 0x5, 0, 0, 0, 1]);
    sent.extend(block);
    socket.write_all(&sent).await.unwrap();
    loop {
        let mut head = [0; 9];
        socket.read_exact(&mut head).await.unwrap();
        let mut frame = vec![0; u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize];
        socket.read_exact(&mut frame).await.unwrap();
        if head[3] == 1 {
            return match frame[0] {
                0x88 => 200,
                0x8d => 404,
                other => panic!("a status the test does not know: {other:#x}"),
            };
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_share_domain_holds_over_http2() {
    let Some(server) = Server::start("share_http2").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    admin.save_share_base_url("https://share.test").await.unwrap();
    assert_eq!(over_http2(&server, "cloud.test", "/api/signup-status").await, 200);
    assert_eq!(over_http2(&server, "share.test", "/api/signup-status").await, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_share_address_that_cannot_work_is_refused() {
    let Some(server) = Server::start("share_address").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let own = server.base.clone();
    for bad in ["share.example.com:8443", "ftp://share.test", "nonsense", &own, &format!("{own}/s/")] {
        assert_eq!(admin.save_share_base_url(bad).await.unwrap_err().status, 400, "{bad}");
    }
    let unfinished = admin.save_share_base_url("share.example.com").await.unwrap_err();
    assert_eq!((unfinished.status, unfinished.message.contains("https://")), (400, true), "{unfinished:?}");
    assert_eq!(admin.share_base_url().await.unwrap().url, None);
    admin.save_share_base_url("https://share.test:8443").await.unwrap();
    admin.profile().await.unwrap();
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
