//! `/office/`: the document pages are tma-office's own, passed on by the server.

use reqwest::Method;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};

use crate::harness::{Server, put};

const PAGE: &str = "/office/word/edit/?file=a%20b";

#[tokio::test(flavor = "multi_thread")]
async fn the_document_pages_are_passed_on() {
    let Some((server, admin)) = Server::with_storage("office").await else { return };
    let page = server.web(Some(&admin), Method::GET, PAGE).header("accept-encoding", "br").header("range", "bytes=0-9");
    let page = page.send().await.unwrap();
    assert_eq!(page.status().as_u16(), 206);
    let policies: Vec<_> = page.headers().get_all("content-security-policy").iter().collect();
    assert_eq!(policies[0], "script-src 'office'", "it knows its own scripts");
    let ours = policies[1].to_str().unwrap();
    assert!(ours.contains("connect-src 'self'"), "and can't allow more than this site does");
    assert!(ours.contains("frame-src blob:") && ours.contains("frame-ancestors 'self'"), "a page prints from a frame");
    assert_eq!(page.headers()["x-frame-options"], "DENY");
    assert!(!page.headers().contains_key("set-cookie"));
    let heard: Value = page.json().await.unwrap();
    assert_eq!(heard["asked"], PAGE);
    assert_eq!((&heard["accept-encoding"], &heard["range"]), (&"br".into(), &"bytes=0-9".into()));
    // It would answer with a part of a file that has changed since the first part.
    let resumed = server.web(Some(&admin), Method::GET, PAGE).header("range", "bytes=9-").header("if-range", "\"old\"");
    assert_eq!(resumed.send().await.unwrap().json::<Value>().await.unwrap()["range"], Value::Null);
    assert_eq!((&heard["cookie"], &heard["authorization"]), (&Value::Null, &Value::Null), "a session stays here");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_the_browser_still_has_keeps_its_policy() {
    let Some((server, admin)) = Server::with_storage("office_again").await else { return };
    let page = server.web(Some(&admin), Method::GET, PAGE).header("if-none-match", "\"1\"").send().await.unwrap();
    assert_eq!(page.status().as_u16(), 304);
    assert!(!page.headers().contains_key("content-security-policy"), "it would block the page's own scripts");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_is_the_browsers_to_follow() {
    let Some((server, _)) = Server::with_storage("office_moved").await else { return };
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let moved = http.get(format!("{}/office/word/view?file=1", server.base)).send().await.unwrap();
    assert_eq!(moved.status().as_u16(), 307, "the server must not fetch what an answer names");
    assert_eq!(moved.headers()["location"], "/office/word/view/?file=1");
}

/// Taken as "no version", it would replace what someone else saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_with_an_unreadable_version_changes_nothing() {
    let Some((server, admin)) = Server::with_storage("office_version").await else { return };
    let id = put(&admin, "Letter.docx", "one", None).await.id;
    for version in ["", "undefined", "1.0"] {
        let file = Part::bytes(b"two".to_vec()).file_name("Letter.docx");
        let form = Form::new().text("baseVersion", version).part("file", file);
        let answer = server.web(Some(&admin), Method::POST, &format!("/api/files/{id}/replace")).multipart(form);
        assert_eq!(answer.send().await.unwrap().status().as_u16(), 400, "{version:?}");
    }
    let stored = server.web(Some(&admin), Method::GET, &format!("/api/files/{id}/download")).send().await.unwrap();
    assert_eq!(stored.text().await.unwrap(), "one");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_document_editor_is_explained() {
    let Some((server, admin)) = Server::with_storage("office_away").await else { return };
    server.stop_office().await;
    let page = server.web(Some(&admin), Method::GET, PAGE).header("accept", "text/html,*/*").send().await.unwrap();
    assert_eq!(page.status().as_u16(), 503);
    assert!(page.text().await.unwrap().contains("docker compose up -d"));
    let (status, answer) = server.call(Some(&admin), "GET", "/office/fonts/Arimo.ttf", Value::Null).await;
    assert_eq!((status, answer["message"].as_str().unwrap()), (503, "tma-office is not running"));
}

/// What the document pages rely on. tma-office's own tests run against a stand-in for this server
/// (`tests/browser/cloud.mjs` there), so a change here has to be made there too.
#[tokio::test(flavor = "multi_thread")]
async fn the_document_pages_find_the_answers_they_expect() {
    let Some((server, admin)) = Server::with_storage("office_calls").await else { return };
    let id = put(&admin, "Letter.docx", "one", None).await.id;
    let path = |what: &str| format!("/api/files/{id}/{what}");
    let ask = |method: Method, what: &str, tab: &str| {
        server.web(Some(&admin), method, &path(what)).header(tma_core::DEVICE_HEADER_NAME, format!("browser-{tab}"))
    };
    let save = async |tab: &str, base: i64| {
        let file = Part::bytes(format!("from {tab}").into_bytes()).file_name("Letter.docx");
        let form = Form::new().text("baseVersion", base.to_string()).part("file", file);
        let answer = ask(Method::POST, "replace", tab).multipart(form).send().await.unwrap();
        (answer.status().as_u16(), answer.json::<Value>().await.unwrap())
    };
    let lock = async |tab: &str| {
        let answer = ask(Method::POST, "lock", tab).json(&json!({})).send().await.unwrap();
        answer.json::<Value>().await.unwrap()
    };

    let (_, profile) = server.call(Some(&admin), "GET", "/api/profile", Value::Null).await;
    assert!(profile["id"].is_string() && profile["email"].is_string(), "{profile}");
    let (_, info) = server.call(Some(&admin), "GET", &path("info"), Value::Null).await;
    assert_eq!((&info["name"], &info["parentId"]), (&json!("Letter.docx"), &Value::Null));
    let opened = info["contentVersion"].as_i64().unwrap();

    let held = lock("a").await;
    assert_eq!((&held["acquired"], &held["lock"]["userId"]), (&json!(true), &profile["id"]));
    let busy = lock("b").await;
    assert_eq!((&busy["acquired"], &busy["lock"]["name"]), (&json!(false), &json!("Ada Admin")));

    let (status, saved) = save("a", opened).await;
    assert_eq!((status, &saved["contentVersion"]), (200, &json!(opened + 1)), "a save makes the next version");
    let (status, repeated) = save("a", opened).await;
    assert_eq!(status, 409, "the same save again is refused, though it is the page's own");
    let (status, other) = save("b", opened).await;
    assert_eq!((status, &other["message"]), (409, &repeated["message"]), "the version is looked at before the lock");
    let (status, locked) = save("b", opened + 1).await;
    assert_eq!(status, 409);
    assert_ne!(locked["message"], repeated["message"], "and the lock after it");

    // Leaving gives up only the page's own lock, and is never an error.
    assert_eq!(ask(Method::DELETE, "lock", "b").send().await.unwrap().status().as_u16(), 200);
    assert_eq!(lock("b").await["acquired"], json!(false));
    assert_eq!(ask(Method::DELETE, "lock", "a").send().await.unwrap().status().as_u16(), 200);
    assert_eq!(lock("b").await["acquired"], json!(true));

    let bare = reqwest::Client::new().post(admin.url(&path("lock")));
    let bare = bare.header("cookie", format!("token={}", admin.session_token().unwrap())).json(&json!({}));
    assert_eq!(bare.send().await.unwrap().status().as_u16(), 403, "a change has to say it comes from a page of ours");
    assert_eq!(server.call(None, "GET", "/api/profile", Value::Null).await.0, 401, "signed out");

    let (viewer, _) = server.sub_user(&admin, "viewer@example.test", &["files.download"]).await;
    let (_, profile) = server.call(Some(&viewer), "GET", "/api/profile", Value::Null).await;
    assert_eq!((&profile["isSubUser"], &profile["permissions"]), (&json!(true), &json!(["files.download"])));
    assert_eq!(server.call(Some(&viewer), "POST", &path("lock"), json!({})).await.0, 403);
}
