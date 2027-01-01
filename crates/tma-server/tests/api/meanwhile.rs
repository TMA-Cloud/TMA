//! Work that takes a while, and what others change before it is done.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::Method;
use tma_client::{Progress, UploadOptions, View};
use tma_server::crypto::{Keyring, generate_key};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::harness::{Server, eventually, names, put, text_file};

/// Text that does not compress, so that a download of it cannot wait in some buffer.
fn noise(bytes: usize) -> String {
    let mut state = 1u64;
    let next = |_| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        char::from(b' ' + ((state >> 33) % 95) as u8)
    };
    (0..bytes).map(next).collect()
}

/// A ZIP holds each file as it is when its turn comes, and leaves out what is gone by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_zip_follows_changes_made_during_the_download() {
    let Some((server, admin)) = Server::with_storage("zip_changes").await else { return };
    let folder = admin.create_folder("Trip", None).await.unwrap().id;
    put(&admin, "a large.bin", &noise(24 * 1024 * 1024), Some(&folder)).await;
    let saved = put(&admin, "b saved.txt", "before", Some(&folder)).await.id;
    let deleted = put(&admin, "c deleted.txt", "deleted", Some(&folder)).await.id;
    let private = put(&admin, "d private.txt", "private", Some(&folder)).await.id;
    put(&admin, "e last.txt", "the last one", Some(&folder)).await;
    let link = admin.share(std::slice::from_ref(&folder), true, None).await.unwrap().links[&folder].clone();
    let shared = format!("{}/zip", link.strip_prefix(&server.base).unwrap());

    // Neither is read past its start until everything below has happened.
    let own = server.web(Some(&admin), Method::GET, &format!("/api/files/{folder}/download")).send().await.unwrap();
    let public = server.web(None, Method::GET, &shared).send().await.unwrap();
    let before = server.objects().await.len();
    admin.replace(&saved, &text_file("b saved.txt", "after!", None), Progress::new(0)).await.unwrap();
    admin.trash(std::slice::from_ref(&deleted)).await.unwrap();
    let gone = admin.delete_forever(std::slice::from_ref(&deleted)).await.unwrap();
    admin.wait_for_job(&gone.job_id.unwrap()).await.unwrap();
    admin.share(std::slice::from_ref(&private), false, None).await.unwrap();
    eventually("the old objects are gone", || async { server.objects().await.len() == before - 1 }).await;

    let has = |archive: &[u8], text: &str| archive.windows(text.len()).any(|w| w == text.as_bytes());
    let crc = |text: &str| crc32fast::hash(text.as_bytes()).to_le_bytes();
    for (response, holds_private) in [(own, true), (public, false)] {
        let archive = response.bytes().await.expect("the archive is whole");
        assert!(archive[archive.len() - 22..].starts_with(b"PK\x05\x06"));
        for name in ["a large.bin", "b saved.txt", "e last.txt"] {
            assert!(has(&archive, name), "{name}");
        }
        assert!(archive.windows(4).any(|w| w == crc("after!")), "the contents saved meanwhile");
        assert!(!has(&archive, "c deleted.txt"));
        assert_eq!(has(&archive, "d private.txt"), holds_private);
    }
}

/// The names of copies are picked when they appear, not before their contents were copied.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_makes_way_for_an_item_made_meanwhile() {
    let Some((server, admin)) = Server::with_storage("copy_names").await else { return };
    let me = admin.profile().await.unwrap().id;
    let file = put(&admin, "note.txt", "a note", None).await.id;
    // Holds the copy where it reserves its space, after everything it looks at first.
    let mut held = server.state.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM users FOR NO KEY UPDATE").execute(&mut *held).await.unwrap();
    let queued = admin.copy_items(std::slice::from_ref(&file), None).await.unwrap();
    server.blocked(1).await;
    sqlx::query(
        "INSERT INTO files(id, name, type, size, user_id) VALUES('meanwhile0000000', 'note (1).txt', 'file', 0, $1)",
    )
    .bind(&me)
    .execute(&mut *held)
    .await
    .unwrap();
    held.commit().await.unwrap();
    admin.wait_for_job(&queued.job_id.unwrap()).await.unwrap();
    let mut all = names(&admin, View::Folder(None)).await;
    all.sort();
    assert_eq!(all, ["note (1).txt", "note (2).txt", "note.txt"]);
}

