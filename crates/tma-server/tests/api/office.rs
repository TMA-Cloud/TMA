//! `/office/`: the document pages are tma-office's own, passed on by the server.

use reqwest::Method;
use serde_json::Value;

use crate::harness::Server;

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
    assert!(ours.contains("frame-src blob:"), "a page prints from a frame");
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
async fn a_missing_document_editor_is_explained() {
    let Some((server, admin)) = Server::with_storage("office_away").await else { return };
    server.stop_office().await;
    let page = server.web(Some(&admin), Method::GET, PAGE).header("accept", "text/html,*/*").send().await.unwrap();
    assert_eq!(page.status().as_u16(), 503);
    assert!(page.text().await.unwrap().contains("docker compose up -d"));
    let (status, answer) = server.call(Some(&admin), "GET", "/office/fonts/Arimo.ttf", Value::Null).await;
    assert_eq!((status, answer["message"].as_str().unwrap()), (503, "tma-office is not running"));
}
