//! Public links as a visitor without an account sees them.

use reqwest::Method;
use serde_json::{Value, json};
use tma_client::{Client, Progress, UploadOptions, View};
use tma_core::api::SharedPage;
use tma_server::cache::keys;
use tma_server::jobs::queues;

use crate::harness::{ADMIN, Server, eventually, names, plain_http, put, text_file};

async fn share(owner: &Client, id: &str, expiry: Option<&str>) -> String {
    owner.share(&[id.to_string()], true, expiry).await.unwrap().links[id].clone()
}

async fn get(url: &str) -> (u16, String) {
    let answer = plain_http().get(url).send().await.unwrap();
    (answer.status().as_u16(), answer.text().await.unwrap_or_default())
}

async fn listing(url: &str) -> SharedPage {
    plain_http().get(url).header("accept", "application/json").send().await.unwrap().json().await.unwrap()
}

/// Open a link and leave it cached, as it is for a visitor who comes a while after the last change.
async fn visit(server: &Server, link: &str) -> String {
    let key = keys::share_by_token(link.rsplit('/').next().unwrap());
    let mut redis = server.state.cache.client().get_multiplexed_async_connection().await.unwrap();
    redis::cmd("DEL").arg(&key).exec_async(&mut redis).await.unwrap();
    let (status, page) = get(link).await;
    assert_eq!(status, 200);
    let cached: bool = redis::cmd("EXISTS").arg(&key).query_async(&mut redis).await.unwrap();
    assert!(cached);
    page
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_folder_shows_itself_and_nothing_else() {
    let Some((_server, admin)) = Server::with_storage("shared_folder").await else { return };
    let folder = admin.create_folder("Album <b>", None).await.unwrap().id;
    let inner = admin.create_folder("Inner", Some(&folder)).await.unwrap().id;
    let photo = put(&admin, "photo.txt", "a photo", Some(&folder)).await.id;
    let deep = put(&admin, "deep.txt", "deep down", Some(&inner)).await.id;
    let secret = put(&admin, "secret.txt", "secret", None).await.id;
    let private = admin.create_folder("Private", None).await.unwrap().id;
    let link = share(&admin, &folder, None).await;

    let (status, page) = get(&link).await;
    assert_eq!(status, 200);
    assert!(page.contains("photo.txt") && page.contains("Inner") && !page.contains("secret.txt"));
    assert!(page.contains("Album &lt;b&gt;") && !page.contains("Album <b>"), "names are shown as text");
    let names: Vec<String> = listing(&link).await.items.into_iter().map(|i| i.name).collect();
    assert_eq!(names, ["Inner", "photo.txt"], "folders first");
    let first = listing(&format!("{link}?limit=1")).await;
    let next = listing(&format!("{link}?limit=1&cursor={}", first.next_cursor.unwrap())).await;
    assert_eq!(next.items[0].name, "photo.txt");
    assert!(next.next_cursor.is_none());

    assert_eq!(get(&format!("{link}/file/{photo}")).await, (200, "a photo".into()));
    assert_eq!(get(&format!("{link}/file/{deep}")).await, (200, "deep down".into()));
    assert!(get(&format!("{link}/folder/{inner}")).await.1.contains("deep.txt"));
    for zip in [format!("{link}/zip"), format!("{link}/file/{inner}")] {
        let archive = plain_http().get(zip).send().await.unwrap().bytes().await.unwrap();
        assert!(archive.starts_with(b"PK") && archive.windows(8).any(|w| w == b"deep.txt"));
    }

    // The same account's other items, by id, through this link; one has a link of its own.
    share(&admin, &secret, None).await;
    for outside in [format!("file/{secret}"), format!("folder/{private}"), format!("file/{private}")] {
        assert_eq!(get(&format!("{link}/{outside}")).await.0, 404, "{outside}");
    }
    assert_eq!(get(&format!("{link}x")).await.0, 404);

    // What is trashed leaves the share.
    admin.trash(std::slice::from_ref(&photo)).await.unwrap();
    assert_eq!(get(&format!("{link}/file/{photo}")).await.0, 404);
    assert_eq!(listing(&link).await.items.len(), 1);
    admin.trash(std::slice::from_ref(&folder)).await.unwrap();
    assert_eq!(get(&link).await.0, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn links_expire_and_can_be_read_back() {
    let Some((server, admin)) = Server::with_storage("share_expiry").await else { return };
    let file = put(&admin, "note.txt", "note", None).await.id;
    let ids = std::slice::from_ref(&file);
    let days = || async {
        let left = admin.info(&file).await.unwrap().expires_at;
        left.map(|at| ((at - jiff::Timestamp::now()).as_hours() + 12) / 24)
    };
    let link = share(&admin, &file, None).await;
    assert_eq!(days().await, Some(7), "a week unless asked otherwise");
    assert_eq!(share(&admin, &file, Some("30d")).await, link, "the same link with a new date");
    assert_eq!(days().await, Some(30));
    share(&admin, &file, Some("never")).await;
    assert_eq!(days().await, None);
    assert_eq!(admin.share_links(ids).await.unwrap().links[&file], link);
    for bad in [json!({ "ids": ids, "expiry": "1d" }), json!({ "ids": ids, "shared": "maybe" }), json!({ "ids": [] })] {
        assert_eq!(server.call(Some(&admin), "POST", "/api/files/share", bad.clone()).await.0, 422, "{bad}");
    }

    // Shared afresh, so no earlier lookup of the link is cached.
    admin.share(ids, false, None).await.unwrap();
    assert!(admin.share_links(ids).await.unwrap().links.is_empty());
    let link = share(&admin, &file, Some("7d")).await;
    server.sql("UPDATE share_links SET expires_at = NOW() - INTERVAL '1 minute'").await;
    let (status, page) = get(&link).await;
    assert_eq!(status, 410);
    assert!(page.contains("expired"));
    assert_eq!(get(&format!("{link}/file/{file}")).await.0, 410);
}

/// What leaves a shared folder leaves its link, whichever way it goes; a link of its own stays.
#[tokio::test(flavor = "multi_thread")]
async fn items_taken_out_of_a_shared_folder_are_private_again() {
    let Some((server, admin)) = Server::with_storage("share_leaving").await else { return };
    let folder = admin.create_folder("Shared", None).await.unwrap().id;
    let private = admin.create_folder("Private", None).await.unwrap().id;
    let inner = admin.create_folder("Inner", Some(&folder)).await.unwrap().id;
    let deep = put(&admin, "deep.txt", "deep", Some(&inner)).await.id;
    let own = put(&admin, "own.txt", "own", Some(&folder)).await.id;
    let stays = put(&admin, "stays.txt", "stays", Some(&folder)).await.id;
    let gone = put(&admin, "gone.txt", "gone", Some(&folder)).await.id;
    let link = share(&admin, &folder, None).await;
    let own_link = share(&admin, &own, None).await;
    let through = |id: &str| {
        let url = format!("{link}/file/{id}");
        async move { get(&url).await.0 }
    };
    for id in [&deep, &own, &stays, &gone] {
        assert_eq!(through(id).await, 200);
    }

    // Within the share it stays in it.
    admin.move_items(std::slice::from_ref(&stays), Some(&inner)).await.unwrap();
    assert_eq!(through(&stays).await, 200);
    // One of these is inside the other, and both leave.
    admin.move_items(&[inner.clone(), deep.clone(), own.clone()], Some(&private)).await.unwrap();
    for id in [&deep, &own, &stays] {
        assert_eq!(through(id).await, 404);
    }
    assert_eq!(get(&own_link).await.0, 200);
    let late = put(&admin, "late.txt", "late", Some(&inner)).await.id;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(through(&late).await, 404, "nor does what is added to it afterwards");
    let shared = "SELECT COUNT(*) FROM files WHERE shared";
    assert_eq!(server.count(shared).await, 3, "the folder, the file still in it, and the one with its own link");

    // Restored to the root, because the shared folder it was in is in the trash.
    admin.trash(std::slice::from_ref(&gone)).await.unwrap();
    admin.trash(std::slice::from_ref(&folder)).await.unwrap();
    admin.restore(std::slice::from_ref(&gone)).await.unwrap();
    admin.restore(std::slice::from_ref(&folder)).await.unwrap();
    assert_eq!(get(&link).await.0, 200);
    assert_eq!(through(&gone).await, 404);

    // Items moved out before this was fixed are taken off the link by the upgrade.
    let token = link.rsplit('/').next().unwrap();
    server.sql(&format!("INSERT INTO share_link_files(share_id, file_id) VALUES('{token}', '{deep}')")).await;
    server.sql(&format!("UPDATE files SET shared = TRUE WHERE id = '{deep}'")).await;
    assert_eq!(through(&deep).await, 200);
    server.sql(include_str!("../../migrations/069_unshare_items_moved_out.sql")).await;
    assert_eq!(through(&deep).await, 404);
    assert_eq!(server.count(shared).await, 2);
    assert_eq!(get(&own_link).await.0, 200);
}

/// Links to things inside go with the folder: they would still show a name, and open again later.
#[tokio::test(flavor = "multi_thread")]
async fn unsharing_a_folder_ends_the_links_inside_it() {
    let Some((server, admin)) = Server::with_storage("share_inside").await else { return };
    let outer = admin.create_folder("Outer", None).await.unwrap().id;
    let folder = admin.create_folder("Folder", Some(&outer)).await.unwrap().id;
    let own = put(&admin, "own.txt", "own", Some(&folder)).await.id;
    let beside = put(&admin, "beside.txt", "beside", Some(&outer)).await.id;
    let outer_link = share(&admin, &outer, None).await;
    let own_link = share(&admin, &own, None).await;
    visit(&server, &own_link).await;
    assert_eq!(get(&outer_link).await.0, 200);

    admin.share(std::slice::from_ref(&folder), false, None).await.unwrap();
    assert_eq!(get(&own_link).await.0, 404);
    assert_eq!(get(&format!("{outer_link}/file/{own}")).await.0, 404);
    assert_eq!(get(&format!("{outer_link}/file/{beside}")).await.0, 200, "the folder around it stays shared");
    assert_eq!(server.count("SELECT COUNT(*) FROM files WHERE shared").await, 2);
    share(&admin, &folder, None).await;
    assert_eq!(get(&own_link).await.0, 404, "sharing it anew makes new links only");
}

/// The people who have a link's address keep it, so what was taken off it stays off when it is renewed.
#[tokio::test(flavor = "multi_thread")]
async fn sharing_again_changes_only_how_long_a_link_lasts() {
    let Some((server, admin)) = Server::with_storage("share_again").await else { return };
    let folder = admin.create_folder("Shared", None).await.unwrap().id;
    let sub = admin.create_folder("Sub", Some(&folder)).await.unwrap().id;
    let shown = put(&admin, "shown.txt", "shown", Some(&folder)).await.id;
    let off = put(&admin, "off.txt", "off", Some(&folder)).await.id;
    let nested = put(&admin, "nested.txt", "nested", Some(&sub)).await.id;
    let link = share(&admin, &folder, None).await;
    admin.share(&[off.clone(), sub.clone()], false, None).await.unwrap();
    server.sql("UPDATE share_links SET expires_at = NOW() - INTERVAL '1 minute'").await;
    let late = put(&admin, "late.txt", "late", Some(&folder)).await.id;
    let linked = format!("SELECT COUNT(*) FROM share_link_files WHERE file_id = '{late}'");
    eventually("an expired link takes in what is new", || async { server.count(&linked).await == 1 }).await;

    for expiry in ["7d", "30d"] {
        assert_eq!(share(&admin, &folder, Some(expiry)).await, link);
        for (id, status) in [(&shown, 200), (&late, 200), (&off, 404), (&sub, 404), (&nested, 404)] {
            assert_eq!(through(&link, id).await, status, "{id} after sharing for {expiry}");
        }
        assert_eq!(listing(&link).await.items.len(), 2);
    }
    let marked = server.count("SELECT COUNT(*) FROM files WHERE shared").await;
    assert_eq!(marked, 3, "the folder and the two files on its link, and no more");
}

/// The database knows nothing yet of an account that was filled a moment ago, and plans badly then.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_new_folder_is_shared_in_seconds() {
    let Some(server) = Server::start("share_large").await else { return };
    let admin = server.sign_up("Ada", ADMIN).await;
    let me = admin.profile().await.unwrap().id;
    server
        .sql(&format!(
            "INSERT INTO files(id, name, type, parent_id, user_id)
             SELECT 'many' || lpad(n::text, 12, '0'), 'Item ' || n, 'folder',
                    CASE WHEN n > 0 THEN 'many000000000000' END, '{me}'
               FROM generate_series(0, 20000) n"
        ))
        .await;
    let started = std::time::Instant::now();
    share(&admin, "many000000000000", None).await;
    assert!(started.elapsed().as_secs() < 10, "it took {:?}", started.elapsed());
    assert_eq!(server.count("SELECT COUNT(*) FROM share_link_files").await, 20001);
}

/// The status of an item opened through a folder's link.
async fn through(link: &str, id: &str) -> u16 {
    get(&format!("{link}/file/{id}")).await.0
}

/// A move joins only links that did not reach the item where it was; one that did may lack it on purpose.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_leaves_what_was_taken_off_a_link_off_it() {
    let Some((_server, admin)) = Server::with_storage("share_moving").await else { return };
    let shared = admin.create_folder("Shared", None).await.unwrap().id;
    let sub = admin.create_folder("Sub", Some(&shared)).await.unwrap().id;
    let other = admin.create_folder("Other", Some(&shared)).await.unwrap().id;
    let private = admin.create_folder("Private", None).await.unwrap().id;
    let inner = admin.create_folder("Inner", Some(&private)).await.unwrap().id;
    let kept = put(&admin, "kept.txt", "kept", Some(&sub)).await.id;
    let off = put(&admin, "off.txt", "off", Some(&sub)).await.id;
    let beside = put(&admin, "beside.txt", "beside", Some(&shared)).await.id;
    let nested = put(&admin, "nested.txt", "nested", Some(&inner)).await.id;
    let picked = put(&admin, "picked.txt", "picked", Some(&inner)).await.id;
    let link = share(&admin, &shared, None).await;
    let other_link = share(&admin, &other, None).await;
    admin.share(&[off.clone(), beside.clone()], false, None).await.unwrap();

    // Into the folder it is in, on its own and with others that come from elsewhere: a folder
    // that was private, and something picked inside it.
    admin.move_items(std::slice::from_ref(&beside), Some(&shared)).await.unwrap();
    admin.move_items(&[beside.clone(), inner.clone(), picked.clone()], Some(&shared)).await.unwrap();
    for id in [&inner, &nested, &picked] {
        eventually("what comes from outside is on the link", || async { through(&link, id).await == 200 }).await;
    }
    assert_eq!(through(&link, &beside).await, 404);

    // Deeper into the same shared folder, where a second link starts.
    admin.move_items(&[sub.clone(), beside.clone()], Some(&other)).await.unwrap();
    for id in [&kept, &off, &beside] {
        eventually("the link of the new folder has it", || async { through(&other_link, id).await == 200 }).await;
    }
    assert_eq!(through(&link, &kept).await, 200);
    assert_eq!(through(&link, &off).await, 404);
    assert_eq!(through(&link, &beside).await, 404);

    // Out of the shared folder and back in, it is new to the link.
    admin.move_items(std::slice::from_ref(&off), None).await.unwrap();
    assert_eq!(through(&other_link, &off).await, 404);
    admin.move_items(std::slice::from_ref(&off), Some(&shared)).await.unwrap();
    eventually("it is on the link again", || async { through(&link, &off).await == 200 }).await;
}

/// What was in the trash while its folder was shared joins that link when it comes back, and only
/// by way of its own folder: not past one that was taken off the link.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_goes_by_the_folder_an_item_is_in() {
    let Some((_server, admin)) = Server::with_storage("share_restoring").await else { return };
    let outer = admin.create_folder("Outer", None).await.unwrap().id;
    let inner = admin.create_folder("Inner", Some(&outer)).await.unwrap().id;
    let secret = put(&admin, "secret.txt", "secret", Some(&inner)).await.id;
    let early = put(&admin, "early.txt", "early", Some(&outer)).await.id;
    admin.trash(&[secret.clone(), early.clone()]).await.unwrap();
    let link = share(&admin, &outer, None).await;
    admin.share(std::slice::from_ref(&inner), false, None).await.unwrap();

    admin.trash(std::slice::from_ref(&inner)).await.unwrap();
    admin.restore(std::slice::from_ref(&inner)).await.unwrap();
    assert_eq!(through(&link, &secret).await, 404, "its folder was taken off the link");

    // The shared folder itself comes back, with a file that was in the trash before it.
    admin.trash(std::slice::from_ref(&outer)).await.unwrap();
    admin.restore(std::slice::from_ref(&outer)).await.unwrap();
    assert_eq!(through(&link, &early).await, 200, "it was only in the trash when the folder was shared");
    assert_eq!(through(&link, &secret).await, 404);
}

