//! What the worker cleans up by itself, orphan review, and the audit log.

use serde_json::{Value, json};
use tma_client::{ListQuery, View};
use tma_server::jobs::{Job, queues};
use tma_server::models::files::{ops, trash};
use tma_server::models::shares;

use crate::harness::{ADMIN, Server, eventually, names, put, read};

/// Run one scheduled task now and return what it did.
async fn run_task(server: &Server, task: &str) -> Value {
    let id = server.state.jobs.send(queues::MAINTENANCE, json!({ "task": task }), None, 0).await.unwrap();
    for _ in 0..100 {
        let job = server.state.jobs.get(queues::MAINTENANCE, id).await.unwrap().unwrap();
        match job.state.as_str() {
            "completed" => return job.output.unwrap_or_default(),
            "failed" => panic!("{task} failed: {:?}", job.error),
            _ => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
    let job = server.state.jobs.get(queues::MAINTENANCE, id).await.unwrap().unwrap();
    panic!("{task} never finished: {} {:?}", job.state, job.error);
}

/// A job whose wake-up was lost with the worker's connection runs once that is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_wake_up_does_not_delay_jobs() {
    let Some((server, _)) = Server::with_storage("lost_wake_up").await else { return };
    run_task(&server, "cleanup-audit-log").await;
    let pause = || tokio::time::sleep(std::time::Duration::from_millis(500));
    pause().await;
    // Written without the NOTIFY that `send` adds, as if it had gone unheard.
    let unheard = r#"(gen_random_uuid(), 'background-maintenance', '{"task":"cleanup-audit-log"}', 'unheard')"#;
    server.sql(&format!("INSERT INTO job_queue(id, queue, data, singleton_key) VALUES {unheard}")).await;
    pause().await;
    let done = "SELECT COUNT(*) FROM job_queue WHERE singleton_key = 'unheard' AND state = 'completed'";
    assert_eq!(server.count(done).await, 0, "the idle worker does not know of it");
    let listening = "FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'LISTEN%'";
    assert_eq!(server.sql(&format!("SELECT pg_terminate_backend(pid) {listening}")).await, 1);
    eventually("the job runs", || async { server.count(done).await == 1 }).await;
}

/// A worker that was killed says nothing more: its job runs again within minutes, and the
/// space it had set aside is not counted twice. A job still being worked on is left alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_dead_workers_copy_runs_again() {
    let Some((server, admin)) = Server::with_storage("dead_worker").await else { return };
    let bob = server.another_owner(&admin).await;
    let me = bob.profile().await.unwrap().id;
    let file = put(&bob, "big.txt", &"x".repeat(400), None).await.id;
    admin.set_storage_limit(&me, Some(1000)).await.unwrap();
    let job = |id: &str, seen: &str| {
        let data = json!({ "task": "copy", "userId": me, "ids": [file], "parentId": null });
        format!(
            "INSERT INTO job_queue(id, queue, data, state, singleton_key, expire_seconds, started_at, heartbeat_at) VALUES
               ('{id}', 'account-file-operations', '{data}', 'active', '{id}', 21600, NOW() - INTERVAL '1 hour', NOW() - INTERVAL '{seen}')"
        )
    };
    let (dead, alive) = ("00000000-0000-0000-0000-00000000dead", "00000000-0000-0000-0000-0000000a11fe");
    server.sql(&job(dead, "3 minutes")).await;
    server.sql(&job(alive, "30 seconds")).await;
    let hold = "INSERT INTO storage_reservations(id, user_id, bytes, purpose, expires_at) VALUES";
    server.sql(&format!("{hold} ('{dead}', '{me}', 400, 'file-copy', NOW() + INTERVAL '23 hours')")).await;

    let job = |id: &str| Job {
        id: id.parse().unwrap(),
        queue: queues::FILE_OPERATIONS.into(),
        data: Value::Null,
        retry_count: 0,
    };
    server.state.jobs.expire_stale().await.unwrap();
    assert!(server.state.jobs.beat(&job(alive)).await.unwrap());
    assert!(!server.state.jobs.beat(&job(dead)).await.unwrap(), "a worker that wakes up finds it is no longer its own");
    let active = "SELECT COUNT(*) FROM job_queue WHERE state = 'active' AND id =";
    assert_eq!(server.count(&format!("{active} '{alive}'")).await, 1);
    assert_eq!(server.count(&format!("{active} '{dead}'")).await, 0);
    // Not waiting out the pause before a retry.
    server.sql(&format!("UPDATE job_queue SET start_after = NOW() WHERE id = '{dead}'")).await;
    server.sql("SELECT pg_notify('tma_jobs', 'account-file-operations')").await;
    let ended = format!("SELECT COUNT(*) FROM job_queue WHERE id = '{dead}' AND completed_at IS NOT NULL");
    eventually("the copy ends", || async { server.count(&ended).await == 1 }).await;
    assert_eq!(names(&bob, View::Folder(None)).await.len(), 2, "copied, not refused for its own reservation");
    assert_eq!(server.count("SELECT SUM(storage_reserved)::bigint FROM users").await, 0);
}

