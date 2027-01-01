use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::thread::spawn;
use std::time::Duration;

use super::files::Files;
use super::*;
use crate::core::Core;
use crate::core::tests::{names, save, setup, tempdir};
use crate::ids::IdTable;

fn drive(core: Core) -> Drive {
    Drive { core: Arc::new(core), inodes: Mutex::new(IdTable::default()), files: Files::default(), uid: 1, gid: 1 }
}

/// Mount the drive, where the system lets a test do that.
fn mounted(core: Core) -> Option<(Mounted, tempdir::Dir)> {
    let helper = ["/bin/fusermount3", "/usr/bin/fusermount3"].iter().any(|p| Path::new(p).exists());
    if !helper || File::options().read(true).write(true).open("/dev/fuse").is_err() {
        return None;
    }
    let point = tempdir::Dir::new();
    let drive = mount(Arc::new(core), "TMA Cloud Test", point.0.to_str()).unwrap();
    Some((drive, point))
}

/// What `cp -p`, `tar`, `mktemp` and others do with a file they have just created.
#[test]
fn a_new_file_answers_to_its_name_while_it_is_open() {
    let (mock, core, _d) = setup();
    let Some((_drive, point)) = mounted(core) else { return };
    let at = |name: &str| point.0.join(name);
    let mut new = File::create(at("new.txt")).unwrap();
    fs::set_permissions(at("new.txt"), fs::metadata(at("new.txt")).unwrap().permissions()).unwrap();
    File::options().write(true).open(at("new.txt")).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
    new.write_all(b"contents").unwrap();
    assert_eq!(fs::metadata(at("new.txt")).unwrap().len(), 8);
    assert_eq!(fs::read(at("new.txt")).unwrap(), b"contents");
    assert_eq!(fs::read_dir(&point.0).unwrap().count(), 1);
    fs::rename(at("new.txt"), at("named.txt")).unwrap();
    new.write_all(b" and more").unwrap();
    drop(new);
    assert_eq!(fs::read(at("named.txt")).unwrap(), b"contents and more");
    assert_eq!(names(&mock), ["named.txt"]);

    // Deleted while it is open, it never gets to the server.
    let mut temporary = File::create_new(at("temporary")).unwrap();
    temporary.write_all(b"x").unwrap();
    fs::remove_file(at("temporary")).unwrap();
    temporary.write_all(b"y").unwrap();
    drop(temporary);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(names(&mock), ["named.txt"]);
    assert_eq!(mock.bytes(&mock.find(None, "named.txt").unwrap()), b"contents and more");
}

/// `git clean`, and all that deletes what it lists as it goes on listing.
#[test]
fn a_folder_emptied_while_it_is_listed_ends_up_empty() {
    let (_mock, core, _d) = setup();
    let Some((_drive, point)) = mounted(core) else { return };
    // More than programs read of a folder at a time, which is 32 KB.
    (0..400).for_each(|n| drop(File::create(point.0.join(format!("{n:0200}"))).unwrap()));
    assert_eq!(fs::read_dir(&point.0).unwrap().count(), 400);
    fs::read_dir(&point.0).unwrap().for_each(|entry| fs::remove_file(entry.unwrap().path()).unwrap());
    assert_eq!(fs::read_dir(&point.0).unwrap().count(), 0);
}

#[test]
fn a_folder_with_a_file_just_made_is_not_replaced() {
    let (mock, core, _d) = setup();
    let Some((_drive, point)) = mounted(core) else { return };
    let at = |name: &str| point.0.join(name);
    fs::create_dir(at("one")).unwrap();
    fs::create_dir(at("two")).unwrap();
    let mut new = File::create(at("two/new.txt")).unwrap();
    let refused = fs::rename(at("one"), at("two")).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::DirectoryNotEmpty);
    new.write_all(b"mine").unwrap();
    drop(new);
    assert_eq!(fs::read(at("two/new.txt")).unwrap(), b"mine");
    assert_eq!(names(&mock), ["one", "two"]);
}

/// Emptied and closed, then written: the second program finds what the first one left.
#[test]
fn a_file_just_closed_is_opened_as_it_was_left() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old contents");
    let Some((_drive, point)) = mounted(core) else { return };
    *mock.replacing.lock().unwrap() = Duration::from_millis(200);
    File::create(point.0.join("a.txt")).unwrap();
    File::options().append(true).open(point.0.join("a.txt")).unwrap().write_all(b"new").unwrap();
    assert_eq!(names(&mock), ["a.txt"]);
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"new");
}

/// `echo > file` and most editors: opened to be replaced, the file is saved once, as itself.
#[test]
fn a_file_written_over_stays_that_file() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old contents");
    let id = mock.find(None, "a.txt").unwrap();
    let Some((_drive, point)) = mounted(core) else { return };
    fs::write(point.0.join("a.txt"), b"new").unwrap();
    assert_eq!((names(&mock), mock.bytes(&id)), (vec!["a.txt".to_string()], b"new".to_vec()));
}

