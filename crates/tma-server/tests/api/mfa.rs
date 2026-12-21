//! Two-step sign-in: enrolling, signing in with a code or a backup code, turning it off.

use ring::hmac;

use crate::harness::{ADMIN, PASSWORD, Server};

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
    let renewed = admin.mfa_regenerate_codes().await.unwrap().backup_codes;
    assert_eq!(admin.mfa_backup_count().await.unwrap(), 10);
    assert!(login(Some(backup[1].clone())).await.unwrap_err().is_unauthorized(), "old codes stop working");
    assert_eq!(admin.mfa_regenerate_codes().await.unwrap_err().status, 429, "with a wait between new sets");

    // Changing the password takes a code as well.
    admin.set_password_change(true).await.unwrap();
    let new = "an-entirely-new-password";
    assert_eq!(admin.change_password(PASSWORD, new, None).await.unwrap_err().status, 400);
    assert_eq!(admin.change_password(PASSWORD, new, Some("000")).await.unwrap_err().status, 401);

    assert_eq!(admin.mfa_disable("nonsense").await.unwrap_err().status, 400);
    assert!(admin.mfa_status().await.unwrap().enabled);
    admin.mfa_disable(&renewed[0]).await.unwrap();
    login(None).await.unwrap();
    assert_eq!(server.count("SELECT COUNT(*) FROM mfa_backup_codes").await, 0);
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
