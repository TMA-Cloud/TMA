//! Many files are moved one after another, as Explorer does, while others are saved: a rename holds
//! up only what it concerns.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use super::following::Over;
use super::names::text;
use super::real::{Drive, Program, until};
use super::{setup, synced};
use crate::backend::Backend;

/// Another program moves `files` one after another from A to B and back, until `meanwhile` is done.
fn while_moving(drive: &Drive, files: usize, meanwhile: impl FnOnce()) {
    let mover = Program::start();
    let (moved, is_over) = (AtomicUsize::new(0), AtomicBool::new(false));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for from_to in [["A", "B"], ["B", "A"]].iter().cycle() {
                for n in 0..files {
                    if is_over.load(Ordering::Relaxed) {
                        return;
                    }
                    let [from, to] = from_to.map(|dir| drive.at(&format!("{dir}\\{n}.txt")));
                    mover.tell(&["move", from.to_str().unwrap(), to.to_str().unwrap()]).unwrap();
                    moved.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        let _over = Over(&is_over);
        until("some are moved", 60, || moved.load(Ordering::Relaxed) > 10);
        meanwhile();
    });
}

fn with_files(files: usize) -> Option<Drive> {
    let names: Vec<String> = (0..files).map(|n| format!("A\\{n}.txt")).collect();
    let mut items: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    let others = ["B\\there.txt", "C\\word.txt", "C\\place.txt", "C\\moved.txt", "C\\theirs.txt", "C\\both.txt"];
    items.extend(others.map(|name| (name, "old")));
    let drive = Drive::new(&items)?;
    drive.go("tree", "", "");
    *drive.cloud.listing.lock().unwrap() = Duration::from_millis(60);
    Some(drive)
}

/// What is saved is on the server within seconds, however the program saves it.
#[test]
fn saves_do_not_wait_until_many_files_are_moved() {
    let files = 200;
    let Some(drive) = with_files(files) else { return };
    let ids = ["C\\word.txt", "C\\moved.txt"].map(|name| drive.cloud.id(name));
    while_moving(&drive, files, || {
        drive.tell("save", "C\\word.txt", "new\tword").unwrap();
        drive.tell("save", "C\\place.txt", "new\tplace").unwrap();
        drive.tell("save", "C\\moved.txt", "new\ttemp").unwrap();
        drive.moves("C\\moved.txt", "C\\now.txt");
        let theirs = drive.cloud.id("C\\theirs.txt").unwrap();
        drive.cloud.save(&theirs, "from a colleague");
        until("all are saved", 10, || {
            let tree = drive.cloud.tree();
            let names = ["C\\word.txt", "C\\place.txt", "C\\now.txt"];
            names.iter().all(|name| tree.get(*name) == Some(&text("new")))
        });
        until("theirs is here", 10, || drive.tell("read", "C\\theirs.txt", "") == Ok("from a colleague".into()));
    });
    let tree = drive.agree();
    assert_eq!(tree.len(), files + 6 + 3, "{tree:?}");
    assert_eq!(["C\\word.txt", "C\\now.txt"].map(|name| drive.cloud.id(name)), ids, "{:?}", drive.cloud.log());
}

/// Nor does one that has to be looked at twice, as a colleague renamed it too.
#[test]
fn a_document_renamed_on_both_sides_does_not_wait_until_many_files_are_moved() {
    let files = 200;
    let Some(drive) = with_files(files) else { return };
    while_moving(&drive, files, || {
        drive.tell("save", "C\\both.txt", "new\ttemp").unwrap();
        drive.moves("C\\both.txt", "C\\mine.txt");
        let both = drive.cloud.id("C\\both.txt").unwrap();
        assert!(drive.cloud.act(|cloud| cloud.rename(&both, "their name.txt")));
        until("mine is there", 12, || drive.cloud.tree().get("C\\mine.txt") == Some(&text("new")));
        until("theirs is here", 12, || drive.tell("read", "C\\their name.txt", "") == Ok("old".into()));
    });
    drive.agree();
}

