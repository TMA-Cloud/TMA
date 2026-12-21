//! The admin commands, run as the real program against a server's data.

use std::path::Path;
use std::process::{Command, Output};

use tma_client::View;

use crate::harness::{ADMIN, Server, names, put, read};

fn tma_server(server: &Server, key_file: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tma-server"))
        .args(args)
        // Away from the checkout, whose .env would otherwise be read.
        .current_dir(key_file.parent().unwrap())
        .env_remove("FILE_ENCRYPTION_KEY")
        .env("FILE_ENCRYPTION_KEY_FILE", key_file)
        .env("DATABASE_URL", &server.services.database)
        .env("REDIS_URL", &server.services.redis)
        .env("JWT_SECRET", "integration-test-secret")
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    let both = [output.stdout.as_slice(), output.stderr.as_slice()].concat();
    String::from_utf8_lossy(&both).into_owned()
}

fn folder(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("tma-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// After a rotation old files open with the new key, and with the new key alone.
#[tokio::test(flavor = "multi_thread")]
async fn rotating_the_master_key_keeps_every_file() {
    let Some((mut server, admin)) = Server::with_storage("rotate").await else { return };
    let file = put(&admin, "before.txt", "written before", None).await.id;
    let dir = folder("rotate");
    let keys = dir.join("keys");
    std::fs::write(&keys, &server.keys).unwrap();

    let added = tma_server(&server, &keys, &["rotate", "key"]);
    assert!(added.status.success(), "{}", text(&added));
    let status = text(&tma_server(&server, &keys, &["rotate", "status"]));
    assert!(status.contains("1 file key(s) still use an older version"), "{status}");
    let rewrapped = tma_server(&server, &keys, &["rotate", "rewrap"]);
    assert!(rewrapped.status.success(), "{}", text(&rewrapped));
    assert!(text(&tma_server(&server, &keys, &["rotate", "status"])).contains("All keys are current"));

    let both = std::fs::read_to_string(&keys).unwrap();
    server.keys = both.lines().find(|l| l.starts_with("2:")).expect("a second key").to_string();
    let again = server.restarted().await;
    let admin = again.sign_in(ADMIN).await;
    assert_eq!(read(&admin, &file).await, "written before");
    put(&admin, "after.txt", "written after", None).await;

    std::fs::write(&keys, format!("2:{}", tma_server::crypto::generate_key())).unwrap();
    let wrong = tma_server(&server, &keys, &["rotate", "status"]);
    assert!(!wrong.status.success(), "a key that is not this server's is refused");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn importing_a_folder_from_disk() {
    let Some((server, admin)) = Server::with_storage("import").await else { return };
    let dir = folder("import");
    let keys = dir.join("keys");
    std::fs::write(&keys, &server.keys).unwrap();
    let source = dir.join("source");
    std::fs::create_dir_all(source.join("Year/Month")).unwrap();
    std::fs::write(source.join("top.txt"), "top").unwrap();
    std::fs::write(source.join("Year/Month/deep.txt"), "deep").unwrap();
    let source = source.to_str().unwrap();
    let import = |email: &str, extra: &[&str]| {
        tma_server(&server, &keys, &[&["import", "--source-dir", source, "--user-email", email], extra].concat())
    };

    let dry = import(ADMIN, &["--dry-run"]);
    assert!(text(&dry).contains("2 folders and 2 files"), "{}", text(&dry));
    assert!(!import("nobody@example.test", &[]).status.success());
    let me = admin.profile().await.unwrap().id;
    admin.set_storage_limit(&me, Some(5)).await.unwrap();
    let refused = import(ADMIN, &[]);
    assert!(!refused.status.success() && text(&refused).contains("storage limit"), "{}", text(&refused));
    assert!(names(&admin, View::Folder(None)).await.is_empty(), "nothing yet");
    admin.set_storage_limit(&me, None).await.unwrap();

    let done = import(ADMIN, &[]);
    assert!(done.status.success(), "{}", text(&done));
    let deep = admin.search("deep", 10).await.unwrap().remove(0);
    assert_eq!(admin.info(&deep.id).await.unwrap().location_path, ["Year", "Month"]);
    assert_eq!(read(&admin, &deep.id).await, "deep");
    assert_eq!(admin.storage_usage().await.unwrap().used, 7);
    let _ = std::fs::remove_dir_all(&dir);
}
