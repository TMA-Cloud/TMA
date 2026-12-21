//! Storage limits and the upload size limit, wherever bytes can come in.

use reqwest::Method;
use serde_json::{Value, json};
use tma_client::{Progress, UploadOptions};
use tma_server::services::limits;

use crate::harness::{ADMIN, Server, eventually, put, read, text_file};

#[tokio::test(flavor = "multi_thread")]
async fn storage_limits_hold_everywhere() {
    let Some((server, admin)) = Server::with_storage("quota").await else { return };
    let bob = server.another_owner(&admin).await;
    let id = bob.profile().await.unwrap().id;
    assert_eq!(bob.storage_usage().await.unwrap().total, None, "unlimited until the first user says otherwise");
    admin.set_storage_limit(&id, Some(1000)).await.unwrap();
    let file = put(&bob, "most.bin", &"x".repeat(600), None).await.id;
    let usage = bob.storage_usage().await.unwrap();
    assert_eq!((usage.used, usage.total, usage.free), (600, Some(1000), Some(400)));

    let check = |size: i64| {
        let (server, bob) = (&server, &bob);
        async move { server.call(Some(bob), "POST", "/api/files/upload/check", json!({ "fileSize": size })).await }
    };
    assert_eq!(check(400).await.0, 200);
    let (status, answer) = check(401).await;
    assert_eq!((status, answer["error"].as_str()), (413, Some("STORAGE_LIMIT_EXCEEDED")));
    assert_eq!(check(-1).await.0, 422);

    let more = text_file("more.bin", &"y".repeat(500), None);
    assert!(bob.upload(&more, &UploadOptions::default(), Progress::new(0)).await.is_err());
    let grown = text_file("most.bin", &"z".repeat(1001), None);
    assert_eq!(bob.replace(&file, &grown, Progress::new(0)).await.unwrap_err().status, 413);
    let copy = bob.copy_items(std::slice::from_ref(&file), None).await.unwrap().job_id.unwrap();
    // Trying again cannot help, so the first attempt is the answer.
    let refused = format!(
        "SELECT COUNT(*) FROM job_queue WHERE id = '{copy}' AND state = 'failed' AND retry_count = 1 AND error LIKE '%limit%'"
    );
    eventually("the copy is refused for good", || async { server.count(&refused).await == 1 }).await;
    let told = bob.file_job(&copy).await.unwrap_err();
    assert_eq!((told.status, told.code.as_deref()), (413, Some("STORAGE_LIMIT_EXCEEDED")), "{told:?}");
    assert_eq!(told.message, "Storage limit exceeded", "whoever waits for it hears why");
    assert_eq!(bob.storage_usage().await.unwrap().used, 600);
    assert_eq!(read(&bob, &file).await, "x".repeat(600), "the refused replace left it alone");
    // What replaces a file only counts by its difference.
    bob.replace(&file, &text_file("most.bin", &"z".repeat(1000), None), Progress::new(0)).await.unwrap();

    // A sub-user uses the owner's space.
    let (sam, _) = server.sub_user(&bob, "sam@example.test", &["files.upload"]).await;
    let one = text_file("one.bin", "1", None);
    assert!(sam.upload(&one, &UploadOptions::default(), Progress::new(0)).await.is_err());
    assert_eq!(sam.storage_usage().await.unwrap().used, 1000);
    let free = put(&admin, "free.bin", &"a".repeat(2000), None).await.id;
    // A storage error may pass, so that copy waits for another try.
    server.sql(&format!("UPDATE files SET path = 'missing.bin' WHERE id = '{free}'")).await;
    let copy = admin.copy_items(&[free], None).await.unwrap().job_id.unwrap();
    let waiting =
        format!("SELECT COUNT(*) FROM job_queue WHERE id = '{copy}' AND state = 'created' AND retry_count = 1");
    eventually("the copy is tried again later", || async { server.count(&waiting).await == 1 }).await;

    let set = |target: String, limit: i64| {
        let admin = &admin;
        async move { admin.set_storage_limit(&target, Some(limit)).await.map_err(|e| e.status) }
    };
    assert_eq!(set(id.clone(), 999).await.unwrap_err(), 400, "below what is stored");
    assert_eq!(set(id.clone(), 0).await.unwrap_err(), 400);
    assert_eq!(set(sam.profile().await.unwrap().id, 5000).await.unwrap_err(), 400, "set on the owner instead");
    admin.set_storage_limit(&id, None).await.unwrap();
    sam.upload(&one, &UploadOptions::default(), Progress::new(0)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn files_over_the_size_limit_are_refused() {
    const MB: usize = 1024 * 1024;
    let Some((server, admin)) = Server::with_storage("file_size").await else { return };
    let set = |max: i64| {
        let (server, admin) = (&server, &admin);
        async move {
            let body = json!({ "maxBytes": max });
            server.call(Some(admin), "PUT", "/api/user/max-upload-size-config", body).await.0
        }
    };
    assert_eq!(set(MB as i64 - 1).await, 422);
    assert_eq!(set(100 * 1024 * MB as i64 + 1).await, 422);
    assert_eq!(admin.save_max_upload(MB as i64).await.unwrap().max_bytes, MB as i64);
    assert_eq!(admin.max_upload().await.unwrap().max_bytes, MB as i64);

    let exact = put(&admin, "exact.bin", &"x".repeat(MB), None).await.id;
    let over = text_file("over.bin", &"x".repeat(MB + 1), None);
    let refused = admin.upload(&over, &UploadOptions::default(), Progress::new(0)).await.unwrap_err();
    assert!(refused.message.contains("too large"), "{refused:?}");
    assert_eq!(admin.replace(&exact, &over, Progress::new(0)).await.unwrap_err().status, 413);
    assert_eq!(admin.stats().await.unwrap().total_files, 1);
    assert_eq!(server.objects().await.len(), 1, "nothing of a refused file stays behind");
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_wait_for_a_bucket() {
    let Some(server) = Server::start("no_bucket").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let refused = admin
        .upload(&text_file("early.txt", "early", None), &UploadOptions::default(), Progress::new(0))
        .await
        .unwrap_err();
    assert_eq!(refused.status, 503);
    assert!(refused.storage_not_configured(), "the apps offer the setup on this answer");

    // A bucket that does not work is never saved.
    let mut wrong = server.storage_input();
    wrong.secret_access_key = Some("not-the-secret".into());
    let probe = admin.save_storage_config(&wrong).await.unwrap_err();
    assert_eq!((probe.status, probe.code.as_deref()), (422, Some("STORAGE_PROBE_FAILED")));
    assert!(!admin.storage_status().await.unwrap().configured);

    server.connect_bucket(&admin).await;
    let saved = admin.storage_config().await.unwrap();
    assert!(saved.configured && admin.storage_status().await.unwrap().configured);
    let shown = serde_json::to_string(&saved).unwrap();
    assert!(!shown.contains(&server.services.secret_key) && !shown.contains(&server.services.access_key), "{shown}");
    let sealed =
        format!("SELECT COUNT(*) FROM app_settings WHERE app_settings::text LIKE '%{}%'", server.services.secret_key);
    let sealed = server.count(&sealed).await;
    assert_eq!(sealed, 0, "the secret is sealed in the database");
    // Two people saving at once: the second one's form is out of date.
    let mut stale = server.storage_input();
    stale.expected_version = Some(saved.version - 1);
    assert_eq!(admin.save_storage_config(&stale).await.unwrap_err().status, 409);
    // Blank credentials keep the saved ones.
    let mut blank = server.storage_input();
    (blank.access_key_id, blank.secret_access_key) = (None, None);
    admin.save_storage_config(&blank).await.unwrap();
    put(&admin, "now.txt", "now", None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_rate_limit_says_when_to_come_back() {
    let Some((server, admin)) = Server::with_storage("rate_limits").await else { return };
    let id = admin.profile().await.unwrap().id;
    let sign_up = json!({ "email": "new@example.test", "password": "x" });
    let password = json!({ "oldPassword": "x", "newPassword": "y" });
    let bucket = serde_json::to_value(server.storage_input()).unwrap();
    for (spec, key, path, body) in [
        (limits::AUTH, "auth:127.0.0.1:new@example.test".into(), "/api/signup", sign_up),
        (limits::AUTH, "auth:127.0.0.1:".into(), "/api/change-password", password),
        (limits::MFA, format!("mfa:127.0.0.1:{id}"), "/api/mfa/verify", json!({ "code": "000000" })),
        (limits::BACKUP_CODES, format!("backup-codes:127.0.0.1:{id}"), "/api/mfa/backup-codes/regenerate", json!({})),
        (limits::UPLOAD, format!("upload:{id}"), "/api/files/upload/check", json!({ "fileSize": 1 })),
        (limits::STORAGE_CONFIG, format!("storage-config:{id}"), "/api/user/storage-config/test", bucket),
    ] {
        while server.state.limits.check(spec, &key).is_ok() {}
        let answer = server.web(Some(&admin), Method::POST, path).json(&body).send().await.unwrap();
        assert_eq!(answer.status().as_u16(), 429, "{path}");
        let number = |name: &str| answer.headers().get(name).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        assert_eq!(number("ratelimit-limit"), Some(spec.max.into()), "{path}");
        assert_eq!(number("ratelimit-remaining"), Some(0), "{path}");
        let wait = number("retry-after").unwrap_or_else(|| panic!("{path} names no wait"));
        assert!((1..=spec.window.as_secs()).contains(&wait), "{path}: {wait}");
        assert_eq!(number("ratelimit-reset"), Some(wait), "{path}");
        let body: Value = answer.json().await.unwrap();
        assert_eq!(body, json!({ "message": spec.message, "error": spec.message }), "{path}");
    }
}
