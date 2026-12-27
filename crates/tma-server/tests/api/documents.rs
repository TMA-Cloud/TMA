//! ONLYOFFICE: who may open a document, the link the desktop app opens, and
//! what the document server may fetch and save.

use reqwest::Method;
use serde_json::{Value, json};
use tma_client::{Client, Progress, View};
use tma_server::auth::jwt;
use tma_server::services::onlyoffice::{ForceSave, force_save};

use crate::harness::{Server, eventually, names, plain_http, put, read, self_signed_stub, stub, text_file};

const SECRET: &str = "document-server-secret";

/// What the document server sends when a session changes state.
async fn callback(server: &Server, secret: &str, payload: Value) -> (u16, Value) {
    let token = jwt::sign_value(secret, &payload).unwrap();
    let url = format!("{}/api/onlyoffice/callback", server.base);
    let answer = plain_http().post(url).json(&json!({ "token": token })).send().await.unwrap();
    (answer.status().as_u16(), answer.json().await.unwrap())
}

fn key_of(session: &Value) -> String {
    session["config"]["document"]["key"].as_str().unwrap().to_string()
}

async fn connect(server: &Server, admin: &Client) -> String {
    let documents = stub(vec![("/edited", "the edited text".into()), ("/huge", "x".repeat(5000))]).await;
    admin.save_onlyoffice_config(&documents, Some(SECRET)).await.unwrap();
    assert!(admin.onlyoffice_configured().await.unwrap());
    let shown = server.call(Some(admin), "GET", "/api/user/onlyoffice-config", Value::Null).await.1;
    assert_eq!(shown, json!({ "jwtSecretSet": true, "url": documents }), "the secret is never sent back");
    documents
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_a_document_and_saving_it() {
    let Some((server, admin)) = Server::with_storage("documents").await else { return };
    let file = put(&admin, "letter.csv", "the first text", None).await.id;
    assert_eq!(admin.document_editor(&file, "dark").await.unwrap_err().status, 424, "not set up yet");
    assert_eq!(admin.onlyoffice_ticket(&file, "dark").await.unwrap_err().status, 424);
    let documents = connect(&server, &admin).await;

    let session = admin.document_editor(&file, "dark").await.unwrap();
    assert_eq!(session["onlyofficeJsUrl"], format!("{documents}/web-apps/apps/api/documents/api.js"));
    let config = &session["config"];
    assert_eq!(config["editorConfig"]["mode"], "edit");
    assert_eq!(config["editorConfig"]["customization"]["uiTheme"], "theme-dark");
    assert_eq!(config["editorConfig"]["user"]["name"], "Ada Admin");
    assert_eq!(jwt::verify_value(SECRET, session["token"].as_str().unwrap(), false).unwrap(), *config);

    // The document server reads the file with the link's own token, and only that file.
    let source = config["document"]["url"].as_str().unwrap();
    assert_eq!(reqwest::get(source).await.unwrap().text().await.unwrap(), "the first text");
    let (path, token) = source.split_once('?').unwrap();
    assert_eq!(reqwest::get(path).await.unwrap().status().as_u16(), 401);
    let other = put(&admin, "other.csv", "other", None).await.id;
    let swapped = format!("{}/api/onlyoffice/file/{other}?{token}", server.base);
    assert_eq!(reqwest::get(swapped).await.unwrap().status().as_u16(), 401);

    // One editor at a time: a second session, and a save from a desktop app, wait.
    let second = admin.document_editor(&file, "light").await.unwrap();
    assert_eq!(second["config"]["editorConfig"]["mode"], "view");
    let saving = server.count("SELECT COUNT(*) FROM job_schedules WHERE name LIKE 'onlyoffice:%'").await;
    assert_eq!(saving, 1, "only the editing session is saved every few minutes");
    let over = admin.replace(&file, &text_file("letter.csv", "over it", None), Progress::new(0)).await;
    assert!(over.unwrap_err().is_conflict());

    let key = key_of(&session);
    let saved = |status: i64, url: String| json!({ "status": status, "key": key, "url": url });
    let edited = format!("{documents}/edited");
    assert_eq!(callback(&server, "wrong-secret", saved(2, edited.clone())).await.0, 401);
    let unsigned = plain_http().post(format!("{}/api/onlyoffice/callback", server.base));
    let unsigned = unsigned.json(&saved(2, edited.clone())).send().await.unwrap();
    assert_eq!(unsigned.status().as_u16(), 401);
    assert_eq!(read(&admin, &file).await, "the first text", "only the document server can save");
    // A save may not be used to fetch something else from inside the network.
    let inside = server.services.endpoint.replace("127.0.0.1", "localhost");
    assert_eq!(callback(&server, SECRET, saved(6, inside)).await.1, json!({ "error": 1 }));
    assert_eq!(read(&admin, &file).await, "the first text");

    assert_eq!(callback(&server, SECRET, saved(6, edited.clone())).await, (200, json!({ "error": 0 })));
    assert_eq!(read(&admin, &file).await, "the edited text");
    assert!(!admin.lock(&file).await.unwrap().acquired, "a forced save leaves the session open");
    // The document server keeps its copy when told the save failed, and drops it otherwise.
    let missing = format!("{documents}/missing");
    assert_eq!(callback(&server, SECRET, saved(2, missing)).await, (200, json!({ "error": 1 })));
    assert_eq!(read(&admin, &file).await, "the edited text");
    assert!(!admin.lock(&file).await.unwrap().acquired, "nobody edits the older version meanwhile");
    let failures = "SELECT COUNT(*) FROM audit_log WHERE action = 'document.save' AND status = 'failure'";
    eventually("failed saves are audited", || async { server.count(failures).await == 2 }).await;
    assert_eq!(callback(&server, SECRET, saved(2, edited)).await, (200, json!({ "error": 0 })));
    assert!(admin.lock(&file).await.unwrap().acquired, "closing frees the file");
    admin.unlock(&file).await.unwrap();

    // Over the storage limit the document server is told to keep its copy.
    let me = admin.profile().await.unwrap().id;
    admin.set_storage_limit(&me, Some(1000)).await.unwrap();
    assert_eq!(callback(&server, SECRET, saved(6, format!("{documents}/huge"))).await, (200, json!({ "error": 1 })));
    assert_eq!(read(&admin, &file).await, "the edited text");
}

/// A session that lost its hold (the server was away, say) may still bring its edits: they are
/// kept, but never over what someone else saved or is editing since.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_save_never_replaces_a_newer_one() {
    let Some((server, admin)) = Server::with_storage("late_save").await else { return };
    let documents = connect(&server, &admin).await;
    let edited = format!("{documents}/edited");
    let folder = admin.create_folder("Letters", None).await.unwrap().id;
    let file = put(&admin, "letter.csv", "the first text", Some(&folder)).await.id;
    let save = async |key: &str, status: i64| {
        callback(&server, SECRET, json!({ "status": status, "key": key, "url": edited })).await.1["error"].clone()
    };
    let copies = async || {
        let items = names(&admin, View::Folder(Some(folder.clone()))).await;
        items.iter().filter(|n| n.starts_with("letter (conflicted copy ") && n.ends_with(").csv")).count()
    };
    let lose_hold = "UPDATE file_locks SET expires_at = NOW()";

    let first = key_of(&admin.document_editor(&file, "light").await.unwrap());
    assert_eq!(save(&first, 6).await, 0);
    server.sql(lose_hold).await;
    assert_eq!(save(&first, 6).await, 0, "nobody else has changed it since its own save");

    let theirs = text_file("letter.csv", "theirs", None);
    admin.replace(&file, &theirs, Progress::new(0)).await.unwrap();
    assert_eq!(save(&first, 6).await, 1, "still open, so its edits are not lost");
    assert_eq!((read(&admin, &file).await.as_str(), copies().await), ("theirs", 0));

    // Someone else has it open now, with nothing saved yet.
    let second = key_of(&admin.document_editor(&file, "light").await.unwrap());
    assert_eq!(save(&first, 2).await, 0);
    assert_eq!((read(&admin, &file).await.as_str(), copies().await), ("theirs", 1));
    assert!(!admin.lock(&file).await.unwrap().acquired, "the other session goes on");
    assert_eq!(save(&second, 2).await, 0);
    assert_eq!((read(&admin, &file).await.as_str(), copies().await), ("the edited text", 1));

    // Opened before the update that has the key name the version: only its hold vouches for it.
    let now = key_of(&admin.document_editor(&file, "light").await.unwrap());
    let old = now.rsplit_once('.').unwrap().0;
    server.sql(&format!("UPDATE file_locks SET device_id = replace(device_id, '{now}', '{old}')")).await;
    assert_eq!(save(old, 6).await, 0, "still held");
    server.sql(lose_hold).await;
    assert_eq!(save(old, 6).await, 0, "the last save was its own");
    admin.replace(&file, &theirs, Progress::new(0)).await.unwrap();
    assert_eq!(save(old, 6).await, 1);
    assert_eq!(save(old, 2).await, 0);
    assert_eq!((read(&admin, &file).await.as_str(), copies().await), ("theirs", 2));
}

