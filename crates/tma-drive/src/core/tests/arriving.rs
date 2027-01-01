//! New files that are only here get to the server at the very moment something is done to them.

use super::new_files::{append, refused};
use super::stay_empty::{later, touch};
use super::*;

type Setup = (Arc<Mock>, Arc<Core>, tempdir::Dir);

/// Two folders, and in the first one a new file that is only here: kept after its upload was
/// refused, or `empty`.
pub(super) fn waiting(empty: bool) -> Setup {
    let (mock, core, dir) = setup();
    core.create("\\Dir", true).unwrap();
    core.create("\\Other", true).unwrap();
    if empty {
        touch(&core, "\\Dir\\a.txt");
    } else {
        refused(&core, &mock, "\\Dir\\a.txt", b"one ");
    }
    (mock, Arc::new(core), dir)
}

/// Everything has arrived after this.
pub(super) fn send_all(mock: &Mock, core: &Core) {
    *mock.listed.lock().unwrap() = None;
    later(core, Duration::from_secs(20));
    core.retry_unsaved();
}

/// It arrives right after the server's `nth` next listing was made, which does not have it yet.
fn arrives_after_listing(mock: &Arc<Mock>, core: &Arc<Core>, nth: usize) {
    core.invalidate_all();
    let (server, sender) = (mock.clone(), core.clone());
    *mock.listed.lock().unwrap() = Some(Box::new(move || {
        if nth > 1 {
            return arrives_after_listing(&server, &sender, nth - 1);
        }
        later(&sender, Duration::from_secs(20));
        sender.retry_unsaved();
    }));
}

/// What the server has in folder `name`.
pub(super) fn inside(mock: &Mock, name: &str) -> Vec<(String, Vec<u8>)> {
    let there = mock.list(mock.find(None, name).as_deref()).unwrap();
    there.into_iter().map(|e| (e.name, mock.bytes(&e.id))).collect()
}

fn each(test: impl Fn(Setup, usize, Vec<u8>)) {
    for empty in [false, true] {
        for nth in 1..=4 {
            test(waiting(empty), nth, if empty { Vec::new() } else { b"one ".to_vec() });
        }
    }
}

#[test]
fn it_is_always_listed() {
    each(|(mock, core, _d), nth, _| {
        arrives_after_listing(&mock, &core, nth);
        for _ in 0..4 {
            let folder = core.resolve("\\Dir").unwrap().unwrap();
            assert_eq!(core.children(&folder).unwrap().len(), 1, "{nth}");
            core.invalidate_all();
        }
    });
}

#[test]
fn its_folder_is_never_empty() {
    each(|(mock, core, _d), nth, _| {
        let folder = core.open("\\Dir").unwrap();
        arrives_after_listing(&mock, &core, nth);
        for _ in 0..4 {
            assert_eq!(core.can_delete(&folder), Err(FsError::NotEmpty), "{nth}");
        }
    });
}

#[test]
fn what_is_added_does_not_replace_it() {
    each(|(mock, core, _d), nth, mut contents| {
        arrives_after_listing(&mock, &core, nth);
        append(&core, "\\Dir\\a.txt", b"two");
        send_all(&mock, &core);
        contents.extend(b"two");
        assert_eq!(inside(&mock, "Dir"), [("a.txt".to_string(), contents)], "{nth}");
    });
}

#[test]
fn it_goes_where_it_is_moved() {
    each(|(mock, core, _d), nth, contents| {
        arrives_after_listing(&mock, &core, nth);
        core.rename("\\Dir\\a.txt", "\\Other\\b.txt").unwrap();
        send_all(&mock, &core);
        assert_eq!(inside(&mock, "Dir"), [], "{nth}");
        assert_eq!(inside(&mock, "Other"), [("b.txt".to_string(), contents)], "{nth}");
    });
}

