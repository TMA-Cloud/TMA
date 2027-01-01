//! Two-step sign-in: enrolling, signing in with a code or a backup code, turning it off.

use ring::hmac;
use serde_json::json;

use crate::harness::{ADMIN, PASSWORD, Server, eventually};

/// The code an authenticator app would show now, worked out apart from the server's own code.
fn code(secret: &str) -> String {
    let key = data_encoding::BASE32_NOPAD.decode(secret.as_bytes()).unwrap();
    let step = jiff::Timestamp::now().as_second() / 30;
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &key), &step.to_be_bytes());
    let digest = tag.as_ref();
    let at = (digest[19] & 15) as usize;
    let number = u32::from_be_bytes(digest[at..at + 4].try_into().unwrap()) & 0x7fff_ffff;
    format!("{:06}", number % 1_000_000)
}

fn wrong(secret: &str) -> String {
    let right: u32 = code(secret).parse().unwrap();
    format!("{:06}", (right + 500_000) % 1_000_000)
}

#[tokio::test(flavor = "multi_thread")]
async fn two_step_sign_in() {
    let Some(server) = Server::start("mfa").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    // A code is good once; tests cannot wait half a minute for the next one.
    let next_code = || server.sql("UPDATE users SET mfa_last_time_step = NULL");
    let login = |with: Option<String>| {
        let client = server.client();
        async move { client.login(ADMIN, PASSWORD, with.as_deref()).await }
    };

    assert!(!admin.mfa_status().await.unwrap().enabled);
    // Whoever finds an old session open could otherwise lock the owner out with a code of their own.
    server.sql("UPDATE sessions SET created_at = NOW() - INTERVAL '11 minutes'").await;
    assert_eq!(admin.mfa_setup().await.unwrap_err().status, 403);
    server.sql("UPDATE sessions SET created_at = NOW()").await;
    let setup = admin.mfa_setup().await.unwrap();
    assert!(setup.qr_code.starts_with("data:image/png;base64,"));
    assert_eq!(admin.mfa_verify(&wrong(&setup.secret)).await.unwrap_err().status, 400);
    assert!(!admin.mfa_status().await.unwrap().enabled, "not on before a code proves the app works");
    login(None).await.unwrap();

    let backup = admin.mfa_verify(&code(&setup.secret)).await.unwrap().backup_codes;
    assert_eq!(backup.len(), 10);
    assert!(admin.mfa_status().await.unwrap().enabled);
    assert_eq!(admin.mfa_setup().await.unwrap_err().status, 400, "enrolling again would replace the secret");

    assert!(login(None).await.unwrap_err().needs_mfa(), "the apps ask for a code on this answer");
    assert!(login(Some(wrong(&setup.secret))).await.unwrap_err().is_unauthorized());
    next_code().await;
    let now = code(&setup.secret);
    assert!(login(Some(now.clone())).await.unwrap().mfa_enabled);
    assert!(login(Some(now)).await.unwrap_err().is_unauthorized(), "a code seen once is spent");
    next_code().await;
    let stolen = code(&setup.secret);
    let at_once = futures::future::join_all((0..4).map(|_| login(Some(stolen.clone())))).await;
    assert_eq!(at_once.iter().filter(|r| r.is_ok()).count(), 1, "one code lets one of several sign-ins through");

    login(Some(backup[0].clone())).await.unwrap();
    assert!(login(Some(backup[0].clone())).await.unwrap_err().is_unauthorized(), "a backup code works once");
    assert_eq!(admin.mfa_backup_count().await.unwrap(), 9);
    let regenerate = |body: serde_json::Value| async {
        server.call(Some(&admin), "POST", "/api/mfa/backup-codes/regenerate", body).await
    };
    assert_eq!(regenerate(json!({})).await.0, 400, "a session alone gets no new way in");
    assert_eq!(regenerate(json!({ "code": "nonsense" })).await.0, 400);
    assert_eq!(admin.mfa_backup_count().await.unwrap(), 9);
    let (status, renewed) = regenerate(json!({ "code": backup[2] })).await;
    assert_eq!(status, 200);
    let renewed: Vec<String> = serde_json::from_value(renewed["backupCodes"].clone()).unwrap();
    assert_eq!(admin.mfa_backup_count().await.unwrap(), 10);
    assert!(login(Some(backup[1].clone())).await.unwrap_err().is_unauthorized(), "old codes stop working");

    // Changing the password takes a code as well.
    admin.set_password_change(true).await.unwrap();
    let new = "an-entirely-new-password";
    assert_eq!(admin.change_password(PASSWORD, new, None).await.unwrap_err().status, 400);
    assert_eq!(admin.change_password(PASSWORD, new, Some("000")).await.unwrap_err().status, 400, "still signed in");
    // A backup code outlives a change that is refused for another reason.
    for old in ["not-the-password", new] {
        assert_eq!(admin.change_password(old, new, Some(&renewed[1])).await.unwrap_err().status, 400);
    }
    assert_eq!(admin.change_password(PASSWORD, PASSWORD, Some(&renewed[1])).await.unwrap_err().status, 400);
    assert_eq!(admin.mfa_backup_count().await.unwrap(), 10);

    assert_eq!(admin.mfa_disable("nonsense").await.unwrap_err().status, 400);
    assert!(admin.mfa_status().await.unwrap().enabled);
    admin.mfa_disable(&renewed[0]).await.unwrap();
    login(None).await.unwrap();
    assert_eq!(server.count("SELECT COUNT(*) FROM mfa_backup_codes").await, 0);
    let audited = "SELECT COUNT(DISTINCT action) FROM audit_log WHERE action LIKE 'auth.mfa%' AND status = 'success'";
    eventually("each change is audited", || async { server.count(audited).await == 3 }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_backup_codes_have_to_wait() {
    let Some(server) = Server::start("mfa_codes").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let secret = admin.mfa_setup().await.unwrap().secret;
    let mut codes = admin.mfa_verify(&code(&secret)).await.unwrap().backup_codes;
    for expected in [200, 429] {
        let body = json!({ "code": codes[0] });
        let (status, answer) = server.call(Some(&admin), "POST", "/api/mfa/backup-codes/regenerate", body).await;
        assert_eq!(status, expected, "{answer}");
        codes = serde_json::from_value(answer["backupCodes"].clone()).unwrap_or_default();
    }
    assert_eq!(admin.mfa_backup_count().await.unwrap(), 10, "the code is not spent on being told to wait");
}

/// The old password was still right when it was checked, but not when the session began.
#[tokio::test(flavor = "multi_thread")]
async fn signing_in_during_a_password_change_does_not_survive_it() {
    let Some(server) = Server::start("mfa_race").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let id = admin.profile().await.unwrap().id;
    let secret = admin.mfa_setup().await.unwrap().secret;
    let codes = admin.mfa_verify(&code(&secret)).await.unwrap().backup_codes;

    // Holds the sign-in after its password check, where it spends the backup code.
    let mut held = server.state.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE mfa_backup_codes IN ACCESS EXCLUSIVE MODE").execute(&mut *held).await.unwrap();
    let late = server.client();
    let change = async {
        server.blocked(1).await;
        tma_server::models::users::invalidate_all_sessions(&server.state, &id).await.unwrap();
        held.commit().await.unwrap();
    };
    let (signed_in, ()) = tokio::join!(late.login(ADMIN, PASSWORD, Some(&codes[0])), change);
    signed_in.unwrap();
    assert!(late.profile().await.unwrap_err().is_unauthorized());
}

#[tokio::test(flavor = "multi_thread")]
async fn guessing_codes_is_slowed_down() {
    let Some(server) = Server::start("mfa_guessing").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let secret = admin.mfa_setup().await.unwrap().secret;
    for _ in 0..5 {
        assert_eq!(admin.mfa_verify("000").await.unwrap_err().status, 400);
    }
    assert_eq!(admin.mfa_verify(&code(&secret)).await.unwrap_err().status, 429);
}

/// Two requests at once pass the wait together; only one gets new codes, and only its code is spent.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_is_not_spent_on_losing_a_race() {
    let Some(server) = Server::start("mfa_codes_race").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let secret = admin.mfa_setup().await.unwrap().secret;
    let codes = admin.mfa_verify(&code(&secret)).await.unwrap().backup_codes;
    server.sql("UPDATE users SET mfa_last_time_step = NULL").await;
    let renew =
        |code: String| server.call(Some(&admin), "POST", "/api/mfa/backup-codes/regenerate", json!({ "code": code }));
    let mut held = server.state.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM users FOR NO KEY UPDATE").execute(&mut *held).await.unwrap();
    let second = async {
        server.blocked(1).await;
        let release = async {
            server.blocked(2).await;
            held.commit().await.unwrap();
        };
        tokio::join!(renew(code(&secret)), release).0
    };
    let (first, second) = tokio::join!(renew(codes[0].clone()), second);
    assert_eq!((first.0, second.0), (200, 429), "{first:?} {second:?}");
    assert_eq!(server.count("SELECT COUNT(*) FROM users WHERE mfa_last_time_step IS NULL").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_check_does_not_start_the_wait() {
    let Some(server) = Server::start("mfa_codes_failed").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let secret = admin.mfa_setup().await.unwrap().secret;
    let codes = admin.mfa_verify(&code(&secret)).await.unwrap().backup_codes;
    let renew = async || {
        let body = json!({ "code": codes[0] });
        server.call(Some(&admin), "POST", "/api/mfa/backup-codes/regenerate", body).await.0
    };
    server.sql("ALTER TABLE mfa_backup_codes RENAME TO away").await;
    assert_eq!(renew().await, 500);
    server.sql("ALTER TABLE away RENAME TO mfa_backup_codes").await;
    assert_eq!(renew().await, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_code_does_not_start_the_wait() {
    let Some(server) = Server::start("mfa_codes_wrong").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let secret = admin.mfa_setup().await.unwrap().secret;
    let codes = admin.mfa_verify(&code(&secret)).await.unwrap().backup_codes;
    for (code, expected) in [("WRONGONE", 400), (codes[0].as_str(), 200)] {
        let body = json!({ "code": code });
        assert_eq!(server.call(Some(&admin), "POST", "/api/mfa/backup-codes/regenerate", body).await.0, expected);
    }
}