/// The document server fetches what is there now, so the session has to start from that.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_replaced_while_it_opens_is_saved_over() {
    let Some((server, admin)) = Server::with_storage("opened_late").await else { return };
    let documents = connect(&server, &admin).await;
    let file = put(&admin, "letter.csv", "the first text", None).await.id;
    let mut held = server.state.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE file_locks IN SHARE ROW EXCLUSIVE MODE").execute(&mut *held).await.unwrap();
    let replaced = async {
        server.blocked(1).await;
        server.sql("UPDATE files SET content_version = content_version + 1").await;
        held.commit().await.unwrap();
    };
    let (session, ()) = tokio::join!(admin.document_editor(&file, "light"), replaced);
    let save = json!({ "status": 2, "key": key_of(&session.unwrap()), "url": format!("{documents}/edited") });
    assert_eq!(callback(&server, SECRET, save).await.1, json!({ "error": 0 }));
    assert_eq!(read(&admin, &file).await, "the edited text");
    assert!(admin.lock(&file).await.unwrap().acquired, "closing frees it");
}

/// Rather no editor than one that starts from what is no longer there.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_document_that_cannot_be_held_anew_is_not_opened() {
    let Some((server, admin)) = Server::with_storage("not_opened").await else { return };
    connect(&server, &admin).await;
    let file = put(&admin, "letter.csv", "the first text", None).await.id;
    server
        .sql(
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'no'; END $$;
             CREATE TRIGGER refuse BEFORE UPDATE ON file_locks FOR EACH ROW EXECUTE FUNCTION refuse()",
        )
        .await;
    let mut held = server.state.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE file_locks IN SHARE ROW EXCLUSIVE MODE").execute(&mut *held).await.unwrap();
    let replaced = async {
        server.blocked(1).await;
        server.sql("UPDATE files SET content_version = content_version + 1").await;
        held.commit().await.unwrap();
    };
    let (session, ()) = tokio::join!(admin.document_editor(&file, "light"), replaced);
    assert_eq!(session.unwrap_err().status, 500);
    assert!(admin.lock(&file).await.unwrap().acquired, "nor is it held");
}