/// An editor's backup name, which the server never sees.
#[test]
fn it_is_hidden_when_it_gets_a_scratch_name() {
    each(|(mock, core, _d), nth, _| {
        arrives_after_listing(&mock, &core, nth);
        core.rename("\\Dir\\a.txt", "\\Dir\\a.tmp").unwrap();
        let there = core.children(&core.resolve("\\Dir").unwrap().unwrap()).unwrap();
        assert_eq!(there.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["a.tmp"], "{nth}");
        assert!(core.open("\\Dir\\a.txt").is_err());
    });
}

#[test]
fn it_stays_deleted() {
    each(|(mock, core, _d), nth, _| {
        arrives_after_listing(&mock, &core, nth);
        core.remove("\\Dir\\a.txt", &[]).unwrap();
        send_all(&mock, &core);
        assert_eq!(inside(&mock, "Dir"), [], "{nth}");
    });
}

/// The server would number the second of two new files of one name.
#[test]
fn a_save_waits_for_the_kept_one_that_is_on_its_way() {
    let (mock, core, _d) = waiting(false);
    let (saving, saver) = std::sync::mpsc::channel();
    let (server, other) = (mock.clone(), core.clone());
    let slowly = |ms| move || std::thread::sleep(Duration::from_millis(ms));
    *mock.sending.lock().unwrap() = Some(Box::new(move || {
        *server.sending.lock().unwrap() = Some(Box::new(slowly(600)));
        saving.send(std::thread::spawn(move || append(&other, "\\Dir\\a.txt", b"two"))).unwrap();
        slowly(300)();
    }));
    core.retry_unsaved();
    saver.recv().unwrap().join().unwrap();
    send_all(&mock, &core);
    assert_eq!(inside(&mock, "Dir"), [("a.txt".to_string(), b"one two".to_vec())]);
}

/// `remove` looks again then.
#[test]
fn what_has_arrived_since_it_was_opened_is_not_deleted_yet() {
    for empty in [false, true] {
        let (mock, core, _d) = waiting(empty);
        let handle = core.open("\\Dir\\a.txt").unwrap();
        send_all(&mock, &core);
        assert_eq!((core.delete_found(&handle), inside(&mock, "Dir").len()), (Ok(false), 1));
        core.close(&handle);
        core.remove("\\Dir\\a.txt", &[]).unwrap();
        assert_eq!(inside(&mock, "Dir"), []);
    }
}

#[test]
fn it_keeps_the_time_it_is_given() {
    let at: Timestamp = "2020-02-02T02:02:02Z".parse().unwrap();
    each(|(mock, core, _d), nth, _| {
        arrives_after_listing(&mock, &core, nth);
        core.set_time_at("\\Dir\\a.txt", at).unwrap();
        send_all(&mock, &core);
        assert_eq!(core.resolve("\\Dir\\a.txt").unwrap().unwrap().modified, at, "{nth}");
    });
}

/// The folder is renamed while a file in it is closed, whose upload is refused then.
#[test]
fn a_refused_file_follows_its_folder() {
    let (mock, core, _d) = waiting(true);
    let handle = Arc::new(core.create("\\Dir\\new.txt", false).unwrap());
    core.write(&handle, 0, b"new", false, false).unwrap();
    let (server, renamer, open) = (mock.clone(), core.clone(), handle.clone());
    *mock.sending.lock().unwrap() = Some(Box::new(move || {
        let renamed = |at: &str| open.renamed("\\Dir", at);
        renamer.rename_open("\\Dir", "\\New", 0, true, None, &renamed).unwrap();
        server.fail(true);
    }));
    core.cleanup(&handle);
    core.close(&handle);
    mock.fail(false);
    core.retry_unsaved();
    assert_eq!(names(&mock), ["New", "Other"]);
    assert_eq!(inside(&mock, "New"), [("new.txt".to_string(), b"new".to_vec())]);
}

