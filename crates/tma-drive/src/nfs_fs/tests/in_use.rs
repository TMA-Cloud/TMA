//! Files in use: requests, the uploads that follow them, and what may come between.

use std::sync::mpsc;
use std::thread::{sleep, spawn};
use std::time::Duration;

use super::*;
use crate::backend::Backend;
use crate::core::tests::{Mock, names, save, someone_else_saves};

/// As long as a written file has to be left alone before it is saved.
const QUIET: Duration = Duration::from_millis(2100);

fn drive(core: Core) -> Arc<Inner> {
    Arc::new(Inner::new(Arc::new(core), 1, 1))
}

fn name(name: &str) -> filename3 {
    name.as_bytes().into()
}

fn create(fs: &Inner, file: &str) -> u64 {
    fs.create(ROOT_ID, &name(file), How::Unchecked(set_size3::Void)).unwrap().0
}

fn contents(mock: &Mock, file: &str) -> Vec<u8> {
    mock.bytes(&mock.find(None, file).unwrap())
}

/// What was listed last may be deleted before the listing goes on.
#[test]
fn a_folder_emptied_while_it_is_listed_ends_up_empty() {
    let (_mock, core, _d) = setup();
    let fs = drive(core);
    (0..50).for_each(|n| _ = create(&fs, &format!("{n}.txt")));
    let (mut last, mut listed) = (0, 0);
    loop {
        let page = fs.readdir(ROOT_ID, last, 7).unwrap();
        for entry in &page.entries {
            fs.remove(ROOT_ID, &entry.name).unwrap();
            (last, listed) = (entry.fileid, listed + 1);
        }
        if page.end {
            break;
        }
    }
    assert_eq!((listed, fs.readdir(ROOT_ID, 0, 100).unwrap().entries.len()), (50, 0));
}

#[test]
fn a_folder_with_a_file_just_made_is_not_replaced() {
    let (mock, core, _d) = setup();
    let fs = drive(core);
    fs.mkdir(ROOT_ID, &name("one")).unwrap();
    let two = fs.mkdir(ROOT_ID, &name("two")).unwrap().0;
    let new = fs.create(two, &name("new.txt"), How::Unchecked(set_size3::Void)).unwrap().0;
    fs.write(new, 0, b"mine").unwrap();
    let refused = fs.rename(ROOT_ID, &name("one"), ROOT_ID, &name("two"));
    assert!(matches!(refused, Err(nfsstat3::NFS3ERR_NOTEMPTY)));
    assert_eq!(names(&mock), ["one", "two"]);
}

/// The system's client first renames the open file that is to be replaced to a name of its own,
/// and deletes that later on, whatever comes of the rename.
#[test]
fn a_file_that_is_not_replaced_after_all_gets_its_name_back() {
    for again in [false, true] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"old");
        let fs = drive(core);
        let new = create(&fs, "a.tmp");
        fs.write(new, 0, b"new").unwrap();
        fs.rename(ROOT_ID, &name("a.txt"), ROOT_ID, &name(".nfs01")).unwrap();
        mock.fail(true);
        assert!(fs.rename(ROOT_ID, &name("a.tmp"), ROOT_ID, &name("a.txt")).is_err());
        assert!(fs.remove(ROOT_ID, &name(".nfs01")).is_err());
        mock.fail(false);
        if again {
            fs.rename(ROOT_ID, &name("a.tmp"), ROOT_ID, &name("a.txt")).unwrap();
        }
        fs.remove(ROOT_ID, &name(".nfs01")).unwrap();
        let wanted = if again { b"new" } else { b"old" };
        assert_eq!((names(&mock), contents(&mock, "a.txt")), (vec!["a.txt".to_string()], wanted.to_vec()));
    }
}

/// The server answers all the while: only the new contents are refused.
#[test]
fn a_file_that_is_not_replaced_is_back_at_once() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    let fs = drive(core);
    fs.rename(ROOT_ID, &name("a.txt"), ROOT_ID, &name(".nfs01")).unwrap();
    assert!(fs.rename(ROOT_ID, &name("gone.txt"), ROOT_ID, &name("a.txt")).is_err());
    assert_eq!((names(&mock), contents(&mock, "a.txt")), (vec!["a.txt".to_string()], b"old".to_vec()));
}

