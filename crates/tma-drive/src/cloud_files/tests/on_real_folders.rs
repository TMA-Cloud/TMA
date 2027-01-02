//! What only shows on a real Cloud Files folder.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::real::{Drive, nap, until};
use crate::backend::Backend;
use crate::cloud_files::cfapi::{self, Pin};
use crate::cloud_files::local;
use crate::sync_plan;

fn text(s: &str) -> Option<String> {
    Some(s.to_string())
}

/// Have an upload pass that takes seconds run: what follows happens in the middle of it.
fn start_a_long_pass(drive: &Drive) {
    drive.cloud.slow("0 big.bin", Duration::from_secs(4));
    drive.go("write", "0 big.bin", "big");
    until("the pass starts", 15, || drive.cloud.receives("0 big.bin"));
}

/// Save as Word does: the document becomes a backup, the new one takes its name.
fn save_as_word_does(drive: &Drive, path: &str, text: &str) {
    drive.go("write", "~WRD0000.tmp", text);
    drive.moves(path, "~WRL0001.tmp");
    drive.moves("~WRD0000.tmp", path);
    drive.go("rm", "~WRL0001.tmp", "");
}

#[test]
fn text_added_to_the_end_of_a_file_is_sent() {
    let Some(drive) = Drive::new(&[("a.txt", "one")]) else { return };
    assert_eq!(drive.go("read", "a.txt", ""), "one");
    drive.go("append", "a.txt", " more");
    assert_eq!(drive.agree()["a.txt"], text("one more"));
}

#[test]
fn a_drive_whose_folder_is_given_by_its_short_name_works() {
    let Some(mut drive) = Drive::new(&[("P\\a.txt", "one")]) else { return };
    let mut ask = std::process::Command::new("cmd");
    let said = ask.args(["/c", "for", "%I", "in", "(.)", "do", "@echo", "%~sI"]).current_dir(drive.at("")).output();
    let short = PathBuf::from(String::from_utf8(said.unwrap().stdout).unwrap().trim());
    if !short.to_string_lossy().contains('~') {
        println!("skipped: this disk has no short names");
        return;
    }
    drive.mounted = None;
    drive.start_at(&short);
    assert_eq!(drive.go("read", "P\\a.txt", ""), "one");
    drive.go("write", "P\\b.txt", "two");
    let tree = drive.agree();
    assert_eq!((&tree["P\\a.txt"], &tree["P\\b.txt"]), (&text("one"), &text("two")));
}

/// Windows takes it back when a program opens the file, and build 26100 after every change.
#[test]
fn a_handle_that_windows_took_back_is_opened_again_unless_the_file_changed() {
    let Some(drive) = Drive::new(&[("a.txt", "one"), ("b.txt", "two")]) else { return };
    drive.go("tree", "", "");
    drive.cloud.down.store(true, Ordering::Relaxed);
    let restamp = |file: &mut cfapi::Handle, id: &[u8]| {
        file.update(&cfapi::Update { identity: Some(id), mark_in_sync: true, ..Default::default() })
    };
    let [mut a, mut b] = ["a.txt", "b.txt"].map(|name| cfapi::Handle::open(&drive.at(name), true, true).unwrap());
    assert_eq!(drive.go("read", "a.txt", ""), "one");
    drive.go("edit", "b.txt", "mine");
    for id in [b"x\n2", b"x\n3"] {
        restamp(&mut a, id).unwrap();
        // Nor does a later step get at the edit.
        assert!(restamp(&mut b, id).is_err());
    }
    assert_eq!(local::stamp(&drive.at("a.txt")).map(|stamp| stamp.version), Some(3));
    assert!(!drive.is_synced("b.txt"));
}

#[test]
fn a_shorter_version_from_the_server_is_shown_whole() {
    let Some(drive) = Drive::new(&[]) else { return };
    // Made here, its contents never came from the server.
    let long = "long ".repeat(3000);
    drive.go("write", "a.txt", &long);
    until("it is sent", 20, || drive.is_synced("a.txt"));
    let id = drive.stamp("a.txt").unwrap();
    drive.cloud.save(&id, "short");
    assert_eq!(drive.agree()["a.txt"], text("short"));
}

/// As when a program here saved into it where it was before: nothing tells of that.
#[test]
fn a_file_that_has_another_size_on_the_server_is_shown_soon() {
    let long = "long".repeat(3000);
    let Some(drive) = Drive::new(&[("longer.txt", "old"), ("shorter.txt", &long)]) else { return };
    drive.go("list", "", "");
    nap(3000);
    for (name, now) in [("longer.txt", long.as_str()), ("shorter.txt", "new")] {
        let (id, new) = (drive.cloud.id(name).unwrap(), drive.at("").with_file_name("new"));
        std::fs::write(&new, now).unwrap();
        drive.cloud.replace(&id, name, &new, None).unwrap();
        until("it is as on the server", 20, || drive.tell("read", name, "").is_ok_and(|text| text == now));
    }
}

