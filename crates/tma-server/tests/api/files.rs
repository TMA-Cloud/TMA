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

/// Someone who starts large downloads and stops reading does not keep others from theirs.
#[tokio::test(flavor = "multi_thread")]
async fn stalled_zips_hold_up_nobody() {
    let Some((server, admin)) = Server::with_storage("stalled_zips").await else { return };
    let me = admin.profile().await.unwrap().id;
    let large = admin.create_folder("Large", None).await.unwrap().id;
    let small = admin.create_folder("Small", None).await.unwrap().id;
    put(&admin, "note.txt", "a note", Some(&small)).await;
    let filler = "x".repeat(150);
    server
        .sql(&format!(
            "INSERT INTO files(id, name, type, parent_id, user_id)
               SELECT 'filler' || n, LPAD(n::text, 6, '0') || '{filler}', 'folder', '{large}', '{me}' FROM generate_series(1, 45000) n"
        ))
        .await;
    let start = |id: &str| server.web(Some(&admin), Method::GET, &format!("/api/files/{id}/download")).send();
    let limit = std::time::Duration::from_secs(10);
    let mut stalled = Vec::new();
    for _ in 0..12 {
        let mut response = start(&large).await.unwrap();
        tokio::time::timeout(limit, response.chunk()).await.expect("it starts").unwrap().unwrap();
        stalled.push(response);
    }
    let zip = tokio::time::timeout(limit, async { start(&small).await.unwrap().bytes().await.unwrap() }).await;
    assert!(zip.expect("the small folder downloads").windows(8).any(|w| w == b"note.txt"));

    // Read on, a large one is whole: every entry once, whatever its folder is called by then.
    admin.rename(&large, "Another name").await.unwrap();
    let mut rest = Vec::new();
    let mut response = stalled.pop().unwrap();
    while let Some(chunk) = response.chunk().await.unwrap() {
        rest.extend_from_slice(&chunk);
    }
    let entries: Vec<usize> =
        rest.windows(4).enumerate().filter(|(_, w)| *w == [b'P', b'K', 1, 2]).map(|(at, _)| at).collect();
    assert_eq!(entries.len(), 45_001);
    // After 46 bytes of header: the name, which here begins with a number of its own.
    let named = |at: usize| rest[at + 46..].split(|b| *b == b'/').nth(1).map(|name| &name[..6]);
    let numbers: std::collections::HashSet<_> = entries.into_iter().filter_map(named).collect();
    assert!(numbers.contains(&b"000001"[..]) && numbers.contains(&b"045000"[..]) && numbers.len() >= 45_000);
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
    let started_from = admin.info(&kept).await.unwrap().content_version;
    admin.replace(&kept, &text_file("kept.txt", "newer", None), Progress::new(0)).await.unwrap();
    assert_eq!(admin.info(&kept).await.unwrap().content_version, started_from + 1, "what the next save starts from");
    eventually("the replaced bytes leave the bucket", || async {
        let now = server.objects().await;
        now.len() == 1 && now != before
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_finds_a_word_anywhere_in_a_name() {
    let Some(server) = Server::start("search").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    for name in [
        "Quarterly financial report 2024.pdf",
        "Budget 2024 final version.xlsx",
        "Report card.pdf",
        "report",
        "reprot.txt",
        "100% done_now.txt",
        "100 days done now.txt",
    ] {
        admin.create_folder(name, None).await.unwrap();
    }
    let found = async |term: &str| -> Vec<String> {
        admin.search(term, 10).await.unwrap().into_iter().map(|f| f.name).collect()
    };
    let report = found("REPORT").await;
    assert_eq!(report[..3], ["report", "Report card.pdf", "Quarterly financial report 2024.pdf"], "best first");
    let mut year = found("2024").await;
    year.sort();
    assert_eq!(year, ["Budget 2024 final version.xlsx", "Quarterly financial report 2024.pdf"]);
    assert_eq!(found("% done_").await, ["100% done_now.txt"], "signs stand for themselves");
    assert!(found("ar").await.is_empty(), "one or two letters match from the start only");
}

#[tokio::test(flavor = "multi_thread")]
async fn recent_files_name_who_saved_last() {
    let Some((server, admin)) = Server::with_storage("recent_saver").await else { return };
    let file = put(&admin, "note.txt", "first", None).await.id;
    let (sam, _) = server.sub_user(&admin, "sam@example.test", &["files.edit"]).await;
    sam.replace(&file, &text_file("note.txt", "second", None), Progress::new(0)).await.unwrap();
    let recent = admin.recent(10).await.unwrap().remove(0);
    assert_eq!(recent.opened_by.map(|by| by.name).as_deref(), Some("sam"));
}

/// A folder's size comes out right when it moves together with something inside it.
#[tokio::test(flavor = "multi_thread")]
async fn moving_a_folder_and_what_is_in_it_counts_once() {
    let Some(server) = Server::start("move_totals").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let me = admin.profile().await.unwrap().id;
    // Which of the two rows comes first must not matter: by id, as stored, or as asked for.
    for n in 0..8 {
        let id = |start: char| format!("{start}{n:015}");
        let (outer, inner) = if n & 1 == 0 { (id('a'), id('b')) } else { (id('b'), id('a')) };
        let target = id('c');
        server
            .sql(&format!(
                "INSERT INTO files(id, name, type, user_id) VALUES('{outer}', 'outer {n}', 'folder', '{me}'), ('{target}', 'target {n}', 'folder', '{me}');
                 INSERT INTO files(id, name, type, size, parent_id, user_id) VALUES('{inner}', 'inner', 'file', 100, '{outer}', '{me}')"
            ))
            .await;
        let last = if n & 2 == 0 { &outer } else { &inner };
        server.sql(&format!("UPDATE files SET modified = NOW() WHERE id = '{last}'")).await;
        let ids = if n & 4 == 0 { [outer, inner] } else { [inner, outer] };
        admin.move_items(&ids, Some(&target)).await.unwrap();
        let totals: (i64, i32, i32) = sqlx::query_as(
            "SELECT aggregate_size, aggregate_file_count, aggregate_folder_count FROM files WHERE id = $1",
        )
        .bind(&target)
        .fetch_one(&server.state.pool)
        .await
        .unwrap();
        assert_eq!(totals, (100, 1, 1), "{n}");
    }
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

/// What comes back beside an item of the same name, whatever its case, is renamed. Two of the same
/// name keep it once. A large folder takes seconds, as the account's other changes wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_renames_what_would_clash() {
    let Some(server) = Server::start("restore_names").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let add = async |name: &str, parent: Option<&str>| admin.create_folder(name, parent).await.unwrap().id;
    let live = add("Live", None).await;
    let gone = add("Gone", None).await;
    let (top, inner) = (add("Notes", None).await, add("Notes", Some(&live)).await);
    let (one, two) = (add("Twice", Some(&gone)).await, add("Free", Some(&live)).await);
    for ids in [vec![top.clone(), inner.clone()], vec![one.clone(), two.clone()]] {
        admin.trash(&ids).await.unwrap();
    }
    admin.trash(std::slice::from_ref(&gone)).await.unwrap();
    let twin = add("twice", None).await;
    admin.trash(std::slice::from_ref(&twin)).await.unwrap();
    add("NOTES", None).await;
    add("notes", Some(&live)).await;

    let me = admin.profile().await.unwrap().id;
    // A folder that went with all it holds.
    server
        .sql(&format!(
            "INSERT INTO files(id, name, type, parent_id, user_id, deleted_at)
             SELECT 'many' || lpad(n::text, 12, '0'), 'Item ' || n, 'folder',
                    CASE WHEN n > 0 THEN 'many000000000000' END, '{me}', now()
               FROM generate_series(0, 12000) n"
        ))
        .await;
    let ids = [&top, &inner, &one, &two, &twin].map(String::from);
    admin.restore(&ids).await.unwrap();
    let renamed = |name: &str, id: &str| format!("{name} (restored-{id})");
    let (first, second) =
        if one < twin { ("Twice".into(), renamed("twice", &twin)) } else { (renamed("Twice", &one), "twice".into()) };
    let mut expected = vec!["Live".into(), "NOTES".into(), renamed("Notes", &top), first, second];
    let mut found = names(&admin, View::Folder(None)).await;
    expected.sort();
    found.sort();
    assert_eq!(found, expected);
    let mut found = names(&admin, View::Folder(Some(live))).await;
    found.sort();
    let mut expected = vec!["Free".into(), "notes".into(), renamed("Notes", &inner)];
    expected.sort();
    assert_eq!(found, expected);

    let started = std::time::Instant::now();
    let queued = admin.restore(&["many000000000000".into()]).await.unwrap();
    admin.wait_for_job(&queued.job_id.unwrap()).await.unwrap();
    assert_eq!(server.count("SELECT COUNT(*) FROM files WHERE id LIKE 'many%' AND deleted_at IS NULL").await, 12001);
    assert!(started.elapsed().as_secs() < 10, "it took {:?}", started.elapsed());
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

/// What the end of an archive says it holds.
fn entries(archive: &[u8]) -> usize {
    let end = &archive[archive.len() - 22..];
    usize::from(u16::from_le_bytes([end[10], end[11]]))
}

/// Files of one name from two folders, and two names Windows cannot tell apart, all extract.
#[tokio::test(flavor = "multi_thread")]
async fn a_zip_holds_no_name_twice() {
    let Some((_server, admin)) = Server::with_storage("zip_names").await else { return };
    let mut ids = Vec::new();
    for (folder, name) in [("One", "photo.txt"), ("Two", "photo.txt"), ("Three", "a?b.txt"), ("Four", "A_B.txt")] {
        let folder = admin.create_folder(folder, None).await.unwrap().id;
        ids.push(put(&admin, name, name, Some(&folder)).await.id);
    }
    // Two folders of one name become one, with everything from both.
    for parent in ["Five", "Six"] {
        let parent = admin.create_folder(parent, None).await.unwrap().id;
        let same = admin.create_folder("Same", Some(&parent)).await.unwrap().id;
        put(&admin, "v1.2", parent.as_str(), Some(&same)).await;
        ids.push(same);
    }
    let dest = std::env::temp_dir().join(format!("tma-it-{}.zip", ids[0]));
    admin.download_bulk_to(&ids, &dest, Progress::new(0)).await.unwrap();
    let archive = std::fs::read(&dest).unwrap();
    let _ = std::fs::remove_file(&dest);
    // Each name stands before its entry and in the list at the end.
    let count = |name: &str| archive.windows(name.len()).filter(|w| *w == name.as_bytes()).count();
    for name in ["photo.txt", "photo (1).txt", "Same/v1.2", "Same/v1 (1).2"] {
        assert_eq!(count(name), 2, "{name}");
    }
    assert_eq!(count("a_b.txt") + count("A_B.txt"), 2);
    assert_eq!(count("a_b (1).txt") + count("A_B (1).txt"), 2);
    assert_eq!(entries(&archive), 7);
}

/// A repeated file's number leads neither into a folder picked with it nor past what a disk can hold.
#[tokio::test(flavor = "multi_thread")]
async fn numbered_names_in_a_zip_can_be_extracted() {
    let Some((_server, admin)) = Server::with_storage("zip_numbers").await else { return };
    let long = format!("{}.txt", "x".repeat(251));
    let folder = admin.create_folder("memo (1)", None).await.unwrap().id;
    put(&admin, "leaf", "leaf", Some(&folder)).await;
    let mut ids = vec![folder];
    for parent in ["One", "Two"] {
        let parent = admin.create_folder(parent, None).await.unwrap().id;
        ids.push(put(&admin, "memo", "memo", Some(&parent)).await.id);
        ids.push(put(&admin, &long, "long", Some(&parent)).await.id);
    }
    let dest = std::env::temp_dir().join(format!("tma-it-{}.zip", ids[0]));
    admin.download_bulk_to(&ids, &dest, Progress::new(0)).await.unwrap();
    let archive = std::fs::read(&dest).unwrap();
    let _ = std::fs::remove_file(&dest);
    let count = |name: &str| archive.windows(name.len()).filter(|w| *w == name.as_bytes()).count();
    assert_eq!((count("memo (1)/"), count("memo (1)/leaf"), count("memo (2)")), (4, 2, 2));
    assert_eq!((count(&long), count(&format!("{} (1).txt", "x".repeat(247)))), (2, 2));
    assert_eq!(count(&"x".repeat(252)), 0);
}

/// A folder picked together with one inside it: its items are there twice, also where one read ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_zip_of_nested_picks_is_complete() {
    let Some((server, admin)) = Server::with_storage("zip_pages").await else { return };
    let outer = admin.create_folder("Outer", None).await.unwrap().id;
    let inner = admin.create_folder("Inner", Some(&outer)).await.unwrap().id;
    let me = admin.profile().await.unwrap().id;
    // The first id is there once, so the last of 20,000 read together is half of a pair.
    server
        .sql(&format!(
            "INSERT INTO files(id, name, type, parent_id, user_id)
             SELECT LPAD(n::text, 16, '0'), 'f' || n, 'folder', CASE WHEN n = 1 THEN '{outer}' ELSE '{inner}' END, '{me}'
               FROM generate_series(1, 10002) n"
        ))
        .await;
    let dest = std::env::temp_dir().join(format!("tma-it-{outer}.zip"));
    admin.download_bulk_to(&[outer, inner], &dest, Progress::new(0)).await.unwrap();
    let archive = std::fs::read(&dest).unwrap();
    let _ = std::fs::remove_file(&dest);
    assert_eq!(entries(&archive), 1 + 2 * 10_001 + 3);
}
