//! Files beyond the everyday path: ranges, live events, folder ZIPs, trash and progress.

use std::sync::{Arc, Mutex};

use reqwest::Method;
use serde_json::{Value, json};
use tma_client::{Progress, View};

use crate::harness::{ADMIN, Server, eventually, names, put, read, text_file};

/// Stored bytes are encrypted; any slice of them reads back exactly.
#[tokio::test(flavor = "multi_thread")]
async fn contents_are_encrypted_and_ranges_are_exact() {
    let Some((server, admin)) = Server::with_storage("ranges").await else { return };
    // Longer than one encrypted chunk, and different everywhere.
    let body: String = (0..60_000).map(|n| format!("{n:06};")).collect();
    let item = put(&admin, "numbers.txt", &body, None).await;
    assert_eq!(item.size, Some(body.len() as i64));
    assert!(read(&admin, &item.id).await == body);

    let key = server.objects().await.into_iter().next().unwrap();
    let object = server.s3().get_object().bucket(&server.services.bucket).key(key).send().await.unwrap();
    let stored = object.body.collect().await.unwrap().into_bytes();
    assert!(!stored.windows(7).any(|w| w == b"000001;"), "the bucket never sees the text");

    let get = |range: String| {
        let path = format!("/api/files/{}/download", item.id);
        server.web(Some(&admin), Method::GET, &path).header("range", range).send()
    };
    let last = body.len() - 1;
    for (from, to) in [(0, 0), (5, 11), (65_530, 65_545), (131_071, 262_145), (last - 3, last)] {
        let part = get(format!("bytes={from}-{to}")).await.unwrap();
        assert_eq!(part.status().as_u16(), 206);
        assert_eq!(part.headers()["content-range"], format!("bytes {from}-{to}/{}", body.len()));
        assert!(part.text().await.unwrap() == body[from..=to], "{from}-{to}");
    }
    assert_eq!(get("bytes=-7".into()).await.unwrap().text().await.unwrap(), "059999;");
    assert_eq!(get(format!("bytes={}-", body.len())).await.unwrap().status().as_u16(), 416);
}