/// Each task removes what is past its time and nothing younger.
#[tokio::test(flavor = "multi_thread")]
async fn scheduled_tasks_remove_only_what_is_old() {
    let Some((server, admin)) = Server::with_storage("housekeeping").await else { return };
    let old = put(&admin, "old.txt", "old", None).await.id;
    let recent = put(&admin, "recent.txt", "recent", None).await.id;
    let expired = put(&admin, "expired.txt", "expired", None).await.id;
    let shared = put(&admin, "shared.txt", "shared", None).await.id;
    admin.trash(&[old.clone(), recent.clone()]).await.unwrap();
    server.sql(&format!("UPDATE files SET deleted_at = NOW() - INTERVAL '16 days' WHERE id = '{old}'")).await;
    server.sql(&format!("UPDATE files SET deleted_at = NOW() - INTERVAL '14 days' WHERE id = '{recent}'")).await;
    assert_eq!(run_task(&server, "cleanup-expired-trash").await["files"], 1);
    assert_eq!(names(&admin, View::Trash).await, ["recent.txt"]);
    eventually("its bytes leave the bucket", || async { server.objects().await.len() == 3 }).await;

    admin.share(&[expired.clone(), shared.clone()], true, None).await.unwrap();
    let past = "UPDATE share_links SET expires_at = NOW() - INTERVAL '1 hour' WHERE file_id";
    server.sql(&format!("{past} = '{expired}'")).await;
    assert_eq!(run_task(&server, "cleanup-expired-share-links").await["deleted"], 1);
    assert_eq!(names(&admin, View::Shared).await, ["shared.txt"]);

    let idle = server.sign_in(ADMIN).await;
    let idle_id = idle.sessions(false).await.unwrap().sessions.into_iter().find(|s| s.is_current).unwrap().id;
    server.sql(&format!("UPDATE sessions SET last_activity = NOW() - INTERVAL '31 days' WHERE id = '{idle_id}'")).await;
    assert_eq!(run_task(&server, "cleanup-old-sessions").await["deleted"], 1);
    admin.profile().await.unwrap();

    admin.session_heartbeat().await.unwrap();
    assert_eq!(run_task(&server, "cleanup-client-heartbeats").await["deleted"], 0);
    server.sql("UPDATE client_heartbeats SET last_seen_at = NOW() - INTERVAL '11 minutes'").await;
    assert_eq!(run_task(&server, "cleanup-client-heartbeats").await["deleted"], 1);

    eventually("the audit log is written", || async { server.count("SELECT COUNT(*) FROM audit_log").await > 0 }).await;
    let insert = "INSERT INTO audit_log(request_id, action, status, created_at) VALUES";
    server.sql(&format!("{insert} ('old', 'test', 'success', NOW() - INTERVAL '31 days')")).await;
    server.sql(&format!("{insert} ('new', 'test', 'success', NOW() - INTERVAL '29 days')")).await;
    assert_eq!(run_task(&server, "cleanup-audit-log").await["deleted"], 1);
    assert_eq!(server.count("SELECT COUNT(*) FROM audit_log WHERE request_id = 'new'").await, 1);

    assert_eq!(run_task(&server, "reconcile-folder-aggregates").await["corrected"], 0);
    for task in [
        "cleanup-file-operation-results",
        "cleanup-bulk-import-manifests",
        "cleanup-file-changes",
        "cleanup-storage-reservations",
    ] {
        run_task(&server, task).await;
    }
    assert_eq!(read(&admin, &shared).await, "shared");
}