#[test]
fn text_for_a_file_that_was_moved_elsewhere_goes_there() {
    for deletes in [false, true] {
        let (mock, core, _d) = setup();
        save(&core, "\\report.txt", b"one");
        save(&core, "\\draft.txt", b"draft");
        let id = mock.find(None, "report.txt").unwrap();
        let fs = drive(core);
        let open = lock(&fs.ids).id("\\report.txt");
        fs.write(open, 3, b", two").unwrap();
        mock.rename(&id, "final.txt").unwrap();
        fs.core.invalidate_all();
        if deletes {
            fs.remove(ROOT_ID, &name("report.txt")).unwrap();
        } else {
            fs.rename(ROOT_ID, &name("draft.txt"), ROOT_ID, &name("report.txt")).unwrap();
        }
        assert_eq!(mock.bytes(&id), b"one, two", "deletes: {deletes}");
        assert_eq!(
            names(&mock),
            ["final.txt", if deletes { "draft.txt" } else { "report.txt" }]
                .map(String::from)
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        );
    }
}

/// Someone else deleted it and made another one, which is deleted here. Its program goes on with
/// the number it has, and that stands for the conflicted copy now.
#[test]
fn text_for_a_file_that_was_replaced_elsewhere_stays_together() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"one");
    let fs = drive(core);
    let open = fs.lookup(ROOT_ID, &name("a.txt")).unwrap();
    fs.write(open, 3, b", two").unwrap();
    let theirs = tempdir::Dir::new();
    std::fs::write(theirs.0.join("a.txt"), b"theirs").unwrap();
    mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
    mock.upload(None, "a.txt", &theirs.0.join("a.txt")).unwrap();
    fs.core.invalidate_all();
    fs.remove(ROOT_ID, &name("a.txt")).unwrap();
    fs.write(open, 8, b", three").unwrap();
    sleep(QUIET);
    fs.flush_idle();
    let there = names(&mock);
    assert!(there.len() == 1 && there[0].contains("conflicted"), "{there:?}");
    assert_eq!(contents(&mock, &there[0]), b"one, two, three");
}

/// The write was answered, so it is saved, though it came while the file was being sent.
#[test]
fn what_is_written_during_an_upload_is_saved_next() {
    let (mock, core, _d) = setup();
    let fs = drive(core);
    let id = create(&fs, "a.txt");
    fs.write(id, 0, b"one ").unwrap();
    let (writer, writing) = mpsc::channel();
    let other = fs.clone();
    *mock.uploaded.lock().unwrap() = Some(Box::new(move || {
        writer.send(spawn(move || other.write(id, 4, b"two").map(|_| ()))).unwrap();
        // Until the write is waiting for the upload.
        sleep(Duration::from_millis(100));
    }));
    sleep(QUIET);
    fs.flush_idle();
    assert!(writing.recv().unwrap().join().unwrap().is_ok());
    assert_eq!(contents(&mock, "a.txt"), b"one ");
    sleep(QUIET);
    fs.flush_idle();
    assert_eq!((names(&mock), contents(&mock, "a.txt")), (vec!["a.txt".into()], b"one two".to_vec()));
}

/// A file whose save became a conflicted copy is written on, by the number its program has.
#[test]
fn a_conflicted_copy_is_written_on() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let fs = drive(core);
    let id = fs.lookup(ROOT_ID, &name("a.txt")).unwrap();
    fs.write(id, 0, b"m1").unwrap();
    someone_else_saves(&mock, &mock.find(None, "a.txt").unwrap(), b"theirs");
    sleep(QUIET);
    fs.flush_idle();
    assert_eq!((names(&mock).len(), contents(&mock, "a.txt")), (2, b"theirs".to_vec()));
    fs.write(id, 0, b"m2").unwrap();
    sleep(QUIET);
    fs.flush_idle();
    assert_eq!(contents(&mock, "a.txt"), b"theirs");
    let copy = names(&mock).into_iter().find(|name| name != "a.txt").unwrap();
    assert_eq!((names(&mock).len(), contents(&mock, &copy)), (2, b"m2".to_vec()));
    // By its name it is their file again.
    let theirs = fs.lookup(ROOT_ID, &name("a.txt")).unwrap();
    assert_ne!(theirs, id);
    assert_eq!(fs.read(theirs, 0, 64).unwrap().0, b"theirs");
}