/// Both apps refresh on these: each change reaches everyone on the account, and nobody else.
#[tokio::test(flavor = "multi_thread")]
async fn changes_arrive_live() {
    let Some((server, admin)) = Server::with_storage("events").await else { return };
    let (sam, _) = server.sub_user(&admin, "sam@example.test", &[]).await;
    let bob = server.another_owner(&admin).await;
    let watch = |client: &tma_client::Client| {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = seen.clone();
        let subscription =
            tma_client::events::subscribe(client, Arc::new(move |event| sink.lock().unwrap().push(event.event_type)));
        (seen, subscription)
    };
    let (sams, _keep) = watch(&sam);
    let (bobs, _keep_too) = watch(&bob);
    let has = |seen: &Arc<Mutex<Vec<String>>>, kind: &str| seen.lock().unwrap().iter().any(|k| k == kind);
    eventually("both streams connect", || async { has(&sams, "connected") && has(&bobs, "connected") }).await;

    let id = put(&admin, "live.txt", "live", None).await.id;
    eventually("the upload is announced", || async { has(&sams, "file.uploaded") }).await;
    admin.rename(&id, "alive.txt").await.unwrap();
    eventually("the rename is announced", || async { has(&sams, "file.renamed") }).await;
    admin.trash(&[id]).await.unwrap();
    // Changes to several items at once arrive as one message.
    eventually("the deletion is announced", || async { has(&sams, "file.batch") }).await;
    assert_eq!(*bobs.lock().unwrap(), ["connected"], "another account hears nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_single_upload_route_stores_a_file() {
    let Some((server, admin)) = Server::with_storage("single_upload").await else { return };
    let folder = admin.create_folder("In", None).await.unwrap().id;
    let send = |name: &'static str| {
        let part = reqwest::multipart::Part::bytes(b"single".to_vec()).file_name(name);
        let form = reqwest::multipart::Form::new().text("parentId", folder.clone()).part("file", part);
        server.web(Some(&admin), Method::POST, "/api/files/upload").multipart(form).send()
    };
    let item: Value = send("one.txt").await.unwrap().json().await.unwrap();
    assert_eq!(read(&admin, item["id"].as_str().unwrap()).await, "single");
    assert_eq!(names(&admin, View::Folder(Some(folder))).await, ["one.txt"]);
    let empty = reqwest::multipart::Form::new().text("parentId", "");
    let refused = server.web(Some(&admin), Method::POST, "/api/files/upload").multipart(empty).send().await.unwrap();
    assert_eq!(refused.status().as_u16(), 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn folders_download_as_a_zip() {
    let Some((_server, admin)) = Server::with_storage("zips").await else { return };
    let folder = admin.create_folder("Trip", None).await.unwrap().id;
    let inner = admin.create_folder("Day 1", Some(&folder)).await.unwrap().id;
    put(&admin, "map.txt", "a map", Some(&folder)).await;
    let binned = put(&admin, "binned.txt", "not wanted", Some(&folder)).await.id;
    put(&admin, "notes.txt", "some notes", Some(&inner)).await;
    let other = put(&admin, "other.txt", "other", None).await.id;
    admin.trash(&[binned]).await.unwrap();

    let dest = std::env::temp_dir().join(format!("tma-it-{folder}.zip"));
    let has = |archive: &[u8], name: &str| archive.windows(name.len()).any(|w| w == name.as_bytes());
    admin.download_bulk_to(&[folder.clone(), other], &dest, Progress::new(0)).await.unwrap();
    let archive = std::fs::read(&dest).unwrap();
    for name in ["Trip/map.txt", "Trip/Day 1/notes.txt", "other.txt"] {
        assert!(has(&archive, name), "{name}");
    }
    assert!(!has(&archive, "binned.txt"), "what is in the trash stays out");
    admin.download_to(&folder, &dest, Progress::new(0)).await.unwrap();
    assert!(has(&std::fs::read(&dest).unwrap(), "Day 1/notes.txt"));
    let _ = std::fs::remove_file(&dest);
}

/// A folder's whole tree goes to the trash and comes back; emptying deletes the stored bytes too.
#[tokio::test(flavor = "multi_thread")]
async fn trash_takes_trees_and_frees_space() {
    let Some((server, admin)) = Server::with_storage("trash").await else { return };
    let folder = admin.create_folder("Old", None).await.unwrap().id;
    let file = put(&admin, "old.txt", "0123456789", Some(&folder)).await.id;
    put(&admin, "kept.txt", "kept", None).await;
    assert_eq!(admin.storage_usage().await.unwrap().used, 14);

    admin.trash(std::slice::from_ref(&folder)).await.unwrap();
    assert_eq!(names(&admin, View::Folder(None)).await, ["kept.txt"]);
    assert_eq!(names(&admin, View::Trash).await, ["Old"], "one entry, not one per file inside");
    assert_eq!(admin.file_bytes(&file).await.unwrap_err().status, 404);
    assert!(admin.search("old", 10).await.unwrap().is_empty());
    admin.restore(std::slice::from_ref(&folder)).await.unwrap();
    assert_eq!(read(&admin, &file).await, "0123456789");

    assert_eq!(admin.empty_trash().await.unwrap().job_id, None, "nothing to do");
    admin.trash(std::slice::from_ref(&folder)).await.unwrap();
    let queued = admin.empty_trash().await.unwrap();
    admin.wait_for_job(&queued.job_id.unwrap()).await.unwrap();
    assert!(names(&admin, View::Trash).await.is_empty());
    assert_eq!(admin.storage_usage().await.unwrap().used, 4);
    eventually("the deleted bytes leave the bucket", || async { server.objects().await.len() == 1 }).await;

    // Replacing contents drops the old object as well.
    let kept = admin.search("kept", 10).await.unwrap().remove(0).id;
    let before = server.objects().await;
    admin.replace(&kept, &text_file("kept.txt", "newer", None), Progress::new(0)).await.unwrap();
    eventually("the replaced bytes leave the bucket", || async {
        let now = server.objects().await;
        now.len() == 1 && now != before
    })
    .await;
}

/// What someone takes out of the trash while it is being emptied keeps its row and its bytes.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_wins_over_a_deletion_under_way() {
    let Some((server, admin)) = Server::with_storage("trash_race").await else { return };
    let file = put(&admin, "saved.txt", "saved", None).await.id;
    let me = admin.profile().await.unwrap().id;
    let lock = format!("SELECT 1 FROM users WHERE id = '{me}' FOR NO KEY UPDATE");
    let pause = || tokio::time::sleep(std::time::Duration::from_secs(1));
    admin.trash(std::slice::from_ref(&file)).await.unwrap();

    let mut restoring = server.state.pool.begin().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(lock.clone())).execute(&mut *restoring).await.unwrap();
    sqlx::query("UPDATE files SET deleted_at = NULL").execute(&mut *restoring).await.unwrap();
    let job = admin.delete_forever(std::slice::from_ref(&file)).await.unwrap().job_id.unwrap();
    pause().await;
    restoring.commit().await.unwrap();
    admin.wait_for_job(&job).await.unwrap();
    pause().await;
    assert_eq!(read(&admin, &file).await, "saved");

    // A cleanup queued by a save that did commit leaves what the file now holds alone.
    let keys: Vec<String> = server.objects().await.into_iter().collect();
    let id = server.state.jobs.send("object-cleanup", json!({ "keys": keys }), None, 0).await.unwrap();
    let done = format!("SELECT COUNT(*) FROM job_queue WHERE id = '{id}' AND state = 'completed'");
    eventually("the cleanup ran", || async { server.count(&done).await == 1 }).await;
    assert_eq!(read(&admin, &file).await, "saved");

    // Something added to a folder as it is trashed goes along, rather than live in a trashed folder.
    let folder = admin.create_folder("Going", None).await.unwrap().id;
    let mut adding = server.state.pool.begin().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(lock)).execute(&mut *adding).await.unwrap();
    let insert =
        "INSERT INTO files(id, name, type, parent_id, user_id) VALUES('addedaddedadded1', 'late', 'folder', $1, $2)";
    sqlx::query(insert).bind(&folder).bind(&me).execute(&mut *adding).await.unwrap();
    let trash = async { admin.trash(std::slice::from_ref(&folder)).await.unwrap() };
    let commit = async {
        pause().await;
        adding.commit().await.unwrap();
    };
    tokio::join!(trash, commit);
    assert_eq!(server.count("SELECT COUNT(*) FROM files WHERE type = 'folder' AND deleted_at IS NULL").await, 0);
}