/// The folder may be deleted while the copy is made: the copy goes with it, but is not lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_save_is_kept_while_its_folder_is_deleted() {
    let Some((server, admin)) = Server::with_storage("deleted_folder").await else { return };
    let documents = connect(&server, &admin).await;
    let folder = admin.create_folder("Letters", None).await.unwrap().id;
    let file = put(&admin, "letter.csv", "the first text", Some(&folder)).await.id;
    let key = key_of(&admin.document_editor(&file, "light").await.unwrap());
    server.sql("UPDATE files SET content_version = content_version + 1").await;
    let mut held = server.state.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM users FOR NO KEY UPDATE").execute(&mut *held).await.unwrap();
    let deleted = async {
        server.blocked(1).await;
        let ids = [folder.clone()];
        let ((), gone) = tokio::join!(
            async {
                server.blocked(2).await;
                held.commit().await.unwrap();
            },
            admin.trash(&ids),
        );
        gone.unwrap();
    };
    let save = json!({ "status": 2, "key": key, "url": format!("{documents}/edited") });
    let (answer, ()) = tokio::join!(callback(&server, SECRET, save), deleted);
    assert_eq!(answer.1, json!({ "error": 0 }));
    let copies = "SELECT COUNT(*) FROM files WHERE name LIKE 'letter (conflicted copy %'";
    assert_eq!(server.count(copies).await, 1);
}