/// The server has renamed the folder, and the drive has yet to note that.
#[test]
fn a_kept_file_is_sent_to_the_renamed_folder() {
    let (mock, core, _d) = waiting(false);
    let (sending, sender) = std::sync::mpsc::channel();
    let other = core.clone();
    *mock.renamed.lock().unwrap() = Some(Box::new(move || {
        let send = move || {
            other.invalidate_all();
            other.retry_unsaved();
        };
        sending.send(std::thread::spawn(send)).unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }));
    core.rename("\\Dir", "\\New").unwrap();
    sender.recv().unwrap().join().unwrap();
    assert_eq!(names(&mock), ["New", "Other"]);
    assert_eq!(inside(&mock, "New"), [("a.txt".to_string(), b"one ".to_vec())]);
}

/// The listing it is looked up in was made before the folder was renamed.
#[test]
fn an_old_listing_sends_nothing_to_the_top_folder() {
    let (mock, core, _d) = waiting(false);
    core.rename("\\Dir", "\\New").unwrap();
    core.invalidate_all();
    mock.rename(&mock.find(None, "New").unwrap(), "Dir").unwrap();
    core.resolve("\\Dir").unwrap().unwrap();
    mock.rename(&mock.find(None, "Dir").unwrap(), "New").unwrap();
    core.retry_unsaved();
    assert_eq!((names(&mock), inside(&mock, "New").len()), (vec!["New".to_string(), "Other".to_string()], 1));
}

/// The folder is renamed while the file is sent, and then the file is added to: before the drive
/// has heard that it arrived, or after that.
#[test]
fn a_file_sent_while_its_folder_is_renamed_is_its_own() {
    for after in [false, true] {
        let (mock, core, _d) = waiting(false);
        let handle = Arc::new(core.open("\\Dir\\a.txt").unwrap());
        let (other, open) = (core.clone(), handle.clone());
        let add = |core: &Core, handle: &Handle| {
            core.write(handle, 0, b"two", true, false).unwrap();
            core.cleanup(handle);
            core.close(handle);
        };
        *mock.uploaded.lock().unwrap() = Some(Box::new(move || {
            other.rename_open("\\Dir", "\\New", 0, true, None, &|at| open.renamed("\\Dir", at)).unwrap();
            if !after {
                add(&other, &open);
            }
        }));
        core.retry_unsaved();
        if after {
            add(&core, &handle);
        }
        core.retry_unsaved();
        assert_eq!(inside(&mock, "New"), [("a.txt".to_string(), b"one two".to_vec())], "after: {after}");
    }
}

/// Many programs make a file empty first, and it may be closed before it is written.
#[test]
fn what_is_kept_of_an_emptied_file_is_all_that_waits() {
    let (mock, core, _d) = waiting(true);
    mock.fail(true);
    append(&core, "\\Dir\\a.txt", b"mine");
    later(&core, Duration::from_secs(20));
    let node = core.resolve("\\Dir\\a.txt").unwrap().unwrap();
    assert_eq!((node.size, core.notes().len()), (4, 1));
    mock.fail(false);
    core.retry_unsaved();
    assert_eq!(inside(&mock, "Dir"), [("a.txt".to_string(), b"mine".to_vec())]);
}

/// It is still open when it has been empty for a while, and neither gets through at first.
#[test]
fn what_is_written_takes_the_place_of_the_empty_file_that_waits() {
    let (mock, core, _d) = waiting(true);
    let handle = core.open("\\Dir\\a.txt").unwrap();
    mock.fail(true);
    later(&core, Duration::from_secs(20));
    core.write(&handle, 0, b"mine", true, false).unwrap();
    core.cleanup(&handle);
    core.close(&handle);
    assert_eq!(core.notes().len(), 1);
    send_all(&mock, &core);
    mock.fail(false);
    lock(&core.unsaved.refused).clear();
    core.retry_unsaved();
    assert_eq!(inside(&mock, "Dir"), [("a.txt".to_string(), b"mine".to_vec())]);
}

