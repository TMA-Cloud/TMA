//! Files that are renamed, replaced or deleted while programs have them open.

use std::os::unix::fs::FileExt;

use super::*;
use crate::backend::Backend;
use crate::core::tests::someone_else_saves;

fn contents(mock: &crate::core::tests::Mock, file: &str) -> Vec<u8> {
    mock.find(None, file).map(|id| mock.bytes(&id)).unwrap_or_default()
}

/// Nobody waits for a file to be released.
fn eventually(done: impl Fn() -> bool) -> bool {
    (0..100).any(|_| {
        done() || {
            std::thread::sleep(Duration::from_millis(20));
            false
        }
    })
}

/// Python's `open(path, "w")`, `ed` and others that write over the file itself.
#[test]
fn a_save_does_not_replace_what_someone_else_saved() {
    for read_first in [true, false] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"v1");
        let id = mock.find(None, "a.txt").unwrap();
        let Some((drive, point)) = mounted(core) else { return };
        let path = point.0.join("a.txt");
        if read_first {
            assert_eq!(fs::read(&path).unwrap(), b"v1");
        }
        someone_else_saves(&mock, &id, b"theirs, and longer");
        drive.core.invalidate_all();
        fs::write(&path, b"mine").unwrap();
        if read_first {
            assert_eq!((names(&mock).len(), mock.bytes(&id)), (2, b"theirs, and longer".to_vec()));
            assert_eq!(fs::read(&path).unwrap(), b"theirs, and longer");
            assert_eq!(fs::read_dir(&point.0).unwrap().count(), 2);
        } else {
            assert_eq!((names(&mock).len(), mock.bytes(&id)), (1, b"mine".to_vec()));
        }
    }
}

/// The kernel ends a read at the size it knows.
#[test]
fn a_file_that_has_grown_is_read_whole() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let Some((drive, point)) = mounted(core) else { return };
    let path = point.0.join("a.txt");
    assert_eq!(fs::metadata(&path).unwrap().len(), 2);
    someone_else_saves(&mock, &mock.find(None, "a.txt").unwrap(), b"theirs, and longer");
    drive.core.invalidate_all();
    let mut read = [0; 64];
    let len = File::open(&path).unwrap().read_at(&mut read, 0).unwrap();
    assert_eq!(&read[..len], b"theirs, and longer");
}

/// The open file goes on as the conflicted copy, and at its path is theirs.
#[test]
fn an_open_file_becomes_the_conflicted_copy() {
    use std::os::unix::fs::MetadataExt;
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    let Some((_drive, point)) = mounted(core) else { return };
    let path = point.0.join("a.txt");
    let mut open = File::options().read(true).write(true).open(&path).unwrap();
    open.read_to_end(&mut Vec::new()).unwrap();
    someone_else_saves(&mock, &id, b"theirs, and longer");
    open.write_all_at(b"mine", 0).unwrap();
    // Closing any descriptor of it saves it.
    drop(open.try_clone().unwrap());
    assert_eq!(fs::read(&path).unwrap(), b"theirs, and longer");
    let (mine, theirs) = (open.metadata().unwrap(), fs::metadata(&path).unwrap());
    assert!(mine.ino() != theirs.ino() && (mine.len(), theirs.len()) == (4, 18));
    open.write_all_at(b"more", 0).unwrap();
    drop(open);
    let copy = names(&mock).into_iter().find(|name| name != "a.txt").unwrap();
    assert!(eventually(|| contents(&mock, &copy) == b"more"));
    assert_eq!((names(&mock).len(), mock.bytes(&id)), (2, b"theirs, and longer".to_vec()));
}