/// An orphan is reported and deleted only when it is old, unreferenced and picked.
#[tokio::test(flavor = "multi_thread")]
async fn orphans_are_found_and_deleted_on_request() {
    let Some((server, admin)) = Server::with_storage("orphans").await else { return };
    let lost = put(&admin, "lost.txt", "lost", None).await.id;
    let fine = put(&admin, "fine.txt", "fine", None).await.id;
    let (s3, bucket) = (server.s3(), server.services.bucket.clone());
    let path: String = sqlx::query_scalar("SELECT path FROM files WHERE id = $1")
        .bind(&lost)
        .fetch_one(&server.state.pool)
        .await
        .unwrap();
    s3.delete_object().bucket(&bucket).key(&path).send().await.unwrap();
    s3.put_object().bucket(&bucket).key("stray.bin").body(b"stray".to_vec().into()).send().await.unwrap();
    server.sql("UPDATE files SET created_at = NOW() - INTERVAL '2 days'").await;

    let report = admin.scan_orphans(None).await.unwrap();
    assert_eq!(report.grace_minutes, 1440);
    let missing: Vec<&str> = report.database_orphans.items.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(missing, [lost.as_str()]);
    assert!(report.storage_orphans.items.is_empty(), "the stray object may be an upload still going");
    assert_eq!(report.totals.skipped_too_recent, 1);

    let fine_path = server.objects().await.into_iter().find(|k| k != "stray.bin").unwrap();
    let keys = ["stray.bin".to_string(), fine_path.clone()];
    let outcome = admin.delete_orphans(&keys, &[lost, fine.clone()], 60).await.unwrap();
    assert_eq!(outcome.storage.deleted, 0, "one too recent, one in use: {outcome:?}");
    assert_eq!(outcome.database.deleted, 1, "only the row whose bytes are gone: {outcome:?}");
    assert!(server.objects().await.contains(&fine_path));
    assert_eq!(names(&admin, View::Folder(None)).await, ["fine.txt"]);
    assert_eq!(read(&admin, &fine).await, "fine");

    assert_eq!(server.call(Some(&admin), "GET", "/api/user/orphans?graceMinutes=59", Value::Null).await.0, 422);
    assert_eq!(server.call(Some(&admin), "POST", "/api/user/orphans/delete", json!({})).await.0, 400);
}