/// A log file that is moved away while its program goes on writing to it.
#[test]
fn an_open_file_that_has_arrived_can_be_renamed() {
    for empty in [false, true] {
        for to in ["\\Other\\b.txt", "\\Dir\\a.tmp"] {
            let (mock, core, _d) = waiting(empty);
            let handle = core.open("\\Dir\\a.txt").unwrap();
            send_all(&mock, &core);
            let renamed = |at: &str| handle.renamed("\\Dir\\a.txt", at);
            core.rename_open("\\Dir\\a.txt", to, 0, true, Some(&handle), &renamed).unwrap();
            assert!(core.open("\\Dir\\a.txt").is_err(), "{to}, empty: {empty}");
            core.write(&handle, 0, b"two", true, false).unwrap();
            core.cleanup(&handle);
            core.close(&handle);
            let both = if empty { &b"two"[..] } else { b"one two" };
            let (folder, name) = if to.ends_with(".tmp") { ("Dir", "a.txt") } else { ("Other", "b.txt") };
            if folder == "Dir" {
                core.rename(to, "\\Dir\\a.txt").unwrap();
            }
            send_all(&mock, &core);
            assert_eq!(inside(&mock, folder), [(name.to_string(), both.to_vec())], "{to}, empty: {empty}");
            assert_eq!(inside(&mock, "Dir").len() + inside(&mock, "Other").len(), 1, "{to}, empty: {empty}");
        }
    }
}

/// It arrives while a program has it open, and the program's save does not get through at first,
/// or the drive is closed under it. The folder may have been renamed as well.
#[test]
fn what_is_added_after_it_arrived_is_saved_in_it_also_later() {
    for (empty, closes, renames) in
        [(false, false, false), (true, false, true), (false, true, true), (true, true, false)]
    {
        let (mock, core, dir) = waiting(empty);
        let handle = core.open("\\Dir\\a.txt").unwrap();
        let folder = if renames { "New" } else { "Dir" };
        send_all(&mock, &core);
        if renames {
            core.rename_open("\\Dir", "\\New", 0, true, None, &|at| handle.renamed("\\Dir", at)).unwrap();
        }
        core.write(&handle, 0, b"two", true, false).unwrap();
        mock.fail(true);
        if closes {
            core.keep(&handle);
        } else {
            core.cleanup(&handle);
            core.close(&handle);
        }
        mock.fail(false);
        let core = if closes { Arc::new(Core::new(mock.clone(), dir.0.clone(), true).unwrap()) } else { core };
        core.retry_unsaved();
        let wanted = if empty { &b"two"[..] } else { b"one two" };
        assert_eq!(inside(&mock, folder), [("a.txt".to_string(), wanted.to_vec())], "{empty} {closes} {renames}");
    }
}

/// Someone else deleted a file that is open here, and a new one is made where it was: what is
/// kept of either is no earlier save of the other.
#[test]
fn a_new_file_does_not_end_what_is_kept_of_the_one_before() {
    for (text, old_first) in [(&b""[..], true), (b"new", true), (b"", false), (b"new", false)] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"one");
        let old = core.open("\\a.txt").unwrap();
        assert_eq!(core.read(&old, 0, &mut [0; 8]), Ok(3));
        mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
        core.invalidate_all();
        let new = core.create("\\a.txt", false).unwrap();
        mock.fail(true);
        core.write(&old, 0, b", two", true, false).unwrap();
        if !text.is_empty() {
            core.write(&new, 0, text, false, false).unwrap();
        }
        for handle in if old_first { [&old, &new] } else { [&new, &old] } {
            core.cleanup(handle);
            core.close(handle);
        }
        mock.fail(false);
        send_all(&mock, &core);
        let there: Vec<_> = names(&mock).iter().map(|name| mock.bytes(&mock.find(None, name).unwrap())).collect();
        assert!(there.contains(&b"one, two".to_vec()), "{text:?} {old_first}: {there:?}");
        assert!(text.is_empty() || there.contains(&text.to_vec()), "{text:?} {old_first}: {there:?}");
    }
}