#[test]
fn a_backup_made_while_other_files_are_sent_does_not_take_the_new_text() {
    let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
    drive.go("edit", "a.txt", "edited");
    start_a_long_pass(&drive);
    drive.moves("a.txt", "a.txt~");
    drive.go("write", "a.txt", "newest");
    drive.go("rm", "a.txt~", "");
    let tree = drive.agree();
    assert_eq!(tree["a.txt"], text("newest"));
    assert_eq!(tree.len(), 2, "{tree:?}");
}

#[test]
fn a_file_renamed_while_others_are_sent_keeps_its_text() {
    let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
    drive.go("edit", "a.txt", "of January");
    start_a_long_pass(&drive);
    drive.moves("a.txt", "january.txt");
    drive.go("write", "a.txt", "of February");
    let tree = drive.agree();
    assert_eq!((&tree["january.txt"], &tree["a.txt"]), (&text("of January"), &text("of February")));
    assert_eq!(tree.len(), 3, "{tree:?}");
}

#[test]
fn files_swapped_while_others_are_sent_keep_their_texts() {
    let Some(drive) = Drive::new(&[("a.txt", "a"), ("b.txt", "b")]) else { return };
    let ids = ["a.txt", "b.txt"].map(|n| drive.cloud.id(n).unwrap());
    drive.go("edit", "a.txt", "first");
    drive.go("edit", "b.txt", "other");
    start_a_long_pass(&drive);
    drive.moves("a.txt", "c.txt");
    drive.moves("b.txt", "a.txt");
    drive.moves("c.txt", "b.txt");
    let tree = drive.agree();
    assert_eq!((&tree["a.txt"], &tree["b.txt"]), (&text("other"), &text("first")));
    assert_eq!(ids.map(|id| drive.cloud.item(&id).data), [b"first", b"other"]);
}

#[test]
fn an_edit_is_sent_after_a_folder_above_it_is_renamed() {
    let Some(drive) = Drive::new(&[("A\\B\\f.txt", "old"), ("A\\g.txt", "g")]) else { return };
    drive.go("edit", "A\\B\\f.txt", "edited");
    drive.moves("A", "C");
    assert_eq!(drive.agree()["C\\B\\f.txt"], text("edited"));
    // Someone else renames it while this computer is offline.
    drive.cloud.down.store(true, Ordering::Relaxed);
    drive.go("edit", "C\\B\\f.txt", "offline");
    nap(3000);
    let id = drive.cloud.id("C").unwrap();
    assert!(drive.cloud.act(|c| c.rename(&id, "D")));
    drive.cloud.down.store(false, Ordering::Relaxed);
    assert_eq!(drive.agree()["D\\B\\f.txt"], text("offline"));
}

#[test]
fn a_new_file_renamed_moved_or_deleted_while_it_is_sent_is_followed() {
    let Some(drive) = Drive::new(&[("sub\\x.txt", "x")]) else { return };
    drive.go("tree", "", "");
    for name in ["1.txt", "2.txt", "3.txt"] {
        drive.cloud.slow(name, Duration::from_secs(2));
    }
    for (name, to) in [("1.txt", Some("renamed.txt")), ("2.txt", Some("sub\\2.txt")), ("3.txt", None)] {
        drive.go("write", name, name);
        until("it is being sent", 15, || drive.cloud.receives(name));
        match to {
            Some(to) => drive.moves(name, to),
            None => drop(drive.go("rm", name, "")),
        }
    }
    let tree = drive.agree();
    let names: Vec<&str> = tree.keys().map(String::as_str).collect();
    assert_eq!(names, ["renamed.txt", "sub", "sub\\2.txt", "sub\\x.txt"]);
    assert_eq!((&tree["renamed.txt"], &tree["sub\\2.txt"]), (&text("1.txt"), &text("2.txt")));
    let sent = drive.cloud.log().iter().filter(|l| l.starts_with("upload") || l.starts_with("replace")).count();
    assert_eq!(sent, 3, "each only once: {:?}", drive.cloud.log());
}