/// A conflicted copy goes beside its document, also when that was moved during the save.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_save_follows_a_moved_document() {
    let Some((server, admin)) = Server::with_storage("moved_document").await else { return };
    let documents = connect(&server, &admin).await;
    let folder = admin.create_folder("Letters", None).await.unwrap().id;
    let file = put(&admin, "letter.csv", "the first text", None).await.id;
    let key = key_of(&admin.document_editor(&file, "light").await.unwrap());
    server.sql("UPDATE files SET content_version = content_version + 1").await;
    let mut held = server.state.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM users FOR NO KEY UPDATE").execute(&mut *held).await.unwrap();
    let moved = async {
        server.blocked(1).await;
        let to = sqlx::query("UPDATE files SET parent_id = $1 WHERE id = $2").bind(&folder).bind(&file);
        to.execute(&mut *held).await.unwrap();
        held.commit().await.unwrap();
    };
    let save = json!({ "status": 2, "key": key, "url": format!("{documents}/edited") });
    let (answer, ()) = tokio::join!(callback(&server, SECRET, save), moved);
    assert_eq!(answer.1, json!({ "error": 0 }));
    assert_eq!(names(&admin, View::Folder(Some(folder.clone()))).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_documents_follows_permissions() {
    let Some((server, admin)) = Server::with_storage("document_rights").await else { return };
    connect(&server, &admin).await;
    let file = put(&admin, "sheet.csv", "a,b", None).await.id;
    let (reader, _) = server.sub_user(&admin, "reader@example.test", &["files.download"]).await;
    let (looker, _) = server.sub_user(&admin, "looker@example.test", &["files.edit"]).await;
    let bob = server.another_owner(&admin).await;

    let session = reader.document_editor(&file, "light").await.unwrap();
    assert_eq!(session["config"]["editorConfig"]["mode"], "view", "reading does not include editing");
    assert_eq!(looker.document_editor(&file, "light").await.unwrap_err().status, 403);
    assert_eq!(looker.onlyoffice_ticket(&file, "light").await.unwrap_err().status, 403);
    let page =
        |client: &Client| server.web(Some(client), Method::GET, &format!("/api/onlyoffice/viewer/{file}")).send();
    assert_eq!(page(&looker).await.unwrap().status().as_u16(), 403);
    assert_eq!(bob.document_editor(&file, "light").await.unwrap_err().status, 404);
    assert_eq!(bob.onlyoffice_ticket(&file, "light").await.unwrap_err().status, 404);
    assert_eq!(page(&bob).await.unwrap().status().as_u16(), 404);

    let viewer = page(&admin).await.unwrap();
    let policy = viewer.headers()["content-security-policy"].to_str().unwrap().to_string();
    let html = viewer.text().await.unwrap();
    let nonce = html.split("nonce=\"").nth(1).unwrap().split('"').next().unwrap();
    assert!(policy.contains(&format!("'nonce-{nonce}'")), "or the browser blocks the page's own script");

    // The desktop app's link opens in a browser that is not signed in, for this file alone.
    let link = reader.onlyoffice_ticket(&file, "dark").await.unwrap();
    let opened = reqwest::get(&link).await.unwrap();
    assert_eq!(opened.status().as_u16(), 200);
    let html = opened.text().await.unwrap();
    assert!(html.contains("sheet.csv") && html.contains("\"mode\":\"view\""), "with the reader's rights");
    let other = put(&admin, "other.csv", "c,d", None).await.id;
    for bad in [link.replace(&file, &other), link.replace("ticket=", "ticket=x")] {
        assert_eq!(reqwest::get(bad).await.unwrap().status().as_u16(), 401);
    }
    // A sign-in token is not a ticket.
    let token = admin.session_token().unwrap();
    let forged = format!("{}/api/onlyoffice/open/{file}?ticket={token}", server.base);
    assert_eq!(reqwest::get(forged).await.unwrap().status().as_u16(), 401);

    let picture = put(&admin, "picture.png", "not a document", None).await.id;
    assert_eq!(admin.document_editor(&picture, "light").await.unwrap_err().status, 400);
    for path in [format!("/api/onlyoffice/file/{file}"), "/api/onlyoffice/callback".into()] {
        let preflight = server.web(None, Method::OPTIONS, &path).send().await.unwrap();
        assert_eq!(preflight.headers()["access-control-allow-origin"], "*", "{path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_self_signed_document_server_needs_the_setting() {
    let Some((strict, admin)) = Server::with_storage("self_signed").await else { return };
    let file = put(&admin, "letter.csv", "the first text", None).await.id;
    let documents =
        self_signed_stub(vec![("/command", r#"{"error":0}"#.into()), ("/edited", "the edited text".into())]).await;
    admin.save_onlyoffice_config(&documents, Some(SECRET)).await.unwrap();
    let key = key_of(&admin.document_editor(&file, "light").await.unwrap());
    let saved = json!({ "status": 6, "key": key, "url": format!("{documents}/edited") });

    assert!(force_save(&strict.state, &key).await.is_err());
    assert_eq!(callback(&strict, SECRET, saved.clone()).await.1, json!({ "error": 1 }));
    assert_eq!(read(&admin, &file).await, "the first text");

    let lenient = strict.accepting_self_signed().await;
    assert!(matches!(force_save(&lenient.state, &key).await, Ok(ForceSave::Saved)));
    assert_eq!(callback(&lenient, SECRET, saved).await.1, json!({ "error": 0 }));
    assert_eq!(read(&admin, &file).await, "the edited text");
}