/// A kept new file is added to, and that is refused as well when someone else has made one of its
/// name: there is one conflicted copy of it, not one of each save.
#[test]
fn a_new_file_that_is_refused_twice_is_one_conflicted_copy() {
    let (mock, core, _d) = setup();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"one", false);
    let handle = core.open("\\a.txt").unwrap();
    core.write(&handle, 0, b", two", true, false).unwrap();
    mock.fail(false);
    let theirs = std::env::temp_dir().join(format!("tma-other-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&theirs, b"theirs").unwrap();
    mock.upload(None, "a.txt", &theirs).unwrap();
    std::fs::remove_file(theirs).unwrap();
    core.invalidate_all();
    mock.fail(true);
    core.cleanup(&handle);
    core.close(&handle);
    mock.fail(false);
    send_all(&mock, &core);
    assert_eq!(names(&mock).len(), 2, "{:?}", names(&mock));
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"theirs");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"one, two"[..]));
}

/// Deleted elsewhere and then here too, a changed file is gone, and nobody is told that it was
/// not there. One that was moved elsewhere gets its text.
#[test]
fn a_kept_save_of_a_file_deleted_elsewhere_can_be_deleted() {
    for moved in [false, true] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"one");
        let id = mock.find(None, "a.txt").unwrap();
        let handle = core.open("\\a.txt").unwrap();
        core.write(&handle, 0, b", two", true, false).unwrap();
        mock.fail(true);
        core.cleanup(&handle);
        core.close(&handle);
        mock.fail(false);
        if moved {
            mock.rename(&id, "b.txt").unwrap()
        } else {
            mock.delete(&id).unwrap()
        }
        core.invalidate_all();
        assert_eq!(core.remove("\\a.txt", &[]), Ok(()), "{moved}");
        send_all(&mock, &core);
        assert_eq!(names(&mock), if moved { vec!["b.txt"] } else { vec![] });
        assert!(!moved || mock.bytes(&id) == b"one, two");
    }
}