#[test]
fn a_download_is_sent_once_it_is_whole() {
    let Some(drive) = Drive::new(&[]) else { return };
    let partial = "Unconfirmed 1.crdownload";
    drive.go("write", partial, "half");
    nap(4000);
    drive.go("append", partial, " whole");
    nap(3000);
    drive.moves(partial, "setup.zip");
    let tree = drive.agree();
    assert_eq!((tree.len(), &tree["setup.zip"]), (1, &text("half whole")));
    assert_eq!(drive.cloud.log(), ["upload setup.zip"]);
}

#[test]
fn a_document_renamed_or_deleted_right_after_a_save_is_followed() {
    let Some(drive) = Drive::new(&[("a.txt", "old"), ("b.txt", "old"), ("c.txt", "old")]) else { return };
    let ids = ["a.txt", "b.txt", "c.txt"].map(|n| drive.cloud.id(n).unwrap());
    save_as_word_does(&drive, "a.txt", "new");
    nap(500);
    drive.moves("a.txt", "z.txt");
    drive.cloud.slow("b.txt", Duration::from_secs(2));
    save_as_word_does(&drive, "b.txt", "new");
    until("it is being sent", 15, || drive.cloud.receives("b.txt"));
    drive.go("rm", "b.txt", "");
    save_as_word_does(&drive, "c.txt", "new");
    nap(300);
    save_as_word_does(&drive, "c.txt", "newer");
    let tree = drive.agree();
    let names: Vec<&str> = tree.keys().map(String::as_str).collect();
    assert_eq!(names, ["c.txt", "z.txt"]);
    assert_eq!((&tree["z.txt"], &tree["c.txt"]), (&text("new"), &text("newer")));
    assert_eq!(["z.txt", "c.txt"].map(|n| drive.cloud.id(n).unwrap()), [ids[0].clone(), ids[2].clone()]);
}

#[test]
fn after_a_conflict_the_file_goes_back_once_its_program_closes_it() {
    // Closing a file that was only read says nothing of it to the drive.
    for save in ["put", "edit"] {
        let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
        let id = drive.cloud.id("a.txt").unwrap();
        drive.go("read", "a.txt", "");
        drive.go("open", "a.txt", "");
        drive.cloud.save(&id, "theirs");
        drive.go(save, "a.txt", "mine, longer");
        until("mine is kept beside it", 30, || drive.cloud.tree().len() == 2);
        nap(4000);
        drive.go("close", "a.txt", "");
        // Windows may refuse to read it in the very moment its contents go.
        until("it goes back", 20, || drive.tell("read", "a.txt", "").as_deref() == Ok("theirs"));
        assert_eq!(drive.agree().len(), 2);
        drive.go("edit", "a.txt", "mine again");
        let tree = drive.agree();
        assert_eq!((tree.len(), &tree["a.txt"]), (2, &text("mine again")), "no second conflicted copy");
    }
}

#[test]
fn after_a_conflict_a_file_that_was_moved_elsewhere_goes() {
    for closes in [true, false] {
        let Some(drive) = Drive::new(&[("a.txt", "old"), ("B\\x.txt", "x")]) else { return };
        let (id, folder) = (drive.cloud.id("a.txt").unwrap(), drive.cloud.id("B").unwrap());
        drive.go("tree", "", "");
        drive.cloud.down.store(true, Ordering::Relaxed);
        drive.go("edit", "a.txt", "mine, longer");
        if !closes {
            drive.go("open", "a.txt", "");
        }
        nap(3000);
        drive.cloud.save(&id, "theirs");
        assert!(drive.cloud.act(|c| c.move_to(&id, Some(&folder))));
        drive.cloud.down.store(false, Ordering::Relaxed);
        until("mine is kept", 45, || drive.cloud.tree().values().any(|t| *t == text("mine, longer")));
        if !closes {
            nap(3000);
            assert_eq!(drive.go("read", "a.txt", ""), "mine, longer", "a program has it open");
            drive.go("close", "a.txt", "");
        }
        let tree = drive.agree();
        assert_eq!((tree.len(), &tree["B\\a.txt"]), (4, &text("theirs")), "{tree:?}");
        assert!(!tree.contains_key("a.txt"), "{tree:?}");
    }
}

#[test]
fn after_a_conflict_a_file_that_was_renamed_gets_its_new_name() {
    let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
    let id = drive.cloud.id("a.txt").unwrap();
    drive.go("read", "a.txt", "");
    drive.go("open", "a.txt", "");
    drive.cloud.save(&id, "theirs");
    drive.go("put", "a.txt", "mine, longer");
    until("mine is kept beside it", 30, || drive.cloud.tree().len() == 2);
    assert!(drive.cloud.act(|c| c.rename(&id, "new name.txt")));
    nap(4000);
    drive.go("close", "a.txt", "");
    let tree = drive.agree();
    assert_eq!((tree.len(), &tree["new name.txt"]), (2, &text("theirs")), "{tree:?}");
}