/// A file saved while its key is rewrapped keeps the key of what was saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_rotation_leaves_a_file_saved_meanwhile_alone() {
    let Some((server, admin)) = Server::with_storage("rewrap_race").await else { return };
    let file = put(&admin, "note.txt", "before", None).await.id;
    put(&admin, "other.txt", "other", None).await;
    let keyring = Keyring::from_text(&format!("{}\n2:{}", server.keys, generate_key()), true).unwrap();

    // The save was given its key under the old version, and is about to commit.
    let saved = server.state.keyring.new_dek().unwrap().wrapped;
    let mut held = server.state.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM files WHERE id = $1 FOR UPDATE").bind(&file).execute(&mut *held).await.unwrap();
    let rewrap = tma_server::services::keys::rewrap_to_primary(&server.state.pool, &keyring);
    let save = async {
        server.blocked(1).await;
        sqlx::query("UPDATE files SET dek_wrapped = $2 WHERE id = $1")
            .bind(&file)
            .bind(&saved)
            .execute(&mut *held)
            .await
            .unwrap();
        held.commit().await.unwrap();
    };
    let (report, ()) = tokio::join!(rewrap, save);
    assert_eq!(report.unwrap().rewrapped, 1, "the other file; this one is left for the next run");
    let kept: Vec<u8> = sqlx::query_scalar("SELECT dek_wrapped FROM files WHERE id = $1")
        .bind(&file)
        .fetch_one(&server.state.pool)
        .await
        .unwrap();
    assert_eq!(kept, saved);
    let again = tma_server::services::keys::rewrap_to_primary(&server.state.pool, &keyring).await.unwrap();
    assert_eq!(again.rewrapped, 1);
}

/// The object store seen through a wire that can stop bringing its answers.
async fn wire_to(store: String, cut: Arc<AtomicBool>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let (store, cut) = (TcpStream::connect(&store).await.unwrap(), cut.clone());
            let ((mut from_client, mut to_client), (mut from_store, mut to_store)) =
                (client.into_split(), store.into_split());
            tokio::spawn(async move { tokio::io::copy(&mut from_client, &mut to_store).await });
            tokio::spawn(async move {
                let mut buffer = [0; 8192];
                while let Ok(n @ 1..) = from_store.read(&mut buffer).await {
                    if cut.load(Ordering::SeqCst) || to_client.write_all(&buffer[..n]).await.is_err() {
                        // Kept open, so the server goes on waiting.
                        std::future::pending::<()>().await;
                    }
                }
            });
        }
    });
    address
}

/// Whoever hangs up while the store is taking their file in leaves nothing behind there.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_cut_off_while_it_lands_is_cleaned_up() {
    let Some((server, admin)) = Server::with_storage("cut_off").await else { return };
    let cut = Arc::new(AtomicBool::new(false));
    let store = server.services.endpoint.trim_start_matches("http://").trim_end_matches('/').to_string();
    let mut storage = server.storage_input();
    storage.endpoint = Some(wire_to(store, cut.clone()).await);
    admin.save_storage_config(&storage).await.unwrap();
    put(&admin, "kept.txt", "kept", None).await;
    let kept = server.objects().await;

    cut.store(true, Ordering::SeqCst);
    let sending = tokio::spawn({
        let admin = admin.clone();
        async move {
            let file = text_file("lost.txt", "nobody waits for this", None);
            admin.upload(&file, &UploadOptions::default(), Progress::new(0)).await
        }
    });
    eventually("it is stored", || async { server.objects().await.len() == 2 }).await;
    sending.abort();
    let lost = server.objects().await.difference(&kept).next().unwrap().clone();
    let queued = format!(
        "SELECT COUNT(*) FROM job_queue WHERE queue = 'object-cleanup' AND data->'keys' = '[\"{lost}\"]' AND start_after > NOW()"
    );
    eventually("its cleanup is queued", || async { server.count(&queued).await == 1 }).await;
    cut.store(false, Ordering::SeqCst);
    server.sql("UPDATE job_queue SET start_after = NOW() WHERE queue = 'object-cleanup'").await;
    server.sql("SELECT pg_notify('tma_jobs', 'object-cleanup')").await;
    eventually("it is gone", || async { server.objects().await == kept }).await;
}