/// The apps draw a progress bar from these lines while many items are moved to the trash.
#[tokio::test(flavor = "multi_thread")]
async fn bulk_changes_report_progress() {
    let Some(server) = Server::start("progress").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let mut ids = Vec::new();
    for n in 0..30 {
        ids.push(admin.create_folder(&format!("Folder {n}"), None).await.unwrap().id);
    }
    for (path, left) in [("delete", 0), ("trash/restore", 30)] {
        let response = server
            .web(Some(&admin), Method::POST, &format!("/api/files/{path}"))
            .header("accept", "application/x-ndjson")
            .json(&json!({ "ids": ids }))
            .send()
            .await
            .unwrap();
        let text = response.text().await.unwrap();
        let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let done: Vec<i64> = lines.iter().filter_map(|l| l["done"].as_i64()).collect();
        assert_eq!(done, [0, 25, 30], "{path}: {text}");
        assert_eq!(lines.last().unwrap()["type"], "done");
        assert_eq!(admin.stats().await.unwrap().total_folders, left);
    }
}

/// Names the drive and both apps could not show are refused wherever a name is given.
#[tokio::test(flavor = "multi_thread")]
async fn bad_names_and_impossible_moves_are_refused() {
    let Some(server) = Server::start("names").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let outer = admin.create_folder("Outer", None).await.unwrap().id;
    let inner = admin.create_folder("Inner", Some(&outer)).await.unwrap().id;
    for bad in ["", "  ", "a/b", "a\\b", &"x".repeat(256)] {
        assert_eq!(admin.create_folder(bad, None).await.unwrap_err().status, 422, "{bad:?}");
        assert_eq!(admin.rename(&outer, bad).await.unwrap_err().status, 422, "{bad:?}");
    }
    assert!(admin.move_items(std::slice::from_ref(&outer), Some(&inner)).await.is_err(), "into its own subfolder");
    assert!(admin.move_items(std::slice::from_ref(&outer), Some(&outer)).await.is_err(), "into itself");
    assert_eq!(admin.info(&inner).await.unwrap().location_path, ["Outer"]);
    let many = vec!["x".to_string(); 501];
    for path in ["star", "delete", "copy", "move", "trash/restore", "trash/delete", "download/bulk"] {
        let body = json!({ "ids": many, "starred": true });
        assert_eq!(server.call(Some(&admin), "POST", &format!("/api/files/{path}"), body).await.0, 422, "{path}");
    }
}