/// What the server said before a rename is outdated for the folders that has to do with.
#[test]
fn a_rename_concerns_its_folders_and_what_is_in_it() {
    let (_server, shared, _dir) = setup();
    let at = |name: &str| shared.root.join(name);
    let count = shared.renames_so_far();
    shared.note_rename(&at("A\\sub"), &at("B\\new"));
    for (dir, concerned) in
        [("A", true), ("b", true), ("A\\sub\\deep", true), ("B\\new", true), ("C", false), ("A\\s", false)]
    {
        assert_eq!(shared.renamed_in_since(&at(dir), count), concerned, "{dir}");
        let _turn = shared.start_renaming(&at("A\\sub"), &at("B\\new"));
        assert_eq!(shared.is_renaming_in(&at(dir)), concerned, "{dir}");
    }
    assert!(!shared.renamed_in_since(&at("A"), shared.renames_so_far()));
    let renaming = shared.start_renaming(&at("A\\sub"), &at("B\\new"));
    let under = ["A", "B", "A\\sub", "C", "A\\sub\\deep"].map(|top| shared.is_renaming_under(&at(top)));
    assert_eq!(under, [true, true, true, false, false]);
    drop(renaming);
    // The one that asks does not count.
    assert!(!shared.renamed_otherwise_since(&at("A\\sub"), &at("B\\new"), count));
    assert!(shared.renamed_otherwise_since(&at("A\\sub\\x.txt"), &at("C\\x.txt"), count));
    // More than are remembered.
    (0..2000).for_each(|_| shared.note_rename(&at("A\\x"), &at("A\\y")));
    assert!(shared.renamed_in_since(&at("C"), count));
}

/// Only the folders that a document left and came to wait for what became of it.
#[test]
fn an_unanswered_question_about_a_document_holds_up_its_folders_alone() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    synced(&shared, &sub.join("a.txt"), "a.txt", 5);
    std::fs::write(sub.join("a.txt"), "saved").unwrap();
    shared.see_document(&sub.join("a.txt"));
    let other = shared.root.join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::rename(sub.join("a.txt"), other.join("a.txt")).unwrap();
    server.silence(&[Some("sub")]);
    assert!(!shared.follow_files(&sub));
    assert!(!shared.follow_files(&other));
    assert!(shared.follow_files(&shared.root));
}

/// The folder is under its new name here before Windows has renamed it.
#[test]
fn a_document_in_a_folder_being_renamed_is_followed_once_that_is_over() {
    let (server, shared, _dir) = setup();
    let at = |name: &str| shared.root.join(name);
    synced(&shared, &at("sub\\a.txt"), "a.txt", 5);
    std::fs::write(at("sub\\a.txt"), "saved").unwrap();
    shared.see_document(&at("sub\\a.txt"));
    let renaming = shared.start_renaming(&at("sub"), &at("new"));
    server.rename("sub", "new").unwrap();
    shared.moved_here(&at("sub"), &at("new"));
    assert!(!shared.follow_files(&at("new")));
    assert_eq!(shared.synced_at(&at("new\\a.txt")).unwrap().0, "a.txt");
    std::fs::rename(at("sub"), at("new")).unwrap();
    drop(renaming);
    assert!(shared.follow_files(&at("new")));
    assert_eq!(shared.synced_at(&at("new\\a.txt")).unwrap().0, "a.txt");
}

/// A folder gets the name a colleague gave it once a program's rename in it is over.
#[test]
fn a_folder_is_not_renamed_under_a_program_that_renames_something_in_it() {
    let Some(drive) = Drive::new(&[("C\\a.txt", "a"), ("C\\deep\\b.txt", "b")]) else { return };
    drive.go("tree", "", "");
    let folder = drive.cloud.id("C").unwrap();
    drive.cloud.slow("new.txt", Duration::from_secs(4));
    std::thread::scope(|scope| {
        let moving = scope.spawn(|| drive.move_to("C\\deep\\b.txt", "C\\deep\\new.txt"));
        until("the server follows", 10, || drive.cloud.id("C\\deep\\new.txt").is_some());
        assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "D")));
        assert_eq!(moving.join().unwrap(), Ok(String::new()));
    });
    let tree = drive.agree();
    assert_eq!(tree.get("D\\deep\\new.txt"), Some(&text("b")), "{tree:?}");
}