/// Before 4.0.8, unsharing a folder left the links of items inside it behind, without members.
#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_ends_only_links_that_were_unshared() {
    let Some((server, admin)) = Server::with_storage("share_leftovers").await else { return };
    let folder = admin.create_folder("Folder", None).await.unwrap().id;
    let own = put(&admin, "own.txt", "own", Some(&folder)).await.id;
    let sub = admin.create_folder("Sub", Some(&folder)).await.unwrap().id;
    let back = put(&admin, "back.txt", "back", Some(&sub)).await.id;
    let live = put(&admin, "live.txt", "live", None).await.id;
    let empty = admin.create_folder("Empty", None).await.unwrap().id;
    let trashed = put(&admin, "trashed.txt", "trashed", None).await.id;
    let expired = put(&admin, "expired.txt", "expired", None).await.id;
    let (own_link, sub_link) = (share(&admin, &own, None).await, share(&admin, &sub, None).await);
    let live_link = share(&admin, &live, None).await;
    let empty_link = share(&admin, &empty, Some("never")).await;
    let trashed_link = share(&admin, &trashed, None).await;
    let expired_link = share(&admin, &expired, None).await;
    admin.replace(&live, &text_file("live.txt", "newer", None), Progress::new(0)).await.unwrap();
    admin.trash(std::slice::from_ref(&trashed)).await.unwrap();
    server
        .sql(&format!("UPDATE share_links SET expires_at = NOW() - INTERVAL '1 day' WHERE file_id = '{expired}'"))
        .await;

    // What 4.0.7 did to the links inside; `back.txt` was elsewhere at the time.
    server.sql(&format!("DELETE FROM share_link_files WHERE file_id IN ('{own}', '{sub}')")).await;
    server.sql(&format!("UPDATE files SET shared = FALSE, shared_at = NULL WHERE id IN ('{own}', '{sub}')")).await;
    server.sql(include_str!("../../migrations/073_drop_memberless_links.sql")).await;

    assert_eq!(get(&own_link).await.0, 404);
    assert_eq!(get(&sub_link).await.0, 404);
    assert_eq!(server.count(&format!("SELECT COUNT(*) FROM files WHERE shared AND id = '{back}'")).await, 0);
    assert_ne!(share(&admin, &own, None).await, own_link, "sharing it anew makes a new link");
    assert_eq!(get(&own_link).await.0, 404);

    assert_eq!(get(&format!("{live_link}/file/{live}")).await, (200, "newer".into()));
    assert_eq!(get(&empty_link).await.0, 200);
    assert_eq!(get(&expired_link).await.0, 410);
    admin.restore(std::slice::from_ref(&trashed)).await.unwrap();
    assert_eq!(through(&trashed_link, &trashed).await, 200);
}