/// As vim saves, but still with the new file open. Someone else had saved the old one just before.
#[test]
fn text_for_a_file_that_was_moved_elsewhere_goes_there() {
    // What a colleague did: renamed it, moved it to a folder, made another one, deleted it.
    for (how, name) in ["renamed", "moved", "made anew", "deleted"].into_iter().enumerate() {
        for (deletes, before) in [(false, false), (false, true), (true, false), (true, true)] {
            if deletes && how != 2 {
                continue;
            }
            let (mock, core, _d) = setup();
            save(&core, "\\report.txt", b"one");
            save(&core, "\\draft.txt", b"draft");
            let folder = mock.mkdir(None, "Dir").unwrap();
            let id = mock.find(None, "report.txt").unwrap();
            let Some((drive, point)) = mounted(core) else { return };
            let at = |name: &str| point.0.join(name);
            let mut open = File::options().read(true).append(true).open(at("report.txt")).unwrap();
            if before {
                open.write_all(b", two").unwrap();
            } else if name == "deleted" {
                // Its contents can only be had before that.
                open.read_exact(&mut [0; 3]).unwrap();
            }
            match how {
                0 => mock.rename(&id, "final.txt").unwrap(),
                1 => mock.move_to(&id, Some(&folder)).unwrap(),
                2 => {
                    mock.rename(&id, "final.txt").unwrap();
                    let theirs = point.0.with_extension("theirs");
                    fs::write(&theirs, b"theirs").unwrap();
                    mock.upload(None, "report.txt", &theirs).unwrap();
                    fs::remove_file(theirs).unwrap();
                }
                _ => mock.delete(&id).unwrap(),
            }
            drive.core.invalidate_all();
            if deletes {
                fs::remove_file(at("report.txt")).unwrap();
            } else {
                fs::rename(at("draft.txt"), at("report.txt")).unwrap();
            }
            if !before {
                open.write_all(b", two").unwrap();
            }
            drop(open);
            let case = format!("{name}, deletes: {deletes}, before: {before}");
            let there = |name: &str| mock.find(None, name).map(|id| mock.bytes(&id));
            // What someone else made anew stays, and the draft goes beside it.
            let wanted = if how == 2 { b"theirs".to_vec() } else { b"draft".to_vec() };
            assert_eq!(there("report.txt"), (!deletes).then_some(wanted), "{case}");
            let copy = || names(&mock).into_iter().find(|name| name.contains("conflicted"));
            if how == 3 {
                assert!(eventually(|| copy().and_then(|copy| there(&copy)).as_deref() == Some(b"one, two")), "{case}");
            } else {
                assert!(eventually(|| mock.bytes(&id) == b"one, two"), "{case}");
                let draft = (how == 2 && !deletes).then(|| b"draft".to_vec());
                assert_eq!(copy().and_then(|copy| there(&copy)), draft, "{case}");
            }
        }
    }
}

#[test]
fn a_backup_is_deleted_after_what_replaces_it_is_saved() {
    for backup in ["a.txt~", "a.tmp"] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"v1");
        let Some((_drive, point)) = mounted(core) else { return };
        let at = |name: &str| point.0.join(name);
        assert_eq!(fs::read(at("a.txt")).unwrap(), b"v1");
        someone_else_saves(&mock, &mock.find(None, "a.txt").unwrap(), b"theirs");
        fs::rename(at("a.txt"), at(backup)).unwrap();
        let mut anew = File::create(at("a.txt")).unwrap();
        anew.write_all(b"mine").unwrap();
        fs::remove_file(at(backup)).unwrap();
        drop(anew);
        let mut there: Vec<_> = names(&mock).iter().map(|name| contents(&mock, name)).collect();
        there.sort();
        assert_eq!(there, [b"mine".to_vec(), b"theirs".to_vec()], "{backup}");
    }
}

/// vim, gio and emacs look at the time again before the next save.
#[test]
fn a_file_shows_the_same_time_after_its_save() {
    let (mock, core, _d) = setup();
    let Some((drive, point)) = mounted(core) else { return };
    let at = |name: &str| point.0.join(name);
    let time = |name: &str| fs::metadata(at(name)).unwrap().modified().unwrap();
    let mut new = File::create(at("a.txt")).unwrap();
    new.write_all(b"text").unwrap();
    new.sync_all().unwrap();
    let written = new.metadata().unwrap().modified().unwrap();
    drop(new);
    assert_eq!(time("a.txt"), written);
    assert!(eventually(|| names(&mock) == ["a.txt"]));
    drive.core.invalidate_all();
    assert_eq!(time("a.txt"), written);
    fs::rename(at("a.txt"), at("b.txt")).unwrap();
    assert_eq!(time("b.txt"), written);
    let day = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    File::options().write(true).open(at("b.txt")).unwrap().set_modified(day).unwrap();
    drive.core.invalidate_all();
    assert_eq!(time("b.txt"), day);
}