/// Who did what, including what was refused, with no secrets in it.
#[tokio::test(flavor = "multi_thread")]
async fn actions_are_audited() {
    let Some((server, admin)) = Server::with_storage("audit").await else { return };
    let (sam, created) = server.sub_user(&admin, "sam@example.test", &["files.download"]).await;
    let file = put(&admin, "a.txt", "a", None).await.id;
    read(&sam, &file).await;
    sam.create_folder("No", None).await.unwrap_err();
    server.client().login(ADMIN, "a-wrong-password", None).await.unwrap_err();
    let row = |action: &'static str, status: &'static str, user: Option<String>| {
        let sql =
            "SELECT COUNT(*) FROM audit_log WHERE action = $1 AND status = $2 AND user_id IS NOT DISTINCT FROM $3";
        let query = sqlx::query_scalar::<_, i64>(sql).bind(action).bind(status).bind(user);
        async { query.fetch_one(&server.state.pool).await.unwrap() == 1 }
    };
    let me = admin.profile().await.unwrap().id;
    eventually("the upload", || row("file.upload.bulk", "success", Some(me.clone()))).await;
    eventually("the sub-user's download", || row("file.download", "success", Some(created.id.clone()))).await;
    eventually("the refusal", || row("account.permission_denied", "failure", Some(created.id.clone()))).await;
    eventually("the failed sign-in", || row("auth.login.failure", "failure", None)).await;
    let leaks = "SELECT COUNT(*) FROM audit_log WHERE audit_log::text LIKE '%a-wrong-password%'";
    assert_eq!(server.count(leaks).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn work_that_cannot_be_queued_may_be_sent_again() {
    let Some((server, admin)) = Server::with_storage("queue_down").await else { return };
    let kept = put(&admin, "kept.txt", "kept", None).await.id;
    let trashed = put(&admin, "trashed.txt", "trashed", None).await.id;
    admin.trash(std::slice::from_ref(&trashed)).await.unwrap();
    // A tree this large is moved to the trash by the worker.
    let large = admin.create_folder("Large", None).await.unwrap().id;
    server
        .sql(&format!(
            "INSERT INTO files (id, name, type, user_id, parent_id)
             SELECT 'large' || n, 'large' || n, 'folder', user_id, id FROM files, generate_series(1, 1000) n
              WHERE id = '{large}'"
        ))
        .await;
    server.sql("ALTER TABLE job_queue ADD CONSTRAINT queue_down CHECK (false) NOT VALID").await;

    let requests = [
        ("POST", "/api/files/copy", json!({ "ids": [kept] })),
        ("POST", "/api/files/delete", json!({ "ids": [large] })),
        ("POST", "/api/files/trash/delete", json!({ "ids": [trashed] })),
        ("POST", "/api/files/trash/empty", json!({})),
        ("GET", "/api/user/orphans", Value::Null),
        ("POST", "/api/user/orphans/delete", json!({ "fileIds": [kept] })),
    ];
    for (method, path, body) in requests {
        let (status, answer) = server.call(Some(&admin), method, path, body).await;
        assert_eq!((status, answer["error"].as_str()), (503, Some("JOB_NOT_QUEUED")), "{path}: {answer}");
    }
    server.sql("ALTER TABLE job_queue DROP CONSTRAINT queue_down").await;
    admin.copy_items(std::slice::from_ref(&kept), None).await.unwrap();
}

/// A frozen worker wakes up after another has taken its copy over and finished it. What it
/// does then must not touch the finished copy, nor the job.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_taken_over_twice_keeps_its_bytes() {
    let Some((server, admin)) = Server::with_storage("two_attempts").await else { return };
    let me = admin.profile().await.unwrap().id;
    let file = put(&admin, "note.txt", "a note", None).await.id;
    let state = &server.state;
    let id = uuid::Uuid::new_v4();
    let attempt =
        |n: i32| ops::copy_items(&state.pool, &state.storage, std::slice::from_ref(&file), None, &me, Some((id, n)));
    let copy = attempt(1).await.unwrap().remove(0);
    // Both looked for a finished copy before there was one.
    server.sql("DELETE FROM file_operation_results").await;
    assert!(attempt(0).await.is_err());
    assert_eq!(read(&admin, &copy).await, "a note");

    server
        .sql(&format!(
            "INSERT INTO job_queue(id, queue, data, state, started_at, heartbeat_at, retry_count)
               VALUES ('{id}', 'account-file-operations', '{{}}', 'active', NOW(), NOW(), 1)"
        ))
        .await;
    let job = |retry_count| Job { id, queue: queues::FILE_OPERATIONS.into(), data: Value::Null, retry_count };
    state.jobs.fail(&job(0), "woke up late", None).await.unwrap();
    state.jobs.complete(&job(0), None).await.unwrap();
    let active = format!("SELECT COUNT(*) FROM job_queue WHERE id = '{id}' AND state = 'active' AND retry_count = 1");
    assert_eq!(server.count(&active).await, 1);
}

/// A folder goes once it is empty, so a tree takes several passes; all of them are today's.
#[tokio::test(flavor = "multi_thread")]
async fn expired_folders_go_with_everything_in_them() {
    let Some((server, admin)) = Server::with_storage("expired_tree").await else { return };
    let mut folder = None;
    for level in 0..4 {
        folder = Some(admin.create_folder(&format!("Level {level}"), folder.as_deref()).await.unwrap().id);
    }
    put(&admin, "deep.txt", "deep", folder.as_deref()).await;
    let top = admin.list(&View::Folder(None), &ListQuery::default()).await.unwrap().files.remove(0).id;
    admin.trash(&[top]).await.unwrap();
    server.sql("UPDATE files SET deleted_at = NOW() - INTERVAL '16 days'").await;
    let done = run_task(&server, "cleanup-expired-trash").await;
    assert_eq!(done, json!({ "files": 1, "folders": 4, "hasMore": false }));
    assert_eq!(server.count("SELECT COUNT(*) FROM files").await, 0);
}

/// Every write waits for its account before it holds anything else, or two could wait for each other.
#[tokio::test(flavor = "multi_thread")]
async fn writes_lock_the_account_first() {
    let Some((server, admin)) = Server::with_storage("lock_order").await else { return };
    let me = admin.profile().await.unwrap().id;
    let folder = admin.create_folder("Shared", None).await.unwrap().id;
    let old = put(&admin, "old.txt", "old", None).await.id;
    admin.share(std::slice::from_ref(&folder), true, Some("7d")).await.unwrap();
    admin.trash(std::slice::from_ref(&old)).await.unwrap();
    let past = "NOW() - INTERVAL '20 days'";
    server.sql(&format!("UPDATE files SET deleted_at = {past} WHERE id = '{old}'")).await;
    server.sql(&format!("UPDATE share_links SET expires_at = {past}")).await;

    let pool = &server.state.pool;
    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM users FOR NO KEY UPDATE").execute(&mut *held).await.unwrap();
    let roots = [folder];
    let writes = async {
        tokio::join!(
            async { shares::unshare_roots(pool, &roots, &me).await.map(drop) },
            async { trash::cleanup_expired(pool).await.map(drop) },
            async { shares::cleanup_expired(pool, &server.state.cache).await.map(drop) },
        )
    };
    let check = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let mut free = Vec::new();
        for table in ["files", "share_links", "share_link_files"] {
            let mut tx = pool.begin().await.unwrap();
            let locked = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT 1 FROM {table} FOR UPDATE NOWAIT")));
            free.push((table, locked.execute(&mut *tx).await.is_ok()));
        }
        held.rollback().await.unwrap();
        free
    };
    let (done, free) = tokio::join!(writes, check);
    assert!(done.0.is_ok() && done.1.is_ok() && done.2.is_ok(), "{done:?}");
    assert_eq!(free, [("files", true), ("share_links", true), ("share_link_files", true)]);
    assert_eq!(server.count("SELECT COUNT(*) FROM share_links").await, 0);
    assert_eq!(server.count(&format!("SELECT COUNT(*) FROM files WHERE id = '{old}'")).await, 0);
}

