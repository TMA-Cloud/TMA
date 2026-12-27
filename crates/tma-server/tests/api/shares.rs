//! Public links as a visitor without an account sees them.

use reqwest::Method;
use serde_json::{Value, json};
use tma_client::Client;
use tma_core::api::SharedPage;

use crate::harness::{Server, eventually, plain_http, put};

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
    let linked = admin.link_parent_share(std::slice::from_ref(&moved)).await.unwrap();
    assert_eq!(linked.links[&moved], link);

    let headers = server.web(None, Method::GET, link.strip_prefix(&server.base).unwrap()).send().await.unwrap();
    assert!(headers.headers().contains_key("content-security-policy"));
    let audited = "SELECT COUNT(*) FROM audit_log WHERE action = 'share.access'";
    eventually("visits are audited", || async { server.count(audited).await > 0 }).await;
    assert_eq!(server.call(None, "POST", "/api/files/share/links", Value::Null).await.0, 401);
}