/// Someone else saves it by renaming a new file over it, so that is another file of its name,
/// and that one is renamed here while a program has the first one open.
#[test]
fn a_rename_does_not_make_it_the_file_of_someone_else() {
    for empty in [false, true] {
        let (mock, core, _d) = waiting(empty);
        let handle = core.open("\\Dir\\a.txt").unwrap();
        let _ = core.read(&handle, 0, &mut [0; 8]);
        send_all(&mock, &core);
        let folder = mock.find(None, "Dir").unwrap();
        mock.delete(&mock.find(Some(&folder), "a.txt").unwrap()).unwrap();
        let theirs = std::env::temp_dir().join(format!("tma-other-{}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&theirs, b"theirs").unwrap();
        mock.upload(Some(&folder), "a.txt", &theirs).unwrap();
        std::fs::remove_file(theirs).unwrap();
        core.invalidate_all();
        let renamed = |at: &str| handle.renamed("\\Dir\\a.txt", at);
        core.rename_open("\\Dir\\a.txt", "\\Dir\\b.txt", 0, true, Some(&handle), &renamed).unwrap();
        core.write(&handle, 0, b"mine", false, false).unwrap();
        core.cleanup(&handle);
        core.close(&handle);
        let there = inside(&mock, "Dir");
        assert!(there.contains(&("b.txt".to_string(), b"theirs".to_vec())), "{empty}: {there:?}");
        assert_eq!(there.len(), 2, "{empty}: {there:?}");
    }
}

/// Opened and closed again without a change, it is not made anew where someone else deleted it.
#[test]
fn a_deleted_file_does_not_come_back_when_it_is_closed() {
    for empty in [false, true] {
        let (mock, core, _d) = waiting(empty);
        let handle = core.open("\\Dir\\a.txt").unwrap();
        let _ = core.read(&handle, 0, &mut [0; 8]);
        send_all(&mock, &core);
        mock.delete(&mock.find(mock.find(None, "Dir").as_deref(), "a.txt").unwrap()).unwrap();
        core.invalidate_all();
        core.cleanup(&handle);
        core.close(&handle);
        send_all(&mock, &core);
        assert_eq!(inside(&mock, "Dir"), [], "{empty}");
    }
}

/// While one program keeps it open, another one gets what someone else has saved.
#[test]
fn an_open_file_that_has_arrived_is_only_shared_while_it_is_current() {
    let (mock, core, _d) = waiting(false);
    let handle = core.open("\\Dir\\a.txt").unwrap();
    assert_eq!(core.read(&handle, 0, &mut [0; 8]), Ok(4));
    assert_eq!(core.is_current(&handle, "\\Dir\\a.txt", 0), Ok(true));
    send_all(&mock, &core);
    core.invalidate_all();
    assert_eq!(core.is_current(&handle, "\\Dir\\a.txt", 0), Ok(true));
    let id = mock.find(mock.find(None, "Dir").as_deref(), "a.txt").unwrap();
    someone_else_saves(&mock, &id, b"theirs");
    core.invalidate_all();
    assert_eq!(core.is_current(&handle, "\\Dir\\a.txt", 0), Ok(false));
}

/// Someone else moves it once it has arrived, and another new file gets its name here.
#[test]
fn a_file_made_anew_is_not_what_arrived_before() {
    type Make = fn(&Core, &Mock);
    let made: [Make; 3] = [
        |core, _| touch(core, "\\Dir\\a.txt"),
        |core, mock| refused(core, mock, "\\Dir\\a.txt", b""),
        |core, mock| {
            refused(core, mock, "\\Dir\\b.txt", b"");
            core.rename("\\Dir\\b.txt", "\\Dir\\a.txt").unwrap();
        },
    ];
    for (nth, make) in made.iter().enumerate() {
        let (mock, core, _d) = waiting(false);
        send_all(&mock, &core);
        let id = mock.find(mock.find(None, "Dir").as_deref(), "a.txt").unwrap();
        mock.move_to(&id, mock.find(None, "Other").as_deref()).unwrap();
        core.invalidate_all();
        make(&core, &mock);
        let handle = core.open("\\Dir\\a.txt").unwrap();
        core.write(&handle, 0, b"new", true, false).unwrap();
        core.cleanup(&handle);
        core.close(&handle);
        assert_eq!(inside(&mock, "Dir"), [("a.txt".to_string(), b"new".to_vec())], "{nth}");
        assert_eq!(inside(&mock, "Other"), [("a.txt".to_string(), b"one ".to_vec())], "{nth}");
    }
}

/// Someone deletes the file while a program has it open: its next save is a new file at once.
#[test]
fn a_save_of_a_file_deleted_elsewhere_makes_it_anew() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    let handle = core.open("\\a.txt").unwrap();
    core.write(&handle, 0, b", new", true, false).unwrap();
    mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
    core.flush(&handle).unwrap();
    core.write(&handle, 0, b", more", true, false).unwrap();
    core.cleanup(&handle);
    core.close(&handle);
    assert_eq!(names(&mock), ["a.txt"]);
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"old, new, more");
}

/// As above, but the server does not take it at first, and another program makes a file of that
/// name meanwhile.
#[test]
fn a_save_of_a_file_deleted_elsewhere_does_not_replace_a_new_one() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    let handle = core.open("\\a.txt").unwrap();
    core.write(&handle, 0, b", mine", true, false).unwrap();
    mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
    core.invalidate_all();
    // It says that the file is gone, and takes no new one.
    let server = mock.clone();
    *mock.sending.lock().unwrap() = Some(Box::new(move || {
        let again = server.clone();
        *server.sending.lock().unwrap() = Some(Box::new(move || again.fail(true)));
    }));
    core.flush(&handle).unwrap_err();
    mock.fail(false);
    save(&core, "\\a.txt", b"another");
    core.cleanup(&handle);
    core.close(&handle);
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"another");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"old, mine"[..]));
}