/// A program opens the file again before its outdated copy here is gone, and saves once more.
#[test]
fn after_a_conflict_the_next_save_does_not_replace_theirs() {
    use std::os::windows::fs::OpenOptionsExt;
    let Some(drive) = Drive::new(&[("a.txt", "old"), ("B\\x.txt", "x")]) else { return };
    let (id, folder) = (drive.cloud.id("a.txt").unwrap(), drive.cloud.id("B").unwrap());
    drive.go("tree", "", "");
    drive.cloud.down.store(true, Ordering::Relaxed);
    drive.go("edit", "a.txt", "mine, longer");
    nap(3000);
    drive.cloud.save(&id, "theirs");
    assert!(drive.cloud.act(|c| c.move_to(&id, Some(&folder))));
    *drive.cloud.listing.lock().unwrap() = Duration::from_millis(500);
    drive.cloud.down.store(false, Ordering::Relaxed);
    let started = Instant::now();
    while drive.stamp_version("a.txt") != Some(sync_plan::OUTDATED) {
        assert!(started.elapsed() < Duration::from_secs(45), "it was never given up");
        nap(5);
    }
    // Others may read and write it, but not delete it.
    let open = std::fs::OpenOptions::new().read(true).share_mode(3).open(drive.at("a.txt")).unwrap();
    *drive.cloud.listing.lock().unwrap() = Duration::ZERO;
    nap(3000);
    drive.go("edit", "a.txt", "mine again");
    drop(open);
    let tree = drive.agree();
    assert_eq!(tree["B\\a.txt"], text("theirs"), "{tree:?}");
    assert!(tree.values().any(|t| *t == text("mine again")), "{tree:?}");
}

/// Read only, it says nothing to the drive when it is closed.
#[test]
fn a_file_changed_or_renamed_while_it_is_open_catches_up() {
    use std::os::windows::fs::OpenOptionsExt;
    let Some(drive) = Drive::new(&[("a.txt", "old"), ("b.txt", "b")]) else { return };
    let ids = ["a.txt", "b.txt"].map(|name| drive.cloud.id(name).unwrap());
    let open = ["a.txt", "b.txt"].map(|name| {
        drive.go("read", name, "");
        std::fs::OpenOptions::new().read(true).share_mode(1).open(drive.at(name)).unwrap()
    });
    drive.cloud.save(&ids[0], "theirs");
    assert!(drive.cloud.act(|cloud| cloud.rename(&ids[1], "c.txt")));
    nap(4000);
    assert_eq!((drive.stamp_version("a.txt"), drive.at("b.txt").exists()), (Some(1), true));
    drop(open);
    until("they are up to date", 25, || drive.stamp_version("a.txt") == Some(2) && drive.at("c.txt").exists());
    assert_eq!(drive.agree().len(), 2);
}

/// The new file has another name, and a synced one takes the name it is sent under.
#[test]
fn a_new_file_renamed_while_it_is_sent_goes_up_once() {
    let Some(drive) = Drive::new(&[("b.txt", "b")]) else { return };
    drive.go("read", "b.txt", "");
    drive.cloud.slow("d.docx", Duration::from_secs(3));
    drive.go("write", "d.docx", "new");
    until("it is being sent", 20, || drive.cloud.receives("d.docx"));
    drive.moves("d.docx", "e.docx");
    drive.moves("b.txt", "d.docx");
    let tree = drive.agree();
    assert_eq!(tree, BTreeMap::from([("d.docx".into(), text("b")), ("e.docx".into(), text("new"))]));
}

/// The folder it is in moved, which is known here just after the edit and before that is sent.
#[test]
fn an_edit_of_a_file_moved_with_its_folder_leaves_no_copy() {
    let Some(drive) = Drive::new(&[("P\\N\\c.txt", "old")]) else { return };
    drive.go("tree", "", "");
    nap(2000);
    let folder = drive.cloud.id("P\\N").unwrap();
    drive.go("edit", "P\\N\\c.txt", "mine, longer");
    assert!(drive.cloud.act(|cloud| cloud.move_to(&folder, None)));
    // By far the longest that this takes otherwise is the minute until the server is asked again.
    until("no copy is left where it was", 25, || !drive.at("P\\N\\c.txt").exists());
    let tree = drive.agree();
    assert_eq!(tree["N\\c.txt"], text("mine, longer"));
    assert!(!tree.contains_key("P\\N\\c.txt"));
}