/// An item that is not in the trash keeps every folder above it, and nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn emptying_the_trash_goes_around_a_live_item() {
    let Some((server, admin)) = Server::with_storage("live_in_trash").await else { return };
    let outer = admin.create_folder("Outer", None).await.unwrap().id;
    let inner = admin.create_folder("Inner", Some(&outer)).await.unwrap().id;
    put(&admin, "old.txt", "old", Some(&outer)).await;
    let live = put(&admin, "live.txt", "live", Some(&inner)).await.id;
    admin.trash(std::slice::from_ref(&outer)).await.unwrap();
    server.sql(&format!("UPDATE files SET deleted_at = NULL WHERE id = '{live}'")).await;
    let me = admin.profile().await.unwrap().id;
    assert_eq!(trash::delete_forever(&server.state.pool, &[], &me, true).await.unwrap(), 1, "only old.txt goes");
    assert_eq!(server.count("SELECT COUNT(*) FROM files").await, 3);
    assert_eq!(read(&admin, &live).await, "live");
}

/// The worker says it is alive just as its job is about to be taken from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_heard_of_in_time_keeps_its_job() {
    let Some(server) = Server::start("late_beat").await else { return };
    // Two minutes of silence are up a moment after its row is held.
    server
        .sql(
            "INSERT INTO job_queue(id, queue, data, state, started_at, heartbeat_at) VALUES
               ('00000000-0000-0000-0000-00000000beef', 'nobody-works-this', '{}', 'active',
                NOW(), NOW() - INTERVAL '118 seconds')",
        )
        .await;
    let mut beat = server.state.pool.begin().await.unwrap();
    sqlx::query("UPDATE job_queue SET heartbeat_at = NOW() WHERE state = 'active'").execute(&mut *beat).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let heard = async {
        server.blocked(1).await;
        beat.commit().await.unwrap();
    };
    let (expired, ()) = tokio::join!(server.state.jobs.expire_stale(), heard);
    assert_eq!(expired.unwrap(), 0);
    assert_eq!(server.count("SELECT COUNT(*) FROM job_queue WHERE state = 'active' AND retry_count = 0").await, 1);
}

/// A save cut off right after its commit asks for its object to go; with the queue out of
/// reach that happens at once, and must see the row like the worker does.
#[tokio::test(flavor = "multi_thread")]
async fn a_cleanup_without_the_queue_spares_objects_in_use() {
    let Some((server, admin)) = Server::with_storage("cleanup_inline").await else { return };
    let kept = put(&admin, "kept.txt", "kept", None).await.id;
    let used = server.objects().await;
    assert_eq!(used.len(), 1);
    server.s3().put_object().bucket(&server.services.bucket).key("nobodys").send().await.unwrap();
    server.sql("ALTER TABLE job_queue RENAME TO job_queue_away").await;
    let keys = server.objects().await.into_iter().collect();
    tma_server::services::cleanup::enqueue_object_cleanup(&server.state, keys, "test", 0).await;
    server.sql("ALTER TABLE job_queue_away RENAME TO job_queue").await;
    assert_eq!(server.objects().await, used, "only the object nothing points at went");
    assert_eq!(read(&admin, &kept).await, "kept");
}
