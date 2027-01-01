//! The app is killed, or the power fails, while a save is on its way.

use super::arriving::{inside, send_all, waiting};
use super::*;

/// All that is on the disk at this moment: what a process that is killed now leaves.
fn left_behind(dir: &Path) -> tempdir::Dir {
    let left = tempdir::Dir::new();
    let mut open = vec![(dir.to_path_buf(), left.0.clone())];
    while let Some((from, to)) = open.pop() {
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            let to = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                std::fs::create_dir_all(&to).unwrap();
                open.push((entry.path(), to));
            } else {
                std::fs::copy(entry.path(), &to).unwrap();
                // Started again the next day, when what is left in the staging folder is old.
                let old = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
                std::fs::File::options().write(true).open(&to).unwrap().set_modified(old).unwrap();
            }
        }
    }
    left
}

/// Start again from what was left, and send what there is to send.
fn start_again(mock: &Arc<Mock>, left: &tempdir::Dir) {
    let again = Core::new(mock.clone(), left.0.clone(), true).unwrap();
    again.recover_unsaved();
    again.retry_unsaved();
    let files = std::fs::read_dir(&left.0).unwrap().flatten().filter(|f| f.path().is_file()).count();
    assert_eq!((files, kept(left)), (0, 0), "nothing is left to send");
}

/// Kill the app in the middle of what `save` sends, before or after the server has it, and
/// start it again.
fn killed_while(mock: &Arc<Mock>, dir: &tempdir::Dir, arrived: bool, save: impl FnOnce()) {
    let (left, at, server) = (Arc::new(Mutex::new(None)), dir.0.clone(), mock.clone());
    let leave = left.clone();
    let kill: Box<dyn FnOnce() + Send> = Box::new(move || {
        *leave.lock().unwrap() = Some(left_behind(&at));
        // Whatever the rest of this process does, the server hears nothing of it.
        server.fail(true);
    });
    if arrived {
        let both = Arc::new(Mutex::new(Some(kill)));
        for hook in [&mock.uploaded, &mock.replaced] {
            let kill = both.clone();
            *hook.lock().unwrap() = Some(Box::new(move || {
                let kill = kill.lock().unwrap().take();
                if let Some(kill) = kill {
                    kill();
                }
            }));
        }
    } else {
        *mock.sending.lock().unwrap() = Some(kill);
    }
    save();
    mock.fail(false);
    let left = left.lock().unwrap().take().unwrap();
    start_again(mock, &left);
}

/// A new file arrived while a program had it open: what that adds goes into the file, whether
/// the app is killed before its turn to be sent, during it, or once the server was out of reach.
#[test]
fn an_addition_to_what_has_arrived_is_not_a_copy() {
    for killed in ["before", "during", "after"] {
        let (mock, core, dir) = waiting(false);
        let handle = core.open("\\Dir\\a.txt").unwrap();
        send_all(&mock, &core);
        core.write(&handle, 0, b"two", true, false).unwrap();
        match killed {
            "before" => core.note(&handle),
            "during" => killed_while(&mock, &dir, false, || _ = core.flush(&handle)),
            _ => {
                core.invalidate_all();
                mock.fail(true);
                mock.list_fails.store(true, Ordering::Relaxed);
                core.flush(&handle).unwrap_err();
                mock.list_fails.store(false, Ordering::Relaxed);
                mock.fail(false);
            }
        }
        if killed != "during" {
            start_again(&mock, &left_behind(&dir.0));
        }
        assert_eq!(inside(&mock, "Dir"), [("a.txt".to_string(), b"one two".to_vec())], "{killed}");
    }
}

#[test]
fn a_save_cut_off_is_sent_at_the_next_start() {
    for arrived in [false, true] {
        for there in [false, true] {
            let (mock, core, dir) = setup();
            if there {
                save(&core, "\\a.txt", b"v1");
                core.invalidate_all();
            }
            killed_while(&mock, &dir, arrived, || save_again(&core, "\\a.txt", b"mine", false));
            assert_eq!(names(&mock), ["a.txt"], "arrived: {arrived}, there: {there}");
            assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"mine");
        }
    }
}

/// An editor's temporary copy renamed over the document is that document's save.
#[test]
fn a_rename_over_a_document_cut_off_is_finished() {
    for arrived in [false, true] {
        let (mock, core, dir) = setup();
        save(&core, "\\a.docx", b"v1");
        save(&core, "\\~WRD0001.tmp", b"mine");
        killed_while(&mock, &dir, arrived, || _ = core.rename("\\~WRD0001.tmp", "\\a.docx"));
        assert_eq!(names(&mock), ["a.docx"], "arrived: {arrived}");
        assert_eq!(mock.bytes(&mock.find(None, "a.docx").unwrap()), b"mine");
    }
}

/// One conflicted copy is enough, also when nobody heard that it arrived.
#[test]
fn a_conflicted_copy_is_not_made_twice() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    let h = core.open("\\a.txt").unwrap();
    core.write(&h, 0, b"mine", false, false).unwrap();
    someone_else_saves(&mock, &id, b"theirs");
    killed_while(&mock, &dir, true, || core.cleanup(&h));
    assert_eq!((names(&mock).len(), mock.bytes(&id)), (2, b"theirs".to_vec()));
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"mine"[..]));
}

/// The answer gets lost, the program closes the file, and it is sent again.
#[test]
fn a_save_that_arrived_unheard_is_no_conflict() {
    for there in [false, true] {
        let (mock, core, dir) = setup();
        if there {
            save(&core, "\\a.txt", b"v1");
        }
        let h = core.open("\\a.txt").or_else(|_| core.create("\\a.txt", false)).unwrap();
        core.write(&h, 0, b"mine", false, false).unwrap();
        *mock.lost.lock().unwrap() = true;
        assert!(core.flush(&h).is_err());
        core.cleanup(&h);
        core.close(&h);
        core.retry_unsaved();
        assert_eq!((names(&mock), kept(&dir)), (vec!["a.txt".into()], 0), "there: {there}");
    }
}

/// Two programs save a file the server refuses: the later one never saw what the first wrote.
#[test]
fn a_failed_save_does_not_end_the_kept_one_of_another_program() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    core.invalidate_all();
    let other = core.open("\\a.txt").unwrap();
    core.write(&other, 0, b"other", false, false).unwrap();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine!", false);
    core.cleanup(&other);
    core.close(&other);
    assert_eq!(kept(&dir), 2);
}