/// They save it and rename it: with no program in the way, which is heard of in one answer, and
/// while one has it open.
#[test]
fn a_file_saved_and_renamed_elsewhere_has_the_new_contents() {
    use std::os::windows::fs::OpenOptionsExt;
    let files = [("a.txt", "old"), ("b.txt", "old"), ("c.txt", "old"), ("d.txt", "old")];
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let ids = files.map(|(name, _)| drive.cloud.id(name).unwrap());
    for name in ["a.txt", "c.txt", "d.txt"] {
        drive.go("read", name, "");
    }
    // Allowing a rename, and not.
    let open = [("c.txt", 5), ("d.txt", 1)]
        .map(|(name, share)| std::fs::OpenOptions::new().read(true).share_mode(share).open(drive.at(name)).unwrap());
    for (id, name) in ids.iter().zip(["a2.txt", "b2.txt", "c2.txt", "d2.txt"]) {
        drive.cloud.save(id, "theirs, longer");
        assert!(drive.cloud.act(|cloud| cloud.rename(id, name)));
    }
    until("the free ones are up to date", 25, || {
        ["a2.txt", "b2.txt"].iter().all(|name| drive.at(name).exists() && drive.stamp_version(name) == Some(2))
    });
    drop(open);
    let tree = drive.agree();
    assert!(tree.len() == 4 && tree.values().all(|there| *there == text("theirs, longer")), "{tree:?}");
}

/// Windows does not rename a folder while a program has a file open in it.
#[test]
fn a_folder_renamed_while_a_file_in_it_is_open_catches_up() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "c"), ("A\\a", "a"), ("B\\b", "b"), ("C\\c", "c")]) else { return };
    drive.go("tree", "", "");
    drive.go("open", "P\\c.txt", "");
    let folder = drive.cloud.id("P").unwrap();
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "Q")));
    drive.cloud.make("Q", "new.txt", Some("theirs"));
    // Time to try, and to hear of the new file.
    nap(4000);
    assert!(drive.at("P").is_dir());
    // That may stay so for hours: the server is hardly asked.
    let before = drive.cloud.listings.load(Ordering::Relaxed);
    nap(20_000);
    let asked = drive.cloud.listings.load(Ordering::Relaxed) - before;
    assert!(asked <= 5, "{asked} listings in 20 seconds");
    drive.go("close", "P\\c.txt", "");
    let tree = drive.agree();
    assert_eq!(tree["Q\\new.txt"], text("theirs"));
}

/// Windows cannot follow the rename as a program works in the folder, and then the new name is taken.
#[test]
fn a_folder_made_with_the_new_name_of_a_renamed_one_loses_no_edit() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "old"), ("P\\d.txt", "d")]) else { return };
    drive.go("tree", "", "");
    drive.go("open", "P\\c.txt", "");
    let folder = drive.cloud.id("P").unwrap();
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "S")));
    drive.go("mkdir", "S", "");
    nap(4000);
    drive.go("edit", "P\\c.txt", "mine, longer");
    drive.go("close", "P\\c.txt", "");
    let tree = drive.agree();
    assert_eq!((&tree["S\\c.txt"], &tree["S\\d.txt"]), (&text("mine, longer"), &text("d")), "{tree:?}");
}

/// A program saves in the moment between the look at a file and marking it.
#[test]
fn an_edit_never_passes_for_what_was_sent() {
    let Some(drive) = Drive::new(&[("a.txt", "old"), ("b.txt", "old")]) else { return };
    drive.go("tree", "", "");
    let stamp = |name: &str| local::stamp(&drive.at(name)).unwrap();
    let entry = drive.cloud.list(None).unwrap().into_iter().find(|e| e.name == "b.txt").unwrap();
    let before = ["a.txt", "b.txt"].map(|name| local::snapshot(&drive.at(name)));
    drive.go("edit", "a.txt", "new text");
    drive.go("edit", "b.txt", "new text");
    assert!(local::adopt(&drive.at("a.txt"), &stamp("a.txt"), &before[0]).is_err());
    assert!(local::revert(&drive.at("b.txt"), &entry, &before[1]).is_err());
    assert!(local::refresh(&drive.at("b.txt"), &entry).is_err());
    assert!(!local::remove_synced(&drive.at("b.txt")));
    assert!(!drive.is_synced("a.txt") && !drive.is_synced("b.txt"));
    let tree = drive.agree();
    assert_eq!([&tree["a.txt"], &tree["b.txt"]], [&text("new text"), &text("new text")]);
}

