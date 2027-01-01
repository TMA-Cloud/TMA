//! Signing in and out, sessions, passwords, and requests that must be refused.

use reqwest::Method;
use serde_json::{Value, json};
use tma_server::cache::keys;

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
    assert_eq!(here.session_user(), Some(here.profile().await.unwrap().id));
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
    // Signed with the right secret, but bound to no session that could be ended.
    let me = admin.profile().await.unwrap();
    let claims = json!({ "id": me.id, "v": 1, "exp": jiff::Timestamp::now().as_second() + 600 });
    let unbound = tma_server::auth::jwt::sign_value(&server.state.config.jwt_secret, &claims).unwrap();
    for bad in ["not-a-token", "eyJhbGciOiJub25lIn0.eyJpZCI6IngifQ.", &unbound] {
        let answer = server.web(None, Method::GET, "/api/profile").bearer_auth(bad).send().await.unwrap();
        assert_eq!(answer.status().as_u16(), 401);
    }
    let bearer = server.web(None, Method::GET, "/api/profile").bearer_auth(admin.session_token().unwrap());
    assert_eq!(bearer.send().await.unwrap().status().as_u16(), 200);
}

/// Guesses sent at once, each under another spelling of the one address, still count together.
#[tokio::test(flavor = "multi_thread")]
async fn guesses_count_however_they_are_sent() {
    let Some(server) = Server::start("guess_burst").await else { return };
    server.sign_up("Ada", "ada@gmail.com").await;
    let guesses = (0..40).map(|n| {
        let client = server.client();
        async move { client.login(&format!("a.d.a+{n}@gmail.com"), "wrong-password", None).await.unwrap_err().status }
    });
    let answers = futures::future::join_all(guesses).await;
    assert_eq!(answers.iter().filter(|s| **s == 401).count(), 20, "{answers:?}");
    assert_eq!(answers.iter().filter(|s| **s == 429).count(), 20);
}

/// Several people signing up on a new server at once: one is the first user, and it closes behind them.
#[tokio::test(flavor = "multi_thread")]
async fn only_one_account_can_be_the_first() {
    let Some(server) = Server::start("first_race").await else { return };
    let tries = (0..4).map(|n| {
        let client = server.client();
        async move { client.signup(None, &format!("user{n}@example.test"), PASSWORD).await.is_ok() }
    });
    let done = futures::future::join_all(tries).await;
    assert_eq!(done.iter().filter(|ok| **ok).count(), 1);
    assert!(!server.client().public_signup_status().await.unwrap().signup_enabled);
    let first = "SELECT COUNT(*) FROM users u JOIN app_settings s ON s.first_user_id = u.id";
    assert_eq!(server.count(first).await, 1);
}

/// A signed-out tab or app hears nothing more, though its connection was open already.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_stream_ends_with_its_session() {
    let Some(server) = Server::start("events_end").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let other = server.sign_in(ADMIN).await;
    let mut stream = server.web(Some(&other), Method::GET, "/api/files/events").send().await.unwrap();
    let pause = || tokio::time::sleep(std::time::Duration::from_millis(1500));
    pause().await;
    admin.create_folder("While signed in", None).await.unwrap();
    let mut seen = String::new();
    let hears = async {
        while !seen.contains("While signed in") {
            seen.push_str(&String::from_utf8_lossy(&stream.chunk().await.unwrap().expect("still open")));
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), hears).await.expect("the open stream hears of it");
    admin.revoke_other_sessions().await.unwrap();
    pause().await;
    admin.create_folder("After signing out", None).await.unwrap();
    let rest = tokio::time::timeout(std::time::Duration::from_secs(10), stream.text()).await;
    let rest = rest.expect("the stream ends").unwrap();
    assert!(!rest.contains("After signing out"), "{rest}");
}

/// The apps drop the saved sign-in on a 401, so a database that does not answer must not give one.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_error_signs_nobody_out() {
    let Some(server) = Server::start("auth_db").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let id = admin.profile().await.unwrap().id;
    let mut stream = server.web(Some(&admin), Method::GET, "/api/files/events").send().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;

    server.sql("ALTER TABLE users RENAME TO away").await;
    let cached = [keys::token_version(&id), keys::account(&id)];
    server.state.cache.invalidate(&cached).await;
    assert_eq!(admin.stats().await.unwrap_err().status, 500);
    server.state.events.publish(&id, "file.starred", json!({ "id": "meanwhile" })).await;
    let mut seen = String::new();
    let hears = async {
        while !seen.contains("meanwhile") {
            seen.push_str(&String::from_utf8_lossy(&stream.chunk().await.unwrap().expect("still open")));
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), hears).await.expect("the stream goes on");

    server.sql("ALTER TABLE away RENAME TO users").await;
    admin.stats().await.unwrap();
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