/// The backup of a file that is written anew goes before that was sent, as vim has it. Someone
/// else had saved the file just before.
#[test]
fn a_backup_is_deleted_after_what_replaces_it_is_saved() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let fs = drive(core);
    let id = fs.lookup(ROOT_ID, &name("a.txt")).unwrap();
    assert_eq!(fs.read(id, 0, 64).unwrap().0, b"v1");
    someone_else_saves(&mock, &mock.find(None, "a.txt").unwrap(), b"theirs");
    fs.rename(ROOT_ID, &name("a.txt"), ROOT_ID, &name("a.txt~")).unwrap();
    let anew = create(&fs, "a.txt");
    fs.write(anew, 0, b"mine").unwrap();
    fs.remove(ROOT_ID, &name("a.txt~")).unwrap();
    assert_eq!((names(&mock).len(), contents(&mock, "a.txt")), (2, b"mine".to_vec()));
    let copy = names(&mock).into_iter().find(|name| name != "a.txt").unwrap();
    assert_eq!(contents(&mock, &copy), b"theirs");
}

/// The server counts letters, and NFS bytes: one name must not hide the whole folder.
#[test]
fn a_name_that_nfs_cannot_carry_is_left_out() {
    let (_mock, core, _d) = setup();
    save(&core, "\\a.txt", b"a");
    save(&core, &format!("\\{}", "é".repeat(200)), b"b");
    let listed = drive(core).readdir(ROOT_ID, 0, 10).unwrap();
    assert_eq!(listed.entries.iter().map(|e| e.name.0.as_slice()).collect::<Vec<_>>(), [b"a.txt"]);
}

/// The system's client asks again and again when it hears "no such file" here.
#[test]
fn a_file_that_is_gone_is_stale() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let fs = drive(core);
    let id = fs.lookup(ROOT_ID, &name("a.txt")).unwrap();
    mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
    assert!(matches!(fs.read(id, 0, 64), Err(nfsstat3::NFS3ERR_STALE)));
    assert!(matches!(fs.lookup(ROOT_ID, &name("a.txt")), Err(nfsstat3::NFS3ERR_NOENT)));
}

/// The write came after the save had begun, and was over before that ended.
#[test]
fn a_file_used_since_its_save_began_stays_open() {
    let (_mock, core, _d) = setup();
    let fs = drive(core);
    let id = create(&fs, "a.txt");
    fs.write(id, 0, b"one").unwrap();
    sleep(QUIET);
    let due = &fs.files.due()[0];
    assert!(fs.files.saving(due));
    fs.write(id, 3, b" two").unwrap();
    assert!(fs.files.take_saved(due).is_none());
    assert!(fs.files.get(id).is_some_and(|open| open.is_unsaved()));
}

/// The time a program sees or sets is the file's until someone else changes it.
#[test]
fn a_file_keeps_its_time() {
    let (_mock, core, _d) = setup();
    let fs = drive(core);
    let id = create(&fs, "a.txt");
    let time = || {
        let at = fs.getattr(id).unwrap().mtime;
        (at.seconds, at.nseconds)
    };
    fs.write(id, 0, b"one").unwrap();
    let written = time();
    sleep(QUIET);
    fs.flush_idle();
    fs.core.invalidate_all();
    assert_eq!(time(), written);
    let set = set_mtime::SET_TO_CLIENT_TIME(nfstime3 { seconds: 1_600_000_000, nseconds: 0 });
    fs.setattr(id, sattr3 { mtime: set, ..sattr3::default() }).unwrap();
    fs.core.invalidate_all();
    assert_eq!(time(), (1_600_000_000, 0));
}

/// A write that waits long for the old contents is not done yet, and other files are
/// saved meanwhile.
#[test]
fn a_file_in_use_is_left_for_later() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old contents");
    let fs = drive(core);
    let id = fs.lookup(ROOT_ID, &name("a.txt")).unwrap();
    let (go_on, held) = mpsc::channel::<()>();
    *mock.downloading.lock().unwrap() = Some(Box::new(move || {
        let _ = held.recv();
    }));
    let other = fs.clone();
    let writing = spawn(move || other.write(id, 0, b"NEW").map(|_| ()));
    fs.write(create(&fs, "b.txt"), 0, b"b").unwrap();
    sleep(QUIET);
    let (flushed, done) = mpsc::channel();
    let other = fs.clone();
    spawn(move || {
        other.flush_idle();
        let _ = flushed.send(());
    });
    let waited = done.recv_timeout(Duration::from_secs(5));
    go_on.send(()).unwrap();
    waited.unwrap();
    assert_eq!(contents(&mock, "b.txt"), b"b");
    assert!(writing.join().unwrap().is_ok());
    sleep(QUIET);
    fs.flush_idle();
    assert_eq!(contents(&mock, "a.txt"), b"NEW contents");
}