/// Another program reads the file all the time, which can stop its contents from being dropped.
#[test]
fn a_file_that_does_not_go_back_is_not_taken_for_theirs() {
    let Some(mut drive) = Drive::new(&[("a.txt", "theirs")]) else { return };
    let entry = crate::backend::Entry { version: 7, ..drive.cloud.list(None).unwrap().remove(0) };
    drive.go("read", "a.txt", "");
    drive.mounted = None;
    let path = drive.at("a.txt");
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let _ = std::fs::read(&path);
                nap(1);
            }
        });
        let mut passed = None;
        for n in 0..1500 {
            if passed.is_some() || std::fs::write(&path, format!("mine {n}")).is_err() {
                continue;
            }
            let back = local::revert(&path, &entry, &local::snapshot(&path));
            let whole = cfapi::state(&path).unwrap().is_none_or(|s| !s.partial);
            let is_theirs = drive.is_synced("a.txt") && drive.stamp_version("a.txt") == Some(entry.version);
            passed = (whole && (is_theirs || back.is_ok())).then_some((n, back));
        }
        done.store(true, Ordering::Relaxed);
        assert!(passed.is_none(), "mine passes for theirs: {passed:?}");
    });
}

#[test]
fn a_new_file_that_is_replaced_while_it_is_sent_goes() {
    let Some(drive) = Drive::new(&[("b.txt", "b")]) else { return };
    drive.go("read", "b.txt", "");
    drive.cloud.slow("d.docx", Duration::from_secs(2));
    drive.go("write", "d.docx", "new");
    until("it is being sent", 20, || drive.cloud.receives("d.docx"));
    // What is being sent cannot be replaced as it is.
    drive.go("rm", "d.docx", "");
    drive.go("write", "d.docx", "newer");
    drive.moves("b.txt", "d.docx");
    let tree = drive.agree();
    assert_eq!(tree, BTreeMap::from([("d.docx".into(), text("b"))]));
}

#[test]
fn what_someone_moves_while_it_is_deleted_here_is_shown_there() {
    let Some(drive) = Drive::new(&[("a.txt", "a"), ("Z\\z.txt", "z")]) else { return };
    drive.go("tree", "", "");
    let [file, to] = ["a.txt", "Z"].map(|path| drive.cloud.id(path).unwrap());
    drive.go("rm", "a.txt", "");
    assert!(drive.cloud.act(|c| c.move_to(&file, Some(&to))));
    let tree = drive.agree();
    assert_eq!(tree.keys().collect::<Vec<_>>(), ["Z", "Z\\a.txt", "Z\\z.txt"]);
}

#[test]
fn work_in_a_folder_someone_deleted_is_sent_soon() {
    let Some(drive) = Drive::new(&[("A\\B\\f.txt", "old"), ("A\\B\\g.txt", "g"), ("A\\h.txt", "h")]) else { return };
    drive.go("tree", "", "");
    // Deleted while the edit is sent, so the listings that found its folder are remembered, once
    // those from looking through it are not.
    nap(4000);
    drive.cloud.slow("f.txt", Duration::from_secs(1));
    drive.go("edit", "A\\B\\f.txt", "edited");
    until("it is being sent", 15, || drive.cloud.receives("f.txt"));
    let id = drive.cloud.id("A").unwrap();
    assert!(drive.cloud.act(|c| c.delete(&id)));
    let tree = drive.agree();
    assert_eq!((tree.len(), &tree["A\\B\\f.txt"]), (3, &text("edited")), "{tree:?}");
}

#[test]
fn a_file_renamed_to_the_name_of_a_deleted_one_is_saved_as_itself() {
    let Some(drive) = Drive::new(&[("x.txt", "x"), ("y.txt", "y")]) else { return };
    drive.go("tree", "", "");
    let id = drive.cloud.id("y.txt");
    drive.go("rm", "x.txt", "");
    drive.moves("y.txt", "x.txt");
    drive.go("write", "x.txt.tmp", "saved");
    drive.moves("x.txt.tmp", "x.txt");
    let tree = drive.agree();
    assert_eq!((tree.len(), &tree["x.txt"]), (1, &text("saved")), "{tree:?}");
    assert_eq!(drive.cloud.id("x.txt"), id);
}

#[test]
fn a_folder_rename_windows_refuses_is_undone_on_the_server() {
    let Some(drive) = Drive::new(&[("A\\a.txt", "a"), ("A\\b.txt", "b")]) else { return };
    drive.go("tree", "", "");
    drive.go("open", "A\\a.txt", "");
    assert!(drive.move_to("A", "B").is_err());
    until("the server has its old name again", 10, || drive.cloud.id("A").is_some());
    drive.go("close", "A\\a.txt", "");
    assert!(drive.agree().contains_key("A\\a.txt"));
    drive.moves("A", "B");
    assert!(drive.agree().contains_key("B\\a.txt"));
}