/// A name that Windows cannot hold, and one that nobody can.
#[test]
fn names_are_what_the_system_can_hold() {
    let (mock, core, dir) = setup();
    drop(core);
    let core = Core::new(mock.clone(), dir.0.clone(), false).unwrap();
    let Some((_drive, point)) = mounted(core) else { return };
    fs::create_dir(point.0.join("Year: 26")).unwrap();
    fs::write(point.0.join("Year: 26/Q3: plan?.txt"), b"plan").unwrap();
    assert_eq!(fs::read_dir(point.0.join("Year: 26")).unwrap().count(), 1);
    let failed = |name: &str| fs::write(point.0.join(name), b"x").unwrap_err().raw_os_error();
    assert_eq!(failed("Year: 26\\x.txt"), Some(libc::EINVAL));
    assert_eq!(names(&mock), ["Year: 26"]);
}

/// Written, synced and renamed over the old one before it is closed, as many programs save.
#[test]
fn a_temporary_file_is_saved_by_its_rename() {
    for there in [false, true] {
        let (mock, core, _d) = setup();
        if there {
            save(&core, "\\cfg.json", b"old");
        }
        let id = mock.find(None, "cfg.json");
        let Some((_drive, point)) = mounted(core) else { return };
        let at = |name: &str| point.0.join(name);
        let mut new = File::create(at("cfg.json.tmp")).unwrap();
        new.write_all(b"new").unwrap();
        new.sync_all().unwrap();
        fs::rename(at("cfg.json.tmp"), at("cfg.json")).unwrap();
        assert_eq!((names(&mock), contents(&mock, "cfg.json")), (vec!["cfg.json".to_string()], b"new".to_vec()));
        // It is the same open file, so what comes now belongs to it too.
        new.write_all(b" and more").unwrap();
        assert_eq!(fs::read(at("cfg.json")).unwrap(), b"new and more");
        drop(new);
        assert!(eventually(|| contents(&mock, "cfg.json") == b"new and more"));
        assert_eq!(names(&mock), ["cfg.json"]);
        assert!(!there || id == mock.find(None, "cfg.json"), "still that document");
    }
}

/// The old file lives on for those who have it open, and nothing of it is saved any more.
#[test]
fn a_replaced_file_is_another_one() {
    for (part, unread) in [("part", false), ("part", true), ("part.tmp", false), ("part.tmp", true)] {
        let (mock, core, _d) = setup();
        save(&core, "\\out.txt", b"old");
        let Some((_drive, point)) = mounted(core) else { return };
        let at = |name: &str| point.0.join(name);
        let old = if unread {
            File::options().read(true).write(true).open(at("out.txt")).unwrap()
        } else {
            let old = File::options().read(true).write(true).truncate(true).create(true).open(at("out.txt")).unwrap();
            old.write_all_at(b"old", 0).unwrap();
            old
        };
        fs::write(at(part), b"replaced").unwrap();
        fs::rename(at(part), at("out.txt")).unwrap();
        assert_eq!(fs::read(at("out.txt")).unwrap(), b"replaced", "{part}");
        let mut there = [0; 3];
        old.read_exact_at(&mut there, 0).unwrap();
        assert_eq!(&there, b"old", "{part}");
        old.write_all_at(b"OLD!", 0).unwrap();
        assert_eq!((old.metadata().unwrap().len(), fs::metadata(at("out.txt")).unwrap().len()), (4, 8));
        drop(old);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!((names(&mock), contents(&mock, "out.txt")), (vec!["out.txt".to_string()], b"replaced".to_vec()));
    }
}

/// A program that opens a new file while its first save fails gets what is kept of that, not
/// the open file that it is just being taken from.
#[test]
fn a_file_that_is_being_closed_is_waited_for() {
    let (mock, core, _d) = setup();
    let Some((drive, point)) = mounted(core) else { return };
    let log = point.0.join("log.txt");
    let mut first = File::create(&log).unwrap();
    first.write_all(b"one ").unwrap();
    let (server, (started, wait)) = (mock.clone(), mpsc::channel());
    // Closing it sends it once while the program waits, and again after that.
    *mock.sending.lock().unwrap() = Some(Box::new(move || {
        *server.sending.lock().unwrap() = Some(Box::new(move || {
            started.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
        }));
    }));
    mock.fail(true);
    drop(first);
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut second = File::options().append(true).open(&log).unwrap();
    second.write_all(b"two").unwrap();
    mock.fail(false);
    drop(second);
    assert!(eventually(|| contents(&mock, "log.txt") == b"one two"));
    drive.core.retry_unsaved();
    assert_eq!((names(&mock), contents(&mock, "log.txt")), (vec!["log.txt".to_string()], b"one two".to_vec()));
}