#[test]
fn a_file_cut_off_and_then_written_is_one_save_after_another() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    let fs = drive(core);
    let id = fs.lookup(ROOT_ID, &name("a.txt")).unwrap();
    fs.setattr(id, sattr3 { size: set_size3::size(0), ..Default::default() }).unwrap();
    sleep(QUIET);
    fs.flush_idle();
    fs.write(id, 0, b"new").unwrap();
    sleep(QUIET);
    fs.flush_idle();
    assert_eq!((names(&mock), contents(&mock, "a.txt")), (vec!["a.txt".into()], b"new".to_vec()));
}

/// The server took nothing: the save is kept, and what comes while it fails is in it.
#[test]
fn a_save_that_fails_is_kept_whole() {
    let (mock, core, _d) = setup();
    let fs = drive(core);
    let id = create(&fs, "a.txt");
    fs.write(id, 0, b"mine").unwrap();
    mock.fail(true);
    sleep(QUIET);
    fs.flush_idle();
    assert!(fs.files.get(id).is_none());
    mock.fail(false);
    fs.core.retry_unsaved();
    assert_eq!(contents(&mock, "a.txt"), b"mine");
}

/// One slow transfer holds up nobody but those who want that file.
#[test]
fn others_do_not_wait_for_a_download() {
    let (mock, core, _d) = setup();
    save(&core, "\\slow.bin", b"slow");
    save(&core, "\\a.txt", b"quick");
    let fs = drive(core);
    let (slow, quick) = (fs.lookup(ROOT_ID, &name("slow.bin")).unwrap(), fs.lookup(ROOT_ID, &name("a.txt")).unwrap());
    let (started, wait) = mpsc::channel();
    let (go_on, held) = mpsc::channel::<()>();
    *mock.downloading.lock().unwrap() = Some(Box::new(move || {
        started.send(()).unwrap();
        let _ = held.recv();
    }));
    let other = fs.clone();
    let reading = spawn(move || other.read(slow, 0, 10).map(|(data, _)| data));
    wait.recv().unwrap();
    let (answer, answered) = mpsc::channel();
    let other = fs.clone();
    spawn(move || {
        let sizes = (other.getattr(slow).unwrap().size, other.getattr(quick).unwrap().size);
        let listed = other.readdir(ROOT_ID, 0, 10).unwrap().entries.len();
        let _ = answer.send((sizes, listed, other.read(quick, 0, 10).unwrap().0));
    });
    let quickly = answered.recv_timeout(Duration::from_secs(5));
    go_on.send(()).unwrap();
    assert_eq!(quickly.unwrap(), ((4, 5), 2, b"quick".to_vec()));
    assert_eq!(reading.join().unwrap().ok(), Some(b"slow".to_vec()));
}

#[test]
fn creating_a_file_that_is_there_keeps_its_contents() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"there");
    let fs = drive(core);
    let exclusive = fs.create(ROOT_ID, &name("a.txt"), How::Exclusive);
    assert!(matches!(exclusive, Err(nfsstat3::NFS3ERR_EXIST)));
    let id = create(&fs, "a.txt");
    assert_eq!(fs.getattr(id).unwrap().size, 5);
    // Also one that is not on the server yet.
    let new = create(&fs, "new.txt");
    fs.write(new, 0, b"mine").unwrap();
    assert!(fs.create(ROOT_ID, &name("new.txt"), How::Exclusive).is_err());
    assert_eq!((create(&fs, "new.txt"), fs.getattr(new).unwrap().size), (new, 4));
    fs.create(ROOT_ID, &name("a.txt"), How::Unchecked(set_size3::size(0))).unwrap();
    sleep(QUIET);
    fs.flush_idle();
    assert_eq!((contents(&mock, "a.txt"), contents(&mock, "new.txt")), (vec![], b"mine".to_vec()));
}