/// Reading and noting that many takes longer than the next move.
#[test]
fn a_large_folder_does_not_wait_until_many_files_are_moved_elsewhere() {
    let files = 100;
    let names: Vec<String> = (0..files).map(|n| format!("A\\{n}.txt")).collect();
    let large: Vec<String> = (0..1500).map(|n| format!("Large\\{n}.txt")).collect();
    let items: Vec<(&str, &str)> = names.iter().chain(&large).map(|name| (name.as_str(), "old")).collect();
    let Some(drive) = Drive::new(&[&items[..], &[("B\\there.txt", "old")]].concat()) else { return };
    ["", "A", "B", "Large"].iter().for_each(|dir| drop(drive.go("list", dir, "")));
    while_moving(&drive, files, || {
        let theirs = drive.cloud.id(&large[0]).unwrap();
        drive.cloud.save(&theirs, "from a colleague");
        until("theirs is here", 15, || drive.tell("read", &large[0], "") == Ok("from a colleague".into()));
    });
}

/// Listings are kept for five seconds only, less than it takes to walk down to the folder.
#[test]
fn a_slow_server_is_not_asked_for_the_same_folders_all_over() {
    let Some(drive) = Drive::new(&[("A\\B\\C\\D\\old.txt", "text")]) else { return };
    drive.go("tree", "", "");
    drive.cloud.forget_listings();
    *drive.cloud.listing.lock().unwrap() = Duration::from_secs(3);
    let renamed = drive.move_to("A\\B\\C\\D\\old.txt", "A\\B\\C\\D\\new.txt");
    *drive.cloud.listing.lock().unwrap() = Duration::ZERO;
    assert_eq!(renamed.map(drop), Ok(()));
    assert_eq!(drive.agree().get("A\\B\\C\\D\\new.txt"), Some(&text("text")));
}

/// Windows waits a minute for the answer.
#[test]
fn a_folder_that_takes_long_to_reach_is_not_shown_empty() {
    let Some(drive) = Drive::new(&[("A\\B\\one.txt", "1"), ("A\\B\\two.txt", "2")]) else { return };
    assert_eq!(drive.go("list", "A", ""), "1");
    drive.cloud.forget_listings();
    *drive.cloud.listing.lock().unwrap() = Duration::from_millis(9500);
    let listed = drive.tell("list", "A\\B", "");
    *drive.cloud.listing.lock().unwrap() = Duration::ZERO;
    assert_eq!(listed.as_deref(), Ok("2"));
}

/// The deletes of what was in the folder take longer than a listing may be relied on.
#[test]
fn a_document_saved_while_a_folder_takes_the_name_of_a_deleted_one_is_kept() {
    let paths: Vec<String> = (10..24).map(|n| format!("G\\{n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = paths.iter().map(|path| (path.as_str(), "old")).collect();
    files.extend([("G\\z", "old"), ("N\\n.txt", "n")]);
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let last = drive.cloud.id("G\\z").unwrap();
    paths.iter().for_each(|path| drive.cloud.slow(crate::paths::leaf(path), Duration::from_secs(1)));
    // While this is sent the drive hears of no changes.
    drive.cloud.slow("0 big.bin", Duration::from_secs(18));
    drive.go("write", "0 big.bin", "big");
    until("it is being sent", 15, || drive.cloud.receives("0 big.bin"));
    drive.go("rmdir", "G", "");
    std::thread::scope(|scope| {
        scope.spawn(|| drive.move_to("N", "G"));
        until("half are deleted", 20, || drive.cloud.log().iter().filter(|l| l.starts_with("delete")).count() >= 7);
        assert!(drive.cloud.save(&last, "theirs").is_some());
    });
    drive.agree();
    let item = drive.cloud.item(&last);
    assert_eq!((String::from_utf8_lossy(&item.data).as_ref(), item.trashed), ("theirs", false));
}

/// It asks three times for a folder, each time as long.
#[test]
fn a_server_that_does_not_answer_holds_a_program_up_for_a_minute_only() {
    let Some(drive) = Drive::new(&[("A\\a.txt", "a")]) else { return };
    drive.cloud.forget_listings();
    *drive.cloud.listing.lock().unwrap() = Duration::from_secs(45);
    let asked = std::time::Instant::now();
    let _ = drive.tell("list", "A", "");
    let took = asked.elapsed();
    *drive.cloud.listing.lock().unwrap() = Duration::ZERO;
    assert!(took < Duration::from_secs(65), "{took:?}");
    until("it is there after all", 60, || drive.tell("list", "A", "").as_deref() == Ok("1"));
}
