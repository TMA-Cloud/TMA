//! Signing in and out, sessions, passwords, and requests that must be refused.

use reqwest::Method;
use serde_json::{Value, json};

use crate::harness::{ADMIN, BOB, PASSWORD, Server, eventually};

#[tokio::test(flavor = "multi_thread")]
async fn sign_up_checks_what_is_typed() {
    let Some(server) = Server::start("sign_up").await else { return };
    let post = |body: Value| async { server.call(None, "POST", "/api/signup", body).await.0 };
    assert_eq!(post(json!({ "email": "nonsense", "password": PASSWORD })).await, 422);
    assert_eq!(post(json!({ "email": ADMIN, "password": "short" })).await, 422);
    assert_eq!(post(json!({ "email": ADMIN, "password": PASSWORD, "name": "x".repeat(101) })).await, 422);
    let admin = server.sign_up("Ada", ADMIN).await;
    let bob = || json!({ "email": BOB, "password": PASSWORD });
    assert_eq!(post(bob()).await, 403, "sign-up closes behind the first user");
    admin.set_signup(true).await.unwrap();
    // The same address in another case is the same account.
    assert_eq!(post(json!({ "email": "ADA@example.test", "password": PASSWORD })).await, 409);
    server.client().login("ADA@Example.Test", PASSWORD, None).await.unwrap();

    admin.set_signup(false).await.unwrap();
    assert!(!server.client().public_signup_status().await.unwrap().signup_enabled);
    assert_eq!(post(bob()).await, 403);
    assert_eq!(server.count("SELECT COUNT(*) FROM users").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_can_be_seen_and_ended() {
    let Some(server) = Server::start("sessions").await else { return };
    let here = server.sign_up("Ada", ADMIN).await;
    let there = server.sign_in(ADMIN).await;
    let third = server.sign_in(ADMIN).await;
    let stranger = server.another_owner(&here).await;

    let list = here.sessions(true).await.unwrap().sessions;
    assert_eq!(list.len(), 3, "only this account's sessions");
    assert_eq!(list.iter().filter(|s| s.is_current).count(), 1);
    assert!(list.iter().all(|s| !s.is_online), "nobody has reported in yet");

    // A heartbeat shows a session online until its tab or app says it closed.
    let online = || async { here.sessions(false).await.unwrap().sessions.iter().filter(|s| s.is_online).count() };
    there.session_heartbeat().await.unwrap();
    assert_eq!(online().await, 1);
    there.session_offline().await.unwrap();
    assert_eq!(online().await, 0);

    let mine = there.sessions(false).await.unwrap().sessions.into_iter().find(|s| s.is_current).unwrap().id;
    assert_eq!(stranger.revoke_session(&mine).await.unwrap_err().status, 404, "not another account's to end");
    there.profile().await.unwrap();
    here.revoke_session(&mine).await.unwrap();
    assert!(there.profile().await.unwrap_err().is_unauthorized(), "a revoked session ends at once");
    assert!(there.session_heartbeat().await.unwrap_err().is_unauthorized());

    assert_eq!(here.revoke_other_sessions().await.unwrap().deleted_count, 1);
    assert!(third.profile().await.unwrap_err().is_unauthorized());
    here.profile().await.unwrap();

    // The token is dead after signing out, not merely forgotten by the app.
    let token = here.session_token().unwrap();
    here.logout().await.unwrap();
    let copy = server.client();
    copy.restore_session(&token);
    assert!(copy.profile().await.unwrap_err().is_unauthorized());
    stranger.profile().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_session_expires() {
    let Some(server) = Server::start("idle").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let idle = server.sign_in(ADMIN).await;
    let id = idle.sessions(false).await.unwrap().sessions.into_iter().find(|s| s.is_current).unwrap().id;
    assert_eq!(admin.save_session_timeout(2).await.unwrap().session_idle_days, 2);
    // A new sign-in never used since, so nothing about it is cached.
    let stale = server.sign_in(ADMIN).await;
    server.sql(&format!("UPDATE sessions SET last_activity = NOW() - INTERVAL '3 days' WHERE id <> '{id}'")).await;
    assert!(stale.profile().await.unwrap_err().is_unauthorized());
    idle.profile().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_the_password_signs_everyone_out() {
    let Some(server) = Server::start("password").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let other = server.sign_in(ADMIN).await;
    let new = "an-entirely-new-password";
    assert_eq!(admin.change_password(PASSWORD, new, None).await.unwrap_err().status, 403, "off until switched on");
    admin.set_password_change(true).await.unwrap();
    assert_eq!(admin.change_password("not-the-password", new, None).await.unwrap_err().status, 400);
    assert_eq!(admin.change_password(PASSWORD, "short", None).await.unwrap_err().status, 422);
    assert_eq!(admin.change_password(PASSWORD, PASSWORD, None).await.unwrap_err().status, 400);

    // A session signed in long ago has to sign in again first.
    server.sql("UPDATE sessions SET created_at = NOW() - INTERVAL '11 minutes'").await;
    assert_eq!(admin.change_password(PASSWORD, new, None).await.unwrap_err().status, 403);
    server.sql("UPDATE sessions SET created_at = NOW()").await;

    // Old tokens are dead by their version alone, even where a session row outlived the change.
    server.sql("CREATE TABLE kept_sessions AS SELECT * FROM sessions").await;
    admin.change_password(PASSWORD, new, None).await.unwrap();
    server.sql("INSERT INTO sessions SELECT * FROM kept_sessions").await;
    assert!(admin.profile().await.unwrap_err().is_unauthorized());
    assert!(other.profile().await.unwrap_err().is_unauthorized());
    assert!(server.client().login(ADMIN, PASSWORD, None).await.unwrap_err().is_unauthorized());
    server.client().login(ADMIN, new, None).await.unwrap();
    eventually("the change is audited", || async {
        server.count("SELECT COUNT(*) FROM audit_log WHERE action = 'auth.password_change'").await >= 2
    })
    .await;
}

/// What a page on another site, or nobody at all, could send.
#[tokio::test(flavor = "multi_thread")]
async fn forged_and_anonymous_requests_are_refused() {
    let Some(server) = Server::start("forged").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let cookie = format!("token={}", admin.session_token().unwrap());
    let forged = reqwest::Client::new()
        .post(format!("{}/api/files/folder", server.base))
        .header("cookie", &cookie)
        .json(&json!({ "name": "Forged" }))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status().as_u16(), 403, "no custom header, so it may come from another site");
    assert_eq!(admin.stats().await.unwrap().total_folders, 0);

    for path in
        ["/api/profile", "/api/files", "/api/files/events", "/api/user/storage", "/api/version", "/api/sessions"]
    {
        assert_eq!(server.call(None, "GET", path, Value::Null).await.0, 401, "{path}");
    }
    for bad in ["not-a-token", "eyJhbGciOiJub25lIn0.eyJpZCI6IngifQ."] {
        let answer = server.web(None, Method::GET, "/api/profile").bearer_auth(bad).send().await.unwrap();
        assert_eq!(answer.status().as_u16(), 401);
    }
    let bearer = server.web(None, Method::GET, "/api/profile").bearer_auth(admin.session_token().unwrap());
    assert_eq!(bearer.send().await.unwrap().status().as_u16(), 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn guessing_passwords_is_slowed_down() {
    let Some(server) = Server::start("guessing").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    for _ in 0..20 {
        assert_eq!(server.client().login(ADMIN, "wrong-password", None).await.unwrap_err().status, 401);
    }
    let refused = server.client().login(ADMIN, PASSWORD, None).await.unwrap_err();
    assert_eq!(refused.status, 429, "even the right password waits");
    server.another_owner(&admin).await;
}