/// `>>` to a file whose first save the server refused.
#[test]
fn a_new_file_that_failed_can_be_added_to() {
    let (mock, core, _d) = setup();
    let Some((drive, point)) = mounted(core) else { return };
    let log = point.0.join("log.txt");
    mock.fail(true);
    let mut first = File::create(&log).unwrap();
    first.write_all(b"one ").unwrap();
    drop(first);
    assert!(eventually(|| fs::read(&log).is_ok_and(|b| b == b"one ")));
    mock.fail(false);
    File::options().append(true).create(true).open(&log).unwrap().write_all(b"two").unwrap();
    assert!(eventually(|| contents(&mock, "log.txt") == b"one two"));
    drive.core.retry_unsaved();
    assert_eq!(names(&mock), ["log.txt"]);
}

/// A viewer, or the program that made the file, still has the version from before someone else
/// saved. Renamed to a backup and back, the file is what the server had, not what is held here.
#[test]
fn a_backup_is_the_newest_version_not_an_open_older_one() {
    // They saved it, or replaced it by another file. It is put back, or gets a name of its own.
    for case in 0..8 {
        let (replaced, back, made) = (case & 1 > 0, ["a.txt", "b.txt"][case >> 1 & 1], case & 4 > 0);
        let (mock, core, _d) = setup();
        if !made {
            save(&core, "\\a.txt", b"v1");
        }
        let Some((drive, point)) = mounted(core) else { return };
        let at = |name: &str| point.0.join(name);
        let mut held = File::options().read(true).write(made).create(made).open(at("a.txt")).unwrap();
        if made {
            held.write_all(b"v1").unwrap();
            // Closing any descriptor of it saves it.
            drop(held.try_clone().unwrap());
        } else {
            held.read_exact(&mut [0; 2]).unwrap();
        }
        assert!(eventually(|| contents(&mock, "a.txt") == b"v1"));
        let id = mock.find(None, "a.txt").unwrap();
        if replaced {
            mock.delete(&id).unwrap();
            let theirs = point.0.with_extension("theirs");
            fs::write(&theirs, b"theirs").unwrap();
            mock.upload(None, "a.txt", &theirs).unwrap();
            fs::remove_file(theirs).unwrap();
        } else {
            someone_else_saves(&mock, &id, b"theirs");
        }
        drive.core.invalidate_all();
        assert_eq!(fs::read(at("a.txt")).unwrap(), b"theirs");
        // The system tells the drive later that a file was closed: only the older copy stays.
        let is_copy = |file: &fs::DirEntry| file.path().extension().is_some_and(|e| e == "tmp");
        let copies = || fs::read_dir(drive.core.staging()).unwrap().flatten().filter(is_copy).count();
        assert!(eventually(|| copies() == 1));
        fs::rename(at("a.txt"), at("a.txt.tmp")).unwrap();
        fs::rename(at("a.txt.tmp"), at(back)).unwrap();
        drop(held);
        std::thread::sleep(Duration::from_millis(200));
        let there = (names(&mock), contents(&mock, back));
        assert_eq!(
            there,
            (vec![back.to_string()], b"theirs".to_vec()),
            "replaced: {replaced}, to {back}, made: {made}"
        );
    }
}

/// Emptied and written without having seen what someone else saved, and then that is renamed
/// elsewhere: what goes here is not the file the program has open, so its text stays.
#[test]
fn text_for_an_unseen_version_that_was_moved_elsewhere_stays() {
    for deletes in [false, true] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"v1");
        save(&core, "\\x.txt", b"x");
        let id = mock.find(None, "a.txt").unwrap();
        let Some((drive, point)) = mounted(core) else { return };
        let at = |name: &str| point.0.join(name);
        assert_eq!(fs::read(at("a.txt")).unwrap(), b"v1");
        someone_else_saves(&mock, &id, b"theirs");
        drive.core.invalidate_all();
        let mut open = File::options().write(true).truncate(true).open(at("a.txt")).unwrap();
        open.write_all(b"my text").unwrap();
        mock.rename(&id, "moved.txt").unwrap();
        drive.core.invalidate_all();
        if deletes {
            fs::remove_file(at("a.txt")).unwrap();
        } else {
            fs::rename(at("x.txt"), at("a.txt")).unwrap();
        }
        drop(open);
        let copy = || names(&mock).into_iter().find(|name| name.starts_with("a (conflicted copy "));
        assert!(eventually(|| copy().is_some_and(|copy| contents(&mock, &copy) == b"my text")), "deletes: {deletes}");
        assert_eq!(mock.bytes(&id), b"theirs");
        assert_eq!(copy().unwrap().matches("conflicted").count(), 1);
    }
}

