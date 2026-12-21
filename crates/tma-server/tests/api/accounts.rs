//! Who may do what: other accounts, sub-users and the first user's own pages.

use serde_json::{Value, json};
use tma_client::{ListQuery, View};
use tma_core::permissions;

use crate::harness::{ADMIN, PASSWORD, Server, names, put, read};

/// Every endpoint that takes an id, called by someone from another account.
#[tokio::test(flavor = "multi_thread")]
async fn accounts_cannot_reach_each_other() {
    let Some((server, admin)) = Server::with_storage("isolation").await else { return };
    let bob = server.another_owner(&admin).await;
    let folder = admin.create_folder("Private", None).await.unwrap().id;
    let file = put(&admin, "secret.txt", "for Ada only", Some(&folder)).await.id;
    let gone = put(&admin, "gone.txt", "trashed", None).await.id;
    admin.trash(std::slice::from_ref(&gone)).await.unwrap();
    let job = admin.copy_items(std::slice::from_ref(&file), None).await.unwrap().job_id.unwrap();
    admin.wait_for_job(&job).await.unwrap();

    let ids = json!({ "ids": [file] });
    let attempts = [
        ("GET", format!("/api/files/{file}/info"), Value::Null),
        ("GET", format!("/api/files/{file}/download"), Value::Null),
        ("GET", format!("/api/files/{folder}/download"), Value::Null),
        ("GET", format!("/api/files/jobs/{job}"), Value::Null),
        ("POST", format!("/api/files/{file}/lock"), json!({})),
        ("POST", "/api/files/rename".into(), json!({ "id": file, "name": "mine.txt" })),
        ("POST", "/api/files/copy".into(), ids.clone()),
        ("POST", "/api/files/move".into(), ids.clone()),
        ("POST", "/api/files/share".into(), ids.clone()),
        ("POST", "/api/files/download/bulk".into(), ids.clone()),
        ("POST", "/api/files/download/bulk/ticket".into(), ids.clone()),
        ("POST", "/api/files/trash/restore".into(), json!({ "ids": [gone] })),
    ];
    for (method, path, body) in attempts {
        let (status, answer) = server.call(Some(&bob), method, &path, body).await;
        assert_eq!(status, 404, "{method} {path}: {answer}");
    }
    // These answer for whatever of the ids is the caller's own, which here is nothing.
    for path in ["star", "delete", "trash/delete", "share/links", "link-parent-share"] {
        let body = json!({ "ids": [file, gone], "starred": true });
        let (status, answer) = server.call(Some(&bob), "POST", &format!("/api/files/{path}"), body).await;
        assert!(status < 300 && answer["links"].as_object().is_none_or(|l| l.is_empty()), "{path}: {answer}");
        if let Some(job) = answer["jobId"].as_str() {
            bob.wait_for_job(job).await.unwrap();
        }
    }
    let theirs = crate::harness::text_file("secret.txt", "overwritten", None);
    assert_eq!(bob.replace(&file, &theirs, tma_client::Progress::new(0)).await.unwrap_err().status, 404);
    // Into a folder of someone else: a new folder, an upload, a move.
    assert!(bob.create_folder("Planted", Some(&folder)).await.is_err());
    let options = tma_client::UploadOptions { parent_id: Some(folder.clone()) };
    assert!(bob.upload(&theirs, &options, tma_client::Progress::new(0)).await.is_err());
    let own = put(&bob, "own.txt", "Bob's", None).await.id;
    assert!(bob.move_items(std::slice::from_ref(&own), Some(&folder)).await.is_err());

    assert!(bob.search("secret", 10).await.unwrap().is_empty());
    assert!(
        bob.list(&View::Folder(Some(folder.clone())), &ListQuery::default()).await.is_ok_and(|l| l.files.is_empty())
    );
    assert_eq!(names(&bob, View::Folder(None)).await, ["own.txt"]);
    assert!(names(&bob, View::Trash).await.is_empty() && names(&bob, View::Starred).await.is_empty());
    assert_eq!(bob.recent(10).await.unwrap().len(), 1);

    assert_eq!(names(&admin, View::Folder(Some(folder))).await, ["secret.txt"]);
    assert_eq!(admin.file_bytes(&own).await.unwrap_err().status, 404, "nor the first user into others' files");
    assert_eq!(read(&admin, &file).await, "for Ada only");
    assert_eq!(names(&admin, View::Trash).await, ["gone.txt"]);
    assert!(!admin.info(&file).await.unwrap().starred);
}