#[test]
fn a_document_renamed_before_its_save_is_sent_does_not_take_a_new_one_with_it() {
    let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
    let id = drive.cloud.id("a.txt").unwrap();
    save_as_word_does(&drive, "a.txt", "of January");
    start_a_long_pass(&drive);
    drive.moves("a.txt", "january.txt");
    drive.go("write", "a.txt", "of February");
    let tree = drive.agree();
    assert_eq!((&tree["january.txt"], &tree["a.txt"]), (&text("of January"), &text("of February")));
    assert_eq!((tree.len(), drive.cloud.id("january.txt")), (3, Some(id)), "{tree:?}");
}

#[test]
fn a_file_is_freed_only_once_it_is_sent_and_closed() {
    let Some(drive) = Drive::new(&[("a.txt", "one"), ("b.txt", "two"), ("c.txt", "three")]) else { return };
    let is_here = |name: &str| !drive.state(name).partial;
    drive.go("tree", "", "");
    assert!(["a.txt", "b.txt", "c.txt"].iter().all(|n| is_here(n)));
    drive.cloud.down.store(true, Ordering::Relaxed);
    drive.go("edit", "b.txt", "not sent yet");
    drive.go("open", "c.txt", "");
    for name in ["a.txt", "b.txt", "c.txt"] {
        drive.go("attrib", name, "-P +U");
    }
    until("the space is free", 15, || !is_here("a.txt"));
    nap(4000);
    assert!(is_here("b.txt") && is_here("c.txt"));
    drive.go("close", "c.txt", "");
    drive.cloud.down.store(false, Ordering::Relaxed);
    until("the others are freed too", 60, || !is_here("b.txt") && !is_here("c.txt"));
    assert_eq!(drive.cloud.tree()["b.txt"], text("not sent yet"));
    // Opened again it is downloaded, and stays.
    assert_eq!(drive.go("read", "b.txt", ""), "not sent yet");
    nap(4000);
    assert!(is_here("b.txt") && drive.state("b.txt").pin == Pin::Unset);
}

#[test]
fn what_is_always_kept_here_is_downloaded_and_stays_up_to_date() {
    let Some(drive) = Drive::new(&[("a.txt", "one"), ("A\\B\\b.txt", "two"), ("c.txt", "three"), ("D\\d.txt", "four")])
    else {
        return;
    };
    let is_here = |path: &str| cfapi::state(&drive.at(path)).is_ok_and(|s| s.is_some_and(|s| !s.partial));
    drive.go("attrib", "a.txt", "-U +P");
    drive.go("attrib", "A", "-U +P");
    drive.go("attrib", "D", "-U +P");
    // Windows lists this one for a program, before the drive gets to it.
    drive.go("list", "D", "");
    until("they are downloaded", 40, || is_here("a.txt") && is_here("A\\B\\b.txt") && is_here("D\\d.txt"));
    assert!(!is_here("c.txt"), "nobody asked for this one");
    drive.cloud.save(&drive.cloud.id("a.txt").unwrap(), "their longer version");
    drive.cloud.make("A", "new.txt", Some("new"));
    until("what others change is too", 40, || {
        drive.stamp_version("a.txt") == Some(2) && is_here("a.txt") && is_here("A\\new.txt")
    });
    assert_eq!(drive.state("a.txt").pin, Pin::Keep);
    // Without a server, they open.
    drive.cloud.down.store(true, Ordering::Relaxed);
    assert_eq!(drive.go("read", "a.txt", ""), "their longer version");
    assert_eq!(drive.go("read", "A\\B\\b.txt", ""), "two");
}

#[test]
fn a_rename_works_at_any_length() {
    let dir = crate::core::tests::tempdir::Dir::new();
    let deep = (0..6).fold(dir.0.clone(), |at, _| at.join("d".repeat(50)));
    std::fs::create_dir_all(&deep).unwrap();
    let (from, to) = (deep.join("a.txt"), deep.join("b.txt"));
    std::fs::write(&from, "a").unwrap();
    local::rename(&from, &to).unwrap();
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "a");
    std::fs::write(&from, "another").unwrap();
    assert!(local::rename(&from, &to).is_err(), "it replaces nothing");
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "a");
}

