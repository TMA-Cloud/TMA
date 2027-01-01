use std::sync::atomic::Ordering;

use nfsserve::nfs::nfs_fh3;
use nfsserve::vfs::NFSFileSystem;

use super::gate::{Verdict, judge};
use super::service::CloudNfs;
use super::*;
use crate::backend::Backend;
use crate::backend::ClientBackend;
use crate::core::tests::{setup, tempdir};
use crate::ids::ROOT_ID;

/// Another account on this computer can reach the server's port, but gets nothing from it.
#[test]
fn only_our_own_mount_gets_a_handle() {
    let staging = std::env::temp_dir().join(format!("tma-nfs-test-{}", uuid::Uuid::new_v4().simple()));
    let backend = ClientBackend::new(tma_client::Client::new("http://127.0.0.1:1").unwrap());
    let core = Arc::new(Core::new(Arc::new(backend), staging.clone(), false).unwrap());
    let (fs, other) = (CloudNfs(Arc::new(Inner::new(core.clone(), 1, 1))), CloudNfs(Arc::new(Inner::new(core, 1, 1))));
    let ask = |path: &[u8]| tma_client::rt::block_on(fs.path_to_id(path)).ok();
    let handle = fs.id_to_fh(ROOT_ID);
    assert_eq!(fs.fh_to_id(&handle).ok(), Some(ROOT_ID));
    assert!(other.fh_to_id(&handle).is_err());
    for guess in [vec![], vec![0; 16], vec![0; 40], handle.data[..32].to_vec()] {
        assert!(fs.fh_to_id(&nfs_fh3 { data: guess }).is_err());
    }
    let export = fs.0.export.clone().into_bytes();
    assert_eq!(ask(b"/"), None);
    assert_eq!(ask(&export), Some(ROOT_ID));
    assert_eq!(ask(&export), None, "only one mount gets it");
    let _ = std::fs::remove_dir_all(staging);
}

/// Whoever got the root handle before our own mount failed sees nothing with it, on any connection.
#[test]
fn a_drive_that_is_not_mounted_opens_nothing() {
    let (mock, core, dir) = setup();
    std::fs::write(dir.0.join("source"), b"secret").unwrap();
    mock.upload(None, "there.txt", &dir.0.join("source")).unwrap();
    let fs = CloudNfs(Arc::new(Inner::new(Arc::new(core), 1, 1)));
    let name = |n: &str| filename3::from(n.as_bytes());
    let refused = || {
        tma_client::rt::block_on(async {
            assert!(fs.getattr(ROOT_ID).await.is_ok(), "a mount asks for it");
            [
                fs.lookup(ROOT_ID, &name("there.txt")).await.err(),
                fs.readdir(ROOT_ID, 0, 10).await.err(),
                fs.create(ROOT_ID, &name("made.txt"), sattr3::default()).await.err(),
                fs.mkdir(ROOT_ID, &name("made")).await.err(),
            ]
            .iter()
            .all(|err| matches!(err, Some(nfsstat3::NFS3ERR_JUKEBOX)))
        })
    };
    assert!(refused());
    assert_eq!(mock.list(None).unwrap().len(), 1);
    fs.0.mounted.store(true, Ordering::Release);
    assert!(!refused(), "our own mount works");
}

#[test]
fn only_the_owner_may_ask() {
    let words = |w: &[u32]| w.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>();
    // xid, call, RPC 2, NFS 3, the procedure; then who asks, from a computer called "mac".
    let ask = |procedure, flavor, uid| {
        let name = u32::from_be_bytes(*b"mac\0");
        judge(&words(&[7, 0, 2, 100_003, 3, procedure, flavor, 24, 1, 3, name, uid, 20, 0, 0, 0]), 501)
    };
    let refused =
        |attributes: usize| Verdict::Refuse(words(&[&[7, 1, 0, 0, 0, 0, 13][..], &vec![0; attributes]].concat()));
    assert_eq!(ask(6, 1, 501), Verdict::Pass);
    assert_eq!(ask(6, 1, 0), Verdict::Pass, "root");
    assert_eq!(ask(6, 1, 502), refused(1), "a read by another account");
    assert_eq!(ask(14, 1, 502), refused(4), "a rename, which names two folders before and after");
    assert_eq!(ask(6, 0, 501), refused(1), "an account nobody vouches for");
    assert_eq!(ask(0, 0, 0), Verdict::Pass, "a ping");
    assert_eq!(judge(&[0; 10], 501), Verdict::Hangup);
}

fn can_mount() -> bool {
    use std::os::unix::fs::MetadataExt;
    let root = std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0);
    is_available() && (cfg!(target_os = "macos") || root)
}

/// See `model.rs`.
#[cfg(target_os = "linux")]
#[test]
fn it_works_like_a_folder() {
    if !can_mount() {
        return;
    }
    crate::model::run(|| {
        let (mock, core, dir) = setup();
        let point = tempdir::Dir::new();
        let drive = mount(Arc::new(core), "TMA Cloud Test", point.0.to_str()).unwrap();
        (mock, point, (drive, dir))
    });
}

/// See `model/shared.rs`.
#[cfg(target_os = "linux")]
#[test]
fn nobody_loses_a_version() {
    if !can_mount() {
        return;
    }
    crate::model::shared::run(false, || {
        let (mock, core, dir) = setup();
        let (core, point) = (Arc::new(core), tempdir::Dir::new());
        let drive = mount(core.clone(), "TMA Cloud Test", point.0.to_str()).unwrap();
        (mock, core, point, (drive, dir))
    });
}

/// The system's own client mounts, reads and writes the drive. Linux wants root for that.
#[test]
fn the_system_can_mount_it() {
    if !can_mount() {
        return;
    }
    let (mock, core, dir) = setup();
    std::fs::write(dir.0.join("source"), b"from the server").unwrap();
    mock.upload(None, "there.txt", &dir.0.join("source")).unwrap();
    let point = tempdir::Dir::new();
    let drive = mount(Arc::new(core), "TMA Cloud Test", point.0.to_str()).unwrap();
    assert_eq!(std::fs::read(point.0.join("there.txt")).unwrap(), b"from the server");
    std::fs::write(point.0.join("made.txt"), b"from here").unwrap();
    drop(drive);
    assert_eq!(mock.bytes(&mock.find(None, "made.txt").unwrap()), b"from here");
    assert!(!point.0.join("there.txt").exists(), "unmounted again");
}

/// Until it is deleted, what was written to it has to be kept, and that ends with the drive.
#[test]
fn a_deletion_ends_before_the_drive_does() {
    if !can_mount() {
        return;
    }
    let (mock, core, _dir) = setup();
    crate::core::tests::save(&core, "\\a.txt", b"a");
    let point = tempdir::Dir::new();
    let drive = mount(Arc::new(core), "TMA Cloud Test", point.0.to_str()).unwrap();
    let file = point.0.join("a.txt");
    let open = std::fs::File::open(&file).unwrap();
    let ((started, start), (ended, end)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
    *mock.deleted.lock().unwrap() = Some(Box::new(move || {
        started.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        ended.send(()).unwrap();
    }));
    // The system deletes it once it is closed, and nobody waits for that.
    std::fs::remove_file(file).unwrap();
    drop(open);
    start.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    drop(drive);
    end.try_recv().unwrap();
}

mod in_use;