/// The file its program still has open answers for itself once the name stands for another one.
#[test]
fn a_file_that_stepped_aside_keeps_its_number() {
    use std::os::unix::fs::MetadataExt;
    let (mock, core, _d) = setup();
    save(&core, "\\old.txt", b"one");
    save(&core, "\\x.txt", b"another");
    let id = mock.find(None, "old.txt").unwrap();
    let Some((drive, point)) = mounted(core) else { return };
    let at = |name: &str| point.0.join(name);
    let mut open = File::options().append(true).open(at("old.txt")).unwrap();
    fs::rename(at("old.txt"), at("a.txt")).unwrap();
    open.write_all(b", two").unwrap();
    mock.rename(&id, "moved.txt").unwrap();
    drive.core.invalidate_all();
    fs::rename(at("x.txt"), at("a.txt")).unwrap();
    assert_eq!(fs::read(at("a.txt")).unwrap(), b"another");
    let number = open.metadata().unwrap().ino();
    // Closing any descriptor of it saves it.
    drop(open.try_clone().unwrap());
    let (ours, theirs) = (open.metadata().unwrap(), fs::metadata(at("a.txt")).unwrap());
    assert_eq!((ours.ino(), ours.len(), theirs.len()), (number, 8, 7));
    assert_ne!(ours.ino(), theirs.ino());
    open.write_all(b", three").unwrap();
    drop(open);
    assert!(eventually(|| mock.bytes(&id) == b"one, two, three"));
    assert_eq!(
        (names(&mock), contents(&mock, "a.txt")),
        (vec!["a.txt".into(), "moved.txt".into()], b"another".to_vec())
    );
}

/// After a conflict the name is theirs at once, also to a program that comes right then.
#[test]
fn a_name_shows_their_version_right_after_a_conflict() {
    for backup in [false, true] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"v1");
        let id = mock.find(None, "a.txt").unwrap();
        let Some((drive, point)) = mounted(core) else { return };
        let at = |name: &str| point.0.join(name);
        assert_eq!(fs::read(at("a.txt")).unwrap(), b"v1");
        someone_else_saves(&mock, &id, b"theirs");
        drive.core.invalidate_all();
        if backup {
            fs::rename(at("a.txt"), at("a.tmp")).unwrap();
            fs::write(at("a.txt"), b"mine").unwrap();
            fs::remove_file(at("a.tmp")).unwrap();
        } else {
            fs::write(at("a.tmp"), b"mine").unwrap();
            fs::rename(at("a.tmp"), at("a.txt")).unwrap();
        }
        assert_eq!(fs::read(at("a.txt")).unwrap(), b"theirs", "backup: {backup}");
        fs::write(at("b.tmp"), b"theirs, and more").unwrap();
        fs::rename(at("b.tmp"), at("a.txt")).unwrap();
        let mut there: Vec<_> = names(&mock).iter().map(|name| contents(&mock, name)).collect();
        there.sort();
        assert_eq!(there, [b"mine".to_vec(), b"theirs, and more".to_vec()], "backup: {backup}");
    }
}

/// vim takes a new time for someone else's change, and `touch -d` sets one that has to stay.
#[test]
fn reading_a_new_empty_file_leaves_its_time() {
    let (_mock, core, _d) = setup();
    let Some((_drive, point)) = mounted(core) else { return };
    let new = point.0.join("new.txt");
    let day = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    File::create(&new).unwrap().set_modified(day).unwrap();
    assert_eq!(fs::read(&new).unwrap(), b"");
    assert_eq!(fs::metadata(&new).unwrap().modified().unwrap(), day);
}