/// A download that takes long holds up nobody else.
#[test]
fn others_do_not_wait_for_a_download() {
    let (mock, core, _d) = setup();
    save(&core, "\\slow.bin", b"slow");
    save(&core, "\\a.txt", b"quick");
    let Some((_drive, point)) = mounted(core) else { return };
    let (started, wait) = mpsc::channel();
    let (go_on, held) = mpsc::channel::<()>();
    *mock.downloading.lock().unwrap() = Some(Box::new(move || {
        started.send(()).unwrap();
        let _ = held.recv();
    }));
    let slow = point.0.join("slow.bin");
    let reading = spawn(move || fs::read(slow).unwrap());
    wait.recv().unwrap();
    let (answer, answered) = mpsc::channel();
    let root = point.0.clone();
    spawn(move || {
        let listed = fs::read_dir(&root).unwrap().count();
        let _ = answer.send((listed, fs::read(root.join("a.txt")).unwrap()));
    });
    let quickly = answered.recv_timeout(Duration::from_secs(5));
    go_on.send(()).unwrap();
    assert_eq!(quickly.unwrap(), (2, b"quick".to_vec()));
    assert_eq!(reading.join().unwrap(), b"slow");
}

#[test]
fn only_plain_renames_replace_a_file() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"a");
    save(&core, "\\b.txt", b"b");
    let drive = drive(core);
    let rename = |flags| drive.rename("\\a.txt", "\\b.txt", flags, 1);
    assert_eq!(rename(RenameFlags::RENAME_EXCHANGE), Err(Errno::EINVAL));
    assert_eq!(rename(RenameFlags::RENAME_NOREPLACE), Err(Errno::EEXIST));
    assert_eq!(names(&mock), ["a.txt", "b.txt"]);
    assert_eq!(rename(RenameFlags::empty()), Ok(()));
    assert_eq!(names(&mock), ["b.txt"]);
}

/// A folder is not empty while a new file in it is still being written.
#[test]
fn a_folder_with_a_new_file_is_not_deleted() {
    let (mock, core, _d) = setup();
    let drive = drive(core);
    drive.mkdir("\\Dir").unwrap();
    drive.create("\\Dir\\a.txt", 1).unwrap();
    assert_eq!(drive.remove("\\Dir", true), Err(Errno::ENOTEMPTY));
    assert_eq!(names(&mock), ["Dir"]);
}

/// The app quits while programs have files open: what they wrote is kept, sent, or both.
#[test]
fn quitting_loses_nothing_that_is_open() {
    for reachable in [true, false] {
        let (mock, core, dir) = setup();
        let Some((drive, point)) = mounted(core) else { return };
        let mut open = File::create(point.0.join("a.txt")).unwrap();
        open.write_all(b"mine").unwrap();
        mock.fail(!reachable);
        drop(drive);
        assert!(!point.0.join("a.txt").exists(), "unmounted");
        assert!(open.write_all(b"more").is_err());
        mock.fail(false);
        if !reachable {
            assert!(mock.find(None, "a.txt").is_none());
            // The next start sends it.
            let again = Core::new(mock.clone(), dir.0.clone(), true).unwrap();
            again.retry_unsaved();
        }
        assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"mine");
        assert_eq!(fs::read_dir(dir.0.join("unsaved")).unwrap().count(), 0);
    }
}

/// A process that dies with the drive mounted leaves its folder unusable until it is unmounted.
#[test]
fn a_crash_does_not_stop_the_next_start() {
    const POINT: &str = "TMA_TEST_CRASH_AT";
    let (_mock, core, _d) = setup();
    if let Ok(point) = std::env::var(POINT) {
        let _drive = mount(Arc::new(core), "TMA Cloud Test", Some(&point)).unwrap();
        std::process::abort();
    }
    let Some((drive, point)) = mounted(core) else { return };
    drop(drive);
    let mut crash = std::process::Command::new(std::env::current_exe().unwrap());
    crash.args(["--exact", "fuse_fs::tests::a_crash_does_not_stop_the_next_start"]).env(POINT, &point.0);
    assert!(!crash.output().unwrap().status.success());
    assert!(fs::metadata(&point.0).is_err(), "a dead mount");
    let (mock, core, _d) = setup();
    let drive = mount(Arc::new(core), "TMA Cloud Test", point.0.to_str()).unwrap();
    let mut text = String::new();
    fs::write(point.0.join("a.txt"), "works").unwrap();
    File::open(point.0.join("a.txt")).unwrap().read_to_string(&mut text).unwrap();
    assert_eq!((text.as_str(), names(&mock)), ("works", vec!["a.txt".to_string()]));
    drop(drive);
}

/// See `model.rs`.
#[test]
fn it_works_like_a_folder() {
    let (_mock, core, _d) = setup();
    if mounted(core).is_none() {
        return;
    }
    crate::model::run(|| {
        let (mock, core, dir) = setup();
        let (drive, point) = mounted(core).unwrap();
        (mock, point, (drive, dir))
    });
}

/// See `model/shared.rs`.
#[test]
fn nobody_loses_a_version() {
    let (_mock, core, _d) = setup();
    if mounted(core).is_none() {
        return;
    }
    crate::model::shared::run(true, || {
        let (mock, core, dir) = setup();
        let (core, point) = (Arc::new(core), tempdir::Dir::new());
        let drive = mount(core.clone(), "TMA Cloud Test", point.0.to_str()).unwrap();
        (mock, core, point, (drive, dir))
    });
}

mod open_files;