/// Each permission opens its own actions and no others.
#[tokio::test(flavor = "multi_thread")]
async fn sub_users_do_only_what_was_granted() {
    let Some((server, admin)) = Server::with_storage("grants").await else { return };
    let folder = admin.create_folder("Team", None).await.unwrap().id;
    let id = put(&admin, "plan.txt", "plan", None).await.id;
    let ids = json!({ "ids": [id] });
    // Per permission, a request that needs it. Refusal comes before anything is changed.
    let needs = [
        ("files.download", "GET", format!("/api/files/{id}/download"), Value::Null),
        ("files.download", "POST", "/api/files/download/bulk".into(), ids.clone()),
        ("files.download", "POST", "/api/files/download/bulk/ticket".into(), ids.clone()),
        ("files.upload", "POST", "/api/files/folder".into(), json!({ "name": "" })),
        ("files.upload", "POST", "/api/files/copy".into(), json!({ "ids": [] })),
        ("files.upload", "POST", "/api/files/upload/check".into(), json!({ "fileSize": 1 })),
        ("files.edit", "POST", "/api/files/rename".into(), json!({ "id": id, "name": "" })),
        ("files.edit", "POST", "/api/files/move".into(), json!({ "ids": [] })),
        ("files.edit", "POST", "/api/files/star".into(), json!({ "ids": [] })),
        ("files.edit", "POST", format!("/api/files/{id}/lock"), json!({})),
        ("files.share", "POST", "/api/files/share".into(), json!({ "ids": [] })),
        ("files.share", "POST", "/api/files/share/links".into(), json!({ "ids": [] })),
        ("files.share", "POST", "/api/files/link-parent-share".into(), json!({ "ids": [] })),
        ("files.delete", "POST", "/api/files/delete".into(), json!({ "ids": [] })),
        ("files.restore", "POST", "/api/files/trash/restore".into(), json!({ "ids": [] })),
        ("files.purge", "POST", "/api/files/trash/delete".into(), json!({ "ids": [] })),
        ("files.purge", "POST", "/api/files/trash/empty".into(), Value::Null),
    ];
    for permission in permissions::all_keys() {
        assert!(needs.iter().any(|n| n.0 == permission), "no request here needs {permission}");
        let email = format!("{}@example.test", permission.replace('.', "-"));
        let (sub, _) = server.sub_user(&admin, &email, &[&permission]).await;
        for (need, method, path, body) in &needs {
            let (status, answer) = server.call(Some(&sub), method, path, body.clone()).await;
            assert_eq!(status != 403, *need == permission, "{permission}: {method} {path} gave {status} {answer}");
        }
    }

    // Looking needs no permission, and what a sub-user makes belongs to the owner.
    let (looker, _) = server.sub_user(&admin, "looker@example.test", &[]).await;
    assert_eq!(names(&looker, View::Folder(None)).await.len(), 2);
    let (maker, _) = server.sub_user(&admin, "maker@example.test", &["files.upload"]).await;
    put(&maker, "made.txt", "made", Some(&folder)).await;
    assert_eq!(names(&admin, View::Folder(Some(folder))).await, ["made.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn owners_manage_their_own_sub_users() {
    let Some(server) = Server::start("sub_users").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let bob = server.another_owner(&admin).await;
    let (sam, created) = server.sub_user(&admin, "sam@example.test", &["files.download"]).await;
    let profile = sam.profile().await.unwrap();
    assert!(profile.is_sub_user);
    assert_eq!(profile.permissions, ["files.download"]);

    let listed = admin.sub_users().await.unwrap();
    assert_eq!(listed.sub_users.len(), 1);
    assert_eq!(listed.available_permissions, permissions::catalog());
    assert!(bob.sub_users().await.unwrap().sub_users.is_empty());
    let all = permissions::all_keys();
    assert_eq!(bob.update_sub_user(&created.id, &all).await.unwrap_err().status, 404);
    assert_eq!(bob.delete_sub_user(&created.id).await.unwrap_err().status, 404);
    // Nor may a sub-user widen its own grants or add logins.
    assert_eq!(sam.sub_users().await.unwrap_err().status, 403);
    assert_eq!(sam.update_sub_user(&created.id, &all).await.unwrap_err().status, 403);
    assert_eq!(sam.delete_sub_user(&created.id).await.unwrap_err().status, 403);

    let add = |email: &str, name: &str, permissions: Value| {
        let body = json!({ "email": email, "password": PASSWORD, "name": name, "permissions": permissions });
        let (server, admin) = (&server, &admin);
        async move { server.call(Some(admin), "POST", "/api/user/sub-users", body).await.0 }
    };
    assert_eq!(add("bob@example.test", "Twice", json!([])).await, 409, "one address, one login");
    assert_eq!(add("new@example.test", " ", json!([])).await, 422);
    assert!(add("new@example.test", "New", json!(["files.everything"])).await >= 400, "unknown permission");

    // A change of grants counts from the very next request.
    assert_eq!(sam.create_folder("Notes", None).await.unwrap_err().status, 403);
    admin.update_sub_user(&created.id, &["files.upload".into()]).await.unwrap();
    sam.create_folder("Notes", None).await.unwrap();
    admin.update_sub_user(&created.id, &[]).await.unwrap();
    assert_eq!(sam.create_folder("More", None).await.unwrap_err().status, 403);

    admin.delete_sub_user(&created.id).await.unwrap();
    assert!(sam.profile().await.unwrap_err().is_unauthorized());
    assert!(server.client().login("sam@example.test", PASSWORD, None).await.is_err());
    assert_eq!(names(&admin, View::Folder(None)).await, ["Notes"], "its folders stay with the owner");
}

/// Everything the first user manages, tried by another owner and by the first user's sub-user.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_first_user_manages_the_server() {
    let Some(server) = Server::start("first_user").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let bob = server.another_owner(&admin).await;
    let everything: Vec<String> = permissions::all_keys();
    let everything: Vec<&str> = everything.iter().map(String::as_str).collect();
    let (sam, _) = server.sub_user(&admin, "sam@example.test", &everything).await;
    let me = bob.profile().await.unwrap().id;

    let reads = [
        "all",
        "storage-config",
        "onlyoffice-config",
        "share-base-url-config",
        "known-proxies-config",
        "activity-config",
        "active-clients",
        "orphans",
    ];
    let writes = [
        ("POST", "signup-toggle", json!({ "enabled": false })),
        ("PUT", "hide-file-extensions-config", json!({ "hidden": true })),
        ("PUT", "desktop-only-config", json!({ "enabled": true })),
        ("PUT", "password-change-config", json!({ "enabled": true })),
        ("PUT", "cloud-drive-config", json!({ "saveOnly": false })),
        ("PUT", "onlyoffice-config", json!({ "url": "http://evil.test", "jwtSecret": "x" })),
        ("PUT", "share-base-url-config", json!({ "url": "http://evil.test" })),
        ("PUT", "max-upload-size-config", json!({ "maxBytes": 2_000_000 })),
        ("PUT", "known-proxies-config", json!({ "knownProxies": ["0.0.0.0/0"] })),
        ("PUT", "session-timeout-config", json!({ "idleDays": 365 })),
        ("PUT", "access-time-config", json!({ "enabled": false, "windowMinutes": 0, "flushSeconds": 1 })),
        ("PUT", "storage-limit", json!({ "targetUserId": me, "storageLimit": null })),
        ("PUT", "storage-config", serde_json::to_value(server.storage_input()).unwrap()),
        ("POST", "storage-config/test", serde_json::to_value(server.storage_input()).unwrap()),
        ("POST", "orphans/delete", json!({ "storageKeys": ["x"] })),
    ];
    let settings = "SELECT md5(app_settings::text) FROM app_settings";
    let before: String = sqlx::query_scalar(settings).fetch_one(&server.state.pool).await.unwrap();
    for client in [&bob, &sam] {
        for path in reads {
            let status = server.call(Some(client), "GET", &format!("/api/user/{path}"), Value::Null).await.0;
            assert_eq!(status, 403, "GET {path}");
        }
        for (method, path, body) in &writes {
            let status = server.call(Some(client), method, &format!("/api/user/{path}"), body.clone()).await.0;
            assert_eq!(status, 403, "{method} {path}");
        }
        let status = client.signup_status().await.unwrap();
        assert!(!status.can_toggle && status.total_users.is_none(), "the apps hide the controls on this");
        assert!(!client.storage_status().await.unwrap().can_configure);
        assert!(!client.cloud_drive_config().await.unwrap().can_configure);
    }
    let after: String = sqlx::query_scalar(settings).fetch_one(&server.state.pool).await.unwrap();
    assert_eq!(before, after, "a refused change changes nothing");

    let page = admin.users(None).await.unwrap();
    let emails: Vec<&str> = page.users.iter().map(|u| u.email.as_str()).collect();
    assert_eq!(emails, [ADMIN, "sam@example.test", "bob@example.test"], "sub-users follow their owner");
}
