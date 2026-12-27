//! Requests neither app sends: forms, ids and trees made to cost far more than they should.

use reqwest::Method;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use tma_client::{Client, Progress, UploadOptions, View};

use crate::harness::{Server, eventually, names, put, read, text_file};

/// Send `form` as an upload; the status and the answer's message.
async fn send(server: &Server, client: &Client, method: Method, path: &str, form: Form) -> (u16, String) {
    let answer = server.web(Some(client), method, path).multipart(form).send().await.unwrap();
    let status = answer.status().as_u16();
    let body: Value = answer.json().await.unwrap_or_default();
    (status, body["message"].as_str().unwrap_or_default().to_string())
}

fn file(name: &str, body: &str) -> Part {
    Part::text(body.to_string()).file_name(name.to_string())
}

/// Copy `ids` to the root and wait for the worker.
async fn copy(client: &Client, ids: &[String], into: Option<&str>) -> Result<(), tma_client::ApiError> {
    let job = client.copy_items(ids, into).await?.job_id.unwrap();
    client.wait_for_job(&job).await.map(|_| ())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_form_holds_only_so_much_text() {
    let Some((server, admin)) = Server::with_storage("form_text").await else { return };
    let bulk = "/api/files/upload/bulk";
    let long = Form::new().text("relativePaths", "x".repeat(2 * 1024 * 1024)).part("files", file("a.txt", "a"));
    assert_eq!(send(&server, &admin, Method::POST, bulk, long).await.0, 413, "one endless field");
    // Written out by hand: a `Form` of this many parts overflows the sender's stack.
    let part = "--b\r\nContent-Disposition: form-data; name=\"clientIds\"\r\n\r\n\r\n";
    let many = format!("{}--b--\r\n", part.repeat(30_000));
    let many = server.web(Some(&admin), Method::POST, bulk).body(many);
    let many = many.header("content-type", "multipart/form-data; boundary=b").send().await.unwrap();
    assert_eq!(many.status().as_u16(), 413, "endless fields");
    assert_eq!(server.count("SELECT COUNT(*) FROM files").await, 0);

    // What the API allows today still goes through: a folder of hundreds of files in one request.
    let mut folder = Form::new();
    for n in 0..300 {
        folder = folder
            .part("files", file(&format!("{n}.txt"), "x"))
            .text("relativePaths", format!("{}/{n}.txt", "deep/".repeat(20)))
            .text("clientIds", n.to_string())
            .text("lastModifiedTimes", "1700000000000");
    }
    assert_eq!(send(&server, &admin, Method::POST, bulk, folder).await, (200, String::new()));
    assert_eq!(admin.stats().await.unwrap().total_files, 300);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parts_name_counts_as_text() {
    let Some((server, admin)) = Server::with_storage("form_names").await else { return };
    let long = "x".repeat(100_000);
    for form in [Form::new().part("files", file(&long, "a")), Form::new().text(long.clone(), "a")] {
        let (status, body) = send(&server, &admin, Method::POST, "/api/files/upload/bulk", form).await;
        assert_eq!(status, 413, "{body}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_id_is_copied_once() {
    let Some((server, admin)) = Server::with_storage("repeated_ids").await else { return };
    let id = put(&admin, "note.txt", "note", None).await.id;
    copy(&admin, &vec![id.clone(); 500], None).await.unwrap();
    assert_eq!(names(&admin, View::Folder(None)).await.len(), 2, "the file and one copy");

    // An id no item can have, which used to break the audit row it was written to.
    for path in ["star", "delete", "copy", "move", "trash/restore", "trash/delete", "download/bulk", "share"] {
        let body = json!({ "ids": ["x".repeat(300)], "starred": true, "shared": true });
        assert_eq!(server.call(Some(&admin), "POST", &format!("/api/files/{path}"), body).await.0, 422, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_live_file_can_be_replaced() {
    let Some((server, admin)) = Server::with_storage("replace_target").await else { return };
    let folder = admin.create_folder("Folder", None).await.unwrap().id;
    let gone = put(&admin, "gone.txt", "gone", None).await.id;
    admin.trash(std::slice::from_ref(&gone)).await.unwrap();
    for id in [&folder, &gone] {
        let form = Form::new().part("file", file("new.txt", "new contents"));
        assert_eq!(send(&server, &admin, Method::POST, &format!("/api/files/{id}/replace"), form).await.0, 404);
    }
    assert_eq!(server.count("SELECT COUNT(*) FROM files WHERE type = 'folder' AND path IS NOT NULL").await, 0);
    eventually("only the trashed file is stored", || async { server.objects().await.len() == 1 }).await;
}

/// Over the limit, an upload is cut short: it never reaches the bucket, which would then need cleaning up.
#[tokio::test(flavor = "multi_thread")]
async fn bytes_over_the_limit_are_not_stored_first() {
    let Some((server, admin)) = Server::with_storage("quota_early").await else { return };
    let file = put(&admin, "kept.txt", &"k".repeat(600), None).await.id;
    let me = admin.profile().await.unwrap().id;
    admin.set_storage_limit(&me, Some(1000)).await.unwrap();
    let big = text_file("big.bin", &"x".repeat(3 * 1024 * 1024), None);
    admin.upload(&big, &UploadOptions::default(), Progress::new(0)).await.unwrap_err();
    let refused = admin.replace(&file, &big, Progress::new(0)).await.unwrap_err();
    assert_eq!((refused.status, refused.code.as_deref()), (413, Some("STORAGE_LIMIT_EXCEEDED")));
    let single = Form::new().part("file", self::file("big.bin", &"x".repeat(3 * 1024 * 1024)));
    assert_eq!(send(&server, &admin, Method::POST, "/api/files/upload", single).await.0, 413);
    let cleanups = "SELECT COUNT(*) FROM job_queue WHERE queue = 'object-cleanup'";
    // An object is in the bucket until its cleanup job, which stays on record, has run.
    assert_eq!(server.objects().await.len(), 1, "only the file kept is stored");
    assert_eq!(server.count(cleanups).await, 0, "nothing was stored that had to be deleted again");
    // A replacement counts by its difference, so it may still use the whole limit.
    admin.replace(&file, &text_file("kept.txt", &"n".repeat(1000), None), Progress::new(0)).await.unwrap();
    assert_eq!(read(&admin, &file).await.len(), 1000);
}

/// Empty files and folders cost no space, so their number is what stops a copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_holds_only_so_many_items() {
    let Some((server, admin)) = Server::with_storage("copy_size").await else { return };
    let folder = admin.create_folder("Many", None).await.unwrap().id;
    let me = admin.profile().await.unwrap().id;
    server
        .sql(&format!(
            "INSERT INTO files(id, name, type, parent_id, user_id)
             SELECT LPAD(n::text, 16, '0'), 'f' || n, 'folder', '{folder}', '{me}' FROM generate_series(1, 100000) n"
        ))
        .await;
    let refused = copy(&admin, &[folder], None).await.unwrap_err();
    assert_eq!(refused.status, 400, "{refused:?}");
    assert_eq!(server.count("SELECT COUNT(*) FROM files").await, 100_001);
}

/// Each level makes every walk over the tree longer, so there is a deepest one.
#[tokio::test(flavor = "multi_thread")]
async fn folders_nest_only_so_deep() {
    let Some((server, admin)) = Server::with_storage("depth").await else { return };
    let upload = |levels: usize| {
        let path = format!("{}leaf.txt", "d/".repeat(levels));
        let form = Form::new().part("files", file("leaf.txt", "leaf")).text("relativePaths", path);
        send(&server, &admin, Method::POST, "/api/files/upload/bulk", form)
    };
    assert_eq!(upload(100).await.0, 200, "deeper than any folder people keep");
    let (status, message) = upload(101).await;
    assert_eq!(status, 400);
    assert!(message.contains("100"), "says the limit: {message}");

    let deepest = |name: &str| {
        let sql = format!(
            "WITH RECURSIVE t(id, depth) AS (SELECT id, 1 FROM files WHERE parent_id IS NULL AND name = '{name}'
             UNION ALL SELECT f.id, t.depth + 1 FROM files f JOIN t ON f.parent_id = t.id WHERE f.type = 'folder')
             SELECT id FROM t ORDER BY depth DESC LIMIT 1"
        );
        let pool = server.state.pool.clone();
        async move { sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql)).fetch_one(&pool).await.unwrap() }
    };
    let bottom = deepest("d").await;
    assert_eq!(admin.create_folder("one more", Some(&bottom)).await.unwrap_err().status, 400);
    let pair = admin.create_folder("pair", None).await.unwrap().id;
    let inner = admin.create_folder("inner", Some(&pair)).await.unwrap().id;
    let ids = std::slice::from_ref(&pair);
    assert_eq!(admin.move_items(ids, Some(&bottom)).await.unwrap_err().status, 400);
    assert_eq!(copy(&admin, ids, Some(&bottom)).await.unwrap_err().status, 400);
    // Moved side by side, a folder and one that was inside it add a single level.
    let above = format!("SELECT parent_id FROM files WHERE id = '{bottom}'");
    let above: String = sqlx::query_scalar(sqlx::AssertSqlSafe(above)).fetch_one(&server.state.pool).await.unwrap();
    let both = [pair.clone(), inner];
    assert!(admin.move_items(&[pair], Some(&above)).await.is_err(), "together they are too deep");
    admin.move_items(&both, Some(&above)).await.unwrap();
    // A file is no level of its own.
    put(&admin, "beside.txt", "beside", Some(&bottom)).await;
}