/// A link to a file shows the name and contents it has now, not those of the last visit.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_follows_the_item_it_opens() {
    let Some((server, admin)) = Server::with_storage("share_fresh").await else { return };
    let file = put(&admin, "before.txt", "x", None).await.id;
    let taken = admin.create_folder("Taken", None).await.unwrap().id;
    put(&admin, "after.txt", "other", Some(&taken)).await;
    let link = share(&admin, &file, None).await;
    let shows = |text: &'static str| {
        let (server, link) = (&server, link.clone());
        async move {
            let page = get(&link).await.1;
            assert!(page.contains(text), "{text} is not in {page}");
            visit(server, &link).await;
        }
    };
    shows("before.txt").await;
    admin.rename(&file, "after.txt").await.unwrap();
    shows("after.txt").await;
    admin.replace(&file, &text_file("after.txt", &"x".repeat(5000), None), Progress::new(0)).await.unwrap();
    shows("4.9 KB").await;
    admin.move_items(std::slice::from_ref(&file), Some(&taken)).await.unwrap();
    shows("after (1).txt").await;
}

/// Something put into a shared folder later is in the share, however it got there.
#[tokio::test(flavor = "multi_thread")]
async fn new_items_join_their_folders_share() {
    let Some((server, admin)) = Server::with_storage("share_joining").await else { return };
    let folder = admin.create_folder("Shared", None).await.unwrap().id;
    let moved = put(&admin, "moved.txt", "moved", None).await.id;
    let link = share(&admin, &folder, None).await;
    let shown = |count: usize| {
        let link = link.clone();
        async move { listing(&link).await.items.len() == count }
    };
    put(&admin, "uploaded.txt", "uploaded", Some(&folder)).await;
    eventually("the upload is shared", || shown(1)).await;
    admin.move_items(std::slice::from_ref(&moved), Some(&folder)).await.unwrap();
    eventually("the moved file is shared", || shown(2)).await;
    admin.create_folder("Sub", Some(&folder)).await.unwrap();
    eventually("the new folder is shared", || shown(3)).await;
    // A folder upload that starts elsewhere and merges into it.
    let merged = text_file("merged.txt", "merged", Some("Shared/New"));
    admin.upload(&merged, &UploadOptions::default(), Progress::new(0)).await.unwrap();
    eventually("the merged folder is shared", || shown(4)).await;
    // The folder of an upload that is refused stays, and what is put in it later is shared.
    let refused = text_file("refused.txt", "refused", Some(&format!("Shared/Left/{}", "x".repeat(300))));
    admin.upload(&refused, &UploadOptions::default(), Progress::new(0)).await.unwrap_err();
    eventually("the folder it made is shared", || shown(5)).await;
    // One that was in the trash while the folder was shared, restored by a request and by the worker.
    let other = admin.create_folder("Shared later", None).await.unwrap().id;
    let trashed = put(&admin, "trashed.txt", "trashed", Some(&other)).await.id;
    let queued = put(&admin, "queued.txt", "queued", Some(&other)).await.id;
    admin.trash(&[trashed.clone(), queued.clone()]).await.unwrap();
    let other_link = share(&admin, &other, None).await;
    admin.restore(std::slice::from_ref(&trashed)).await.unwrap();
    eventually("the restored file is shared", || async { listing(&other_link).await.items.len() == 1 }).await;
    let user = admin.profile().await.unwrap().id;
    let job = json!({ "task": "restore", "ids": [queued], "userId": user });
    server.state.jobs.send(queues::FILE_OPERATIONS, job, Some(&user), 0).await.unwrap();
    eventually("so is the one the worker restored", || async { listing(&other_link).await.items.len() == 2 }).await;
    // One taken off the link stays off it, also through the trash.
    admin.share(std::slice::from_ref(&trashed), false, None).await.unwrap();
    admin.trash(std::slice::from_ref(&trashed)).await.unwrap();
    admin.restore(std::slice::from_ref(&trashed)).await.unwrap();
    assert_eq!(names(&admin, View::Folder(Some(other.clone()))).await.len(), 2, "it is back in its folder");
    let public = format!("{}/file/{trashed}", other_link.strip_prefix(&server.base).unwrap());
    assert_eq!(server.web(None, Method::GET, &public).send().await.unwrap().status(), 404);
    assert_eq!(server.count(&format!("SELECT COUNT(*) FROM share_link_files WHERE file_id = '{trashed}'")).await, 0);
    let linked = admin.link_parent_share(std::slice::from_ref(&moved)).await.unwrap();
    assert_eq!(linked.links[&moved], link);

    let headers = server.web(None, Method::GET, link.strip_prefix(&server.base).unwrap()).send().await.unwrap();
    assert!(headers.headers().contains_key("content-security-policy"));
    let audited = "SELECT COUNT(*) FROM audit_log WHERE action = 'share.access'";
    eventually("visits are audited", || async { server.count(audited).await > 0 }).await;
    assert_eq!(server.call(None, "POST", "/api/files/share/links", Value::Null).await.0, 401);
}