/// Emptied and not closed yet, it takes the place of a file that the server has.
#[test]
fn an_emptied_file_moved_over_another_is_all_that_is_sent() {
    let (mock, core, _d) = waiting(false);
    save(&core, "\\Other\\b.txt", b"old");
    let handle = core.open("\\Dir\\a.txt").unwrap();
    core.overwrite(&handle).unwrap();
    let renamed = |at: &str| handle.renamed("\\Dir\\a.txt", at);
    core.rename_open("\\Dir\\a.txt", "\\Other\\b.txt", 0, true, Some(&handle), &renamed).unwrap();
    core.cleanup(&handle);
    core.close(&handle);
    send_all(&mock, &core);
    assert_eq!((inside(&mock, "Dir"), inside(&mock, "Other")), (vec![], vec![("b.txt".to_string(), vec![])]));
}

/// Its folder is renamed, another one gets that name, and the open file is moved there.
#[test]
fn an_open_file_is_saved_in_the_folder_it_was_moved_to() {
    let (mock, core, _d) = waiting(true);
    let handle = core.create("\\Dir\\new.txt", false).unwrap();
    let moves = [("\\Dir", "\\New"), ("\\Other", "\\Dir"), ("\\New\\new.txt", "\\Dir\\new.txt")];
    for (from, to) in moves {
        let open = from.ends_with(".txt").then_some(&handle);
        core.rename_open(from, to, 0, true, open, &|at| handle.renamed(from, at)).unwrap();
    }
    core.write(&handle, 0, b"mine", false, false).unwrap();
    core.cleanup(&handle);
    core.close(&handle);
    assert_eq!(inside(&mock, "Dir"), [("new.txt".to_string(), b"mine".to_vec())]);
}

/// Someone else saves it after that: what the program saves goes beside theirs.
#[test]
fn what_was_read_before_it_arrived_does_not_replace_a_newer_save() {
    let (mock, core, _d) = waiting(false);
    let handle = core.open("\\Dir\\a.txt").unwrap();
    assert_eq!(core.read(&handle, 0, &mut [0; 8]), Ok(4));
    send_all(&mock, &core);
    let dir = mock.find(None, "Dir");
    someone_else_saves(&mock, &mock.find(dir.as_deref(), "a.txt").unwrap(), b"theirs");
    core.invalidate_all();
    let renamed = |at: &str| handle.renamed("\\Dir\\a.txt", at);
    core.rename_open("\\Dir\\a.txt", "\\Dir\\b.txt", 0, true, Some(&handle), &renamed).unwrap();
    core.write(&handle, 0, b"two", true, false).unwrap();
    core.cleanup(&handle);
    core.close(&handle);
    let mut there: Vec<_> = inside(&mock, "Dir").into_iter().map(|(_, data)| data).collect();
    there.sort();
    assert_eq!(there, [b"one two".to_vec(), b"theirs".to_vec()]);
}

/// Its text arrives after a program has emptied it, and before that closes it.
#[test]
fn a_file_emptied_before_it_arrived_stays_empty() {
    for rename in [false, true] {
        let (mock, core, _d) = waiting(false);
        let handle = core.open("\\Dir\\a.txt").unwrap();
        core.overwrite(&handle).unwrap();
        send_all(&mock, &core);
        if rename {
            let renamed = |at: &str| handle.renamed("\\Dir\\a.txt", at);
            core.rename_open("\\Dir\\a.txt", "\\Dir\\b.txt", 0, true, Some(&handle), &renamed).unwrap();
        }
        core.cleanup(&handle);
        core.close(&handle);
        send_all(&mock, &core);
        let name = if rename { "b.txt" } else { "a.txt" };
        assert_eq!(inside(&mock, "Dir"), [(name.to_string(), Vec::new())]);
    }
}