#[test]
fn a_new_file_moved_over_a_document_and_deleted_takes_that_with_it() {
    for wait in [0, 300] {
        let Some(drive) = Drive::new(&[("a.txt", "a"), ("sub\\b.txt", "b"), ("sub\\c.txt", "c")]) else { return };
        drive.go("tree", "", "");
        save_as_word_does(&drive, "a.txt", "new");
        nap(wait);
        drive.moves("a.txt", "sub\\b.txt");
        nap(wait);
        drive.go("rm", "sub\\b.txt", "");
        let tree = drive.agree();
        assert_eq!(tree.keys().collect::<Vec<_>>(), ["sub", "sub\\c.txt"]);
    }
}

#[test]
fn what_someone_moves_elsewhere_is_not_deleted() {
    let Some(drive) = Drive::new(&[("A\\B\\b.txt", "b"), ("A\\a.txt", "a"), ("Z\\z.txt", "z")]) else { return };
    drive.go("tree", "A", "");
    let [folder, file, to] = ["A\\B", "A\\a.txt", "Z"].map(|path| drive.cloud.id(path).unwrap());
    assert!(drive.cloud.act(|c| c.move_to(&folder, Some(&to))));
    assert!(drive.cloud.act(|c| c.move_to(&file, Some(&to))));
    nap(8000);
    let tree = drive.agree();
    assert_eq!(tree.keys().collect::<Vec<_>>(), ["A", "Z", "Z\\B", "Z\\B\\b.txt", "Z\\a.txt", "Z\\z.txt"]);
}

#[test]
fn a_file_someone_deleted_goes_once_its_program_closes_it() {
    let Some(drive) = Drive::new(&[("a.txt", "a"), ("b.txt", "b")]) else { return };
    let id = drive.cloud.id("a.txt").unwrap();
    drive.go("read", "a.txt", "");
    drive.go("open", "a.txt", "");
    assert!(drive.cloud.act(|c| c.delete(&id)));
    nap(4000);
    drive.go("close", "a.txt", "");
    until("it goes", 20, || !drive.at("a.txt").exists());
    assert_eq!(drive.agree().len(), 1);
}

#[test]
fn a_file_someone_makes_in_a_folder_they_also_rename_shows_up() {
    let Some(drive) = Drive::new(&[("A\\a.txt", "a"), ("C\\c.txt", "c")]) else { return };
    drive.go("tree", "", "");
    nap(2000);
    let [a, c] = ["A", "C"].map(|path| drive.cloud.id(path).unwrap());
    // The server is asked at once about this, and about all the rest in one go a second later:
    // of one folder before its new name is known here, and of the other after.
    drive.cloud.make("", "first.txt", Some("first"));
    nap(600);
    drive.cloud.make("C", "new.txt", Some("new"));
    assert!(drive.cloud.act(|cloud| cloud.rename(&c, "D")));
    assert!(drive.cloud.act(|cloud| cloud.rename(&a, "B")));
    drive.cloud.make("B", "new.txt", Some("new"));
    // An upload may have listed the root meanwhile.
    drive.cloud.forget_listings();
    until("they show up", 20, || ["B\\new.txt", "D\\new.txt"].iter().all(|path| drive.at(path).exists()));
}

#[test]
fn a_save_made_while_the_last_one_is_sent_is_sent_too() {
    let Some(drive) = Drive::new(&[("a.txt", "old"), ("b.txt", "old")]) else { return };
    for name in ["a.txt", "b.txt"] {
        drive.cloud.slow(name, Duration::from_secs(2));
        drive.go("edit", name, "first");
        // The second waits for both saves of the first, which takes a busy computer a while.
        until("it is being sent", 45, || drive.cloud.receives(name));
        if name == "a.txt" {
            // Another file takes the name, as many editors save.
            drive.go("write", "a.txt.tmp", "second");
            drive.moves("a.txt.tmp", name);
        } else {
            save_as_word_does(&drive, name, "second");
        }
    }
    let tree = drive.agree();
    assert_eq!((&tree["a.txt"], &tree["b.txt"], tree.len()), (&text("second"), &text("second"), 2));
}

#[test]
fn a_folder_made_in_the_place_of_one_deleted_here_keeps_what_is_put_in_it() {
    let Some(drive) = Drive::new(&[("Drafts\\old.txt", "old")]) else { return };
    drive.go("tree", "", "");
    let id = drive.cloud.id("Drafts").unwrap();
    drive.go("rmdir", "Drafts", "");
    // Its delete waits a moment, in which someone gives it the name of a new folder here.
    assert!(drive.cloud.act(|c| c.rename(&id, "Final")));
    drive.go("mkdir", "Final", "");
    drive.go("write", "Final\\new.txt", "new");
    assert_eq!(drive.agree().get("Final\\new.txt"), Some(&text("new")));
}