/// Not deleted and not replaced after all, the file still has its unsaved writes.
#[test]
fn unsaved_writes_outlive_a_refused_delete_or_rename() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    save(&core, "\\b.txt", b"b");
    let fs = drive(core);
    let id = fs.lookup(ROOT_ID, &name("a.txt")).unwrap();
    fs.write(id, 0, b"new").unwrap();
    mock.fail(true);
    assert!(fs.remove(ROOT_ID, &name("a.txt")).is_err());
    assert!(fs.rename(ROOT_ID, &name("b.txt"), ROOT_ID, &name("a.txt")).is_err());
    mock.fail(false);
    sleep(QUIET);
    fs.flush_idle();
    assert_eq!((names(&mock), contents(&mock, "a.txt")), (vec!["a.txt".into(), "b.txt".into()], b"new".to_vec()));
    // Deleted in the end, it does not come back.
    fs.write(id, 0, b"xxx").unwrap();
    fs.remove(ROOT_ID, &name("a.txt")).unwrap();
    sleep(QUIET);
    fs.flush_idle();
    assert_eq!(names(&mock), ["b.txt"]);
}

/// macOS sends "é" as an "e" and an accent.
#[test]
fn accents_may_be_spelled_either_way() {
    let (mock, core, dir) = setup();
    let source = dir.0.join("source");
    std::fs::write(&source, b"x").unwrap();
    mock.upload(None, "caf\u{e9}.txt", &source).unwrap();
    mock.upload(None, "re\u{301}sume\u{301}.txt", &source).unwrap();
    let fs = drive(core);
    let id = |n: &str| fs.lookup(ROOT_ID, &name(n)).ok();
    assert!(id("caf\u{e9}.txt").is_some() && id("caf\u{e9}.txt") == id("cafe\u{301}.txt"));
    assert!(id("re\u{301}sume\u{301}.txt").is_some() && id("re\u{301}sume\u{301}.txt") == id("r\u{e9}sum\u{e9}.txt"));
    // New ones get the spelling the other systems use.
    fs.mkdir(ROOT_ID, &name("e\u{301}te\u{301}")).unwrap();
    assert!(mock.find(None, "\u{e9}t\u{e9}").is_some());
}

/// Two files went quiet together. The second is no more in use than it was before.
#[test]
fn a_file_that_waits_for_its_turn_can_be_renamed() {
    let (mock, core, dir) = setup();
    let fs = drive(core);
    for file in ["a.txt", "b.txt"] {
        fs.write(create(&fs, file), 0, file.as_bytes()).unwrap();
    }
    let (started, wait) = mpsc::channel();
    let (go_on, held) = mpsc::channel::<()>();
    *mock.sending.lock().unwrap() = Some(Box::new(move || {
        started.send(()).unwrap();
        let _ = held.recv();
    }));
    sleep(QUIET);
    let other = fs.clone();
    let flushing = spawn(move || other.flush_idle());
    wait.recv().unwrap();
    // Should the app be killed now, both are sent at the next start.
    let notes =
        std::fs::read_dir(&dir.0).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "note"));
    assert_eq!(notes.count(), 2);
    // Whichever of the two it is that waits.
    let (renamed, done) = mpsc::channel();
    for file in ["a.txt", "b.txt"] {
        let (other, renamed) = (fs.clone(), renamed.clone());
        spawn(move || {
            other.rename(ROOT_ID, &name(file), ROOT_ID, &name(&format!("new {file}"))).unwrap();
            let _ = renamed.send(());
        });
    }
    let first = done.recv_timeout(Duration::from_secs(5));
    go_on.send(()).unwrap();
    first.unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap();
    flushing.join().unwrap();
    assert_eq!(names(&mock), ["new a.txt", "new b.txt"]);
}

/// Also what was kept of it earlier: an older save must not bring it back.
#[test]
fn a_deleted_file_stays_deleted() {
    for on_server in [false, true] {
        let (mock, core, _d) = setup();
        if on_server {
            save(&core, "\\a.txt", b"v1");
        }
        let fs = drive(core);
        fs.write(create(&fs, "a.txt"), 0, b"kept").unwrap();
        mock.fail(true);
        sleep(QUIET);
        fs.flush_idle();
        mock.fail(false);
        if on_server {
            // Deleted elsewhere, and then made again here.
            mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
            fs.core.invalidate_all();
        }
        fs.write(create(&fs, "a.txt"), 0, b"again").unwrap();
        fs.remove(ROOT_ID, &name("a.txt")).unwrap();
        fs.core.retry_unsaved();
        assert_eq!(names(&mock).len(), 0, "on the server: {on_server}");
    }
}