/// A log file that is moved away before it could be sent, or whose folder is, while its program
/// goes on writing to it. Uploads work again before the program has written, after that, or later.
#[test]
fn a_kept_file_renamed_while_it_is_open_is_sent_once() {
    for (from, to, at) in [("\\Dir\\a.txt", "\\Dir\\b.txt", "\\Dir\\b.txt"), ("\\Dir", "\\New", "\\New\\a.txt")] {
        for works in 0..3 {
            let (mock, core, _d) = waiting(false);
            mock.fail(works > 0);
            let handle = core.open("\\Dir\\a.txt").unwrap();
            let renamed = |at: &str| handle.renamed(from, at);
            // The server renames folders, whatever it says to uploads.
            mock.fail(false);
            core.rename_open(from, to, 0, true, (from != "\\Dir").then_some(&handle), &renamed).unwrap();
            mock.fail(works > 0);
            core.write(&handle, 0, b"two", true, false).unwrap();
            core.cleanup(&handle);
            core.close(&handle);
            if works == 2 {
                core.retry_unsaved();
            }
            mock.fail(false);
            lock(&core.unsaved.refused).clear();
            core.retry_unsaved();
            let folder = paths::leaf(&paths::parent(at).unwrap()).to_string();
            let wanted = (paths::leaf(at).to_string(), b"one two".to_vec());
            assert_eq!(inside(&mock, &folder), [wanted], "{to}, {works}");
        }
    }
}

/// It arrives between the look for it and the rename.
#[test]
fn an_open_file_that_arrives_as_it_is_renamed_goes_along() {
    each(|(mock, core, _d), nth, contents| {
        let handle = core.open("\\Dir\\a.txt").unwrap();
        arrives_after_listing(&mock, &core, nth);
        let renamed = |at: &str| handle.renamed("\\Dir\\a.txt", at);
        core.rename_open("\\Dir\\a.txt", "\\Other\\b.txt", 0, true, Some(&handle), &renamed).unwrap();
        core.cleanup(&handle);
        core.close(&handle);
        send_all(&mock, &core);
        assert_eq!(inside(&mock, "Dir"), [], "{nth}");
        assert_eq!(inside(&mock, "Other"), [("b.txt".to_string(), contents)], "{nth}");
    });
}

/// The folder is renamed while a program's own save into it is sent. An editor saves again then.
#[test]
fn a_file_saved_while_its_folder_is_renamed_is_its_programs_own() {
    let (mock, core, _d) = waiting(true);
    let handle = Arc::new(core.create("\\Dir\\new.txt", false).unwrap());
    core.write(&handle, 0, b"one", false, false).unwrap();
    let (other, open) = (core.clone(), handle.clone());
    *mock.uploaded.lock().unwrap() = Some(Box::new(move || {
        other.rename_open("\\Dir", "\\New", 0, true, None, &|at| open.renamed("\\Dir", at)).unwrap();
    }));
    core.cleanup(&handle);
    core.close(&handle);
    save(&core, "\\New\\new.tmp", b"two");
    core.rename("\\New\\new.tmp", "\\New\\new.txt").unwrap();
    assert_eq!(inside(&mock, "New"), [("new.txt".to_string(), b"two".to_vec())]);
}

/// The folder is renamed while the kept save is sent, and a program saves the file there.
#[test]
fn a_save_waits_for_the_kept_one_also_in_a_renamed_folder() {
    let (mock, core, _d) = waiting(false);
    let (saving, saver) = std::sync::mpsc::channel();
    let (server, other) = (mock.clone(), core.clone());
    let slowly = |ms| move || std::thread::sleep(Duration::from_millis(ms));
    *mock.sending.lock().unwrap() = Some(Box::new(move || {
        other.rename("\\Dir", "\\New").unwrap();
        *server.sending.lock().unwrap() = Some(Box::new(slowly(600)));
        saving.send(std::thread::spawn(move || append(&other, "\\New\\a.txt", b"two"))).unwrap();
        slowly(300)();
    }));
    core.retry_unsaved();
    saver.recv().unwrap().join().unwrap();
    send_all(&mock, &core);
    assert_eq!(inside(&mock, "New"), [("a.txt".to_string(), b"one two".to_vec())]);
}
