//! Documents just saved by writing a new file that take the place of another one, or whose own
//! place is taken, before the server has followed.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::names::text;
use super::real::{Drive, nap, until};
use super::{setup, synced};
use crate::backend::Backend;
use crate::cloud_files::cfapi;
use crate::cloud_files::worker::{QUIET, lock};

/// The text of the one that came belongs to it, not to the document that had the name.
#[test]
fn a_document_moved_over_one_that_waits_to_be_sent_keeps_its_text() {
    for (how, there) in [("temp", "saved"), ("word", "saved"), ("temp", "new"), ("temp", "deleted")] {
        let mut files = vec![("0.txt", "old"), ("5.txt", "old")];
        files.extend((there != "new").then_some(("4.txt", "old")));
        let Some(drive) = Drive::new(&files) else { return };
        drive.go("tree", "", "");
        let id = drive.cloud.id("5.txt");
        drive.cloud.slow("0.txt", Duration::from_secs(3));
        drive.tell("save", "0.txt", &format!("new 0\t{how}")).unwrap();
        match there {
            "new" => drop(drive.go("write", "4.txt", "new 4")),
            _ => drop(drive.tell("save", "4.txt", &format!("new 4\t{how}")).unwrap()),
        }
        drive.tell("save", "5.txt", &format!("new 5\t{how}")).unwrap();
        until("0 is on its way", 20, || drive.cloud.receives("0.txt"));
        if there == "deleted" {
            drive.go("rm", "4.txt", "");
        }
        drive.moves("5.txt", "4.txt");
        let tree = drive.agree();
        assert_eq!(tree.len(), 2, "{how} {there}: {tree:?}");
        assert_eq!(tree["4.txt"], text("new 5"), "{how} {there}: {:?}", drive.cloud.log());
        assert_eq!(drive.cloud.id("4.txt"), id, "{how} {there}: {:?}", drive.cloud.log());
    }
}

/// The last one is the document of that name, whichever the drive looks at first.
#[test]
fn of_two_documents_moved_to_one_name_the_last_stays() {
    let names: Vec<_> = (0..8).map(|n| (format!("a{n}.txt"), format!("b{n}.txt"))).collect();
    let mut files: Vec<(&str, &str)> = names.iter().flat_map(|(a, b)| [(a.as_str(), "a"), (b.as_str(), "b")]).collect();
    files.push(("P\\c.txt", "c"));
    for (outage, wait) in [(false, 0), (true, 600), (false, 600)] {
        let Some(drive) = Drive::new(&files) else { return };
        drive.go("tree", "", "");
        let ids: Vec<_> = names.iter().map(|(_, b)| drive.cloud.id(b)).collect();
        drive.cloud.down.store(outage, Ordering::Relaxed);
        for (name, _) in files.iter().filter(|(name, _)| *name != "P\\c.txt") {
            drive.tell("save", name, &format!("new {name}\ttemp")).unwrap();
        }
        nap(300);
        // Half of them in another folder.
        let to = |n: usize| if n < 4 { format!("x{n}.txt") } else { format!("P\\x{n}.txt") };
        names.iter().enumerate().for_each(|(n, (a, _))| drive.moves(a, &to(n)));
        nap(wait);
        names.iter().enumerate().for_each(|(n, (_, b))| drive.moves(b, &to(n)));
        drive.cloud.down.store(false, Ordering::Relaxed);
        let tree = drive.agree();
        assert_eq!(tree.len(), 10, "{outage} {wait}: {tree:?}");
        for (n, id) in ids.iter().enumerate() {
            assert_eq!(tree.get(&to(n)), Some(&text(&format!("new b{n}.txt"))), "{outage} {wait}: {tree:?}");
            assert_eq!(drive.cloud.id(&to(n)), *id, "{outage} {wait} {n}: {:?}", drive.cloud.log());
        }
    }
}

/// What it was moved over on its way goes to the trash; that one did not go along.
#[test]
fn a_document_moved_over_another_and_on_stays_itself() {
    let names: Vec<String> = (0..6).flat_map(|n| [format!("a{n}.txt"), format!("b{n}.txt")]).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    files.push(("P\\c.txt", "c"));
    for (wait, on) in [(0, "x"), (400, "P\\x")] {
        let Some(drive) = Drive::new(&files) else { return };
        drive.go("tree", "", "");
        let ids: Vec<_> = (0..6).map(|n| drive.cloud.id(&format!("b{n}.txt"))).collect();
        names.iter().for_each(|name| drop(drive.tell("save", name, &format!("new {name}\ttemp")).unwrap()));
        nap(300);
        (0..6).for_each(|n| drive.moves(&format!("b{n}.txt"), &format!("a{n}.txt")));
        nap(wait);
        (0..6).for_each(|n| drive.moves(&format!("a{n}.txt"), &format!("{on}{n}.txt")));
        let tree = drive.agree();
        assert_eq!(tree.len(), 8, "{wait}: {tree:?}");
        for (n, id) in ids.iter().enumerate() {
            let now = format!("{on}{n}.txt");
            assert_eq!(tree.get(&now), Some(&text(&format!("new b{n}.txt"))), "{wait}: {tree:?}");
            assert_eq!(drive.cloud.id(&now), *id, "{wait} {n}: {:?}", drive.cloud.log());
        }
    }
}

/// The one that was there before is not what is saved there later.
#[test]
fn a_synced_document_moved_over_a_just_moved_one_and_saved_stays_itself() {
    let names: Vec<String> = (0..6).flat_map(|n| [format!("a{n}.txt"), format!("b{n}.txt")]).collect();
    let files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let ids: Vec<_> = (0..6).map(|n| drive.cloud.id(&format!("b{n}.txt"))).collect();
    (0..6).for_each(|n| drop(drive.tell("save", &format!("a{n}.txt"), "new a\ttemp").unwrap()));
    nap(300);
    (0..6).for_each(|n| drive.moves(&format!("a{n}.txt"), &format!("x{n}.txt")));
    nap(300);
    (0..6).for_each(|n| drive.moves(&format!("b{n}.txt"), &format!("x{n}.txt")));
    (0..6).for_each(|n| drop(drive.tell("save", &format!("x{n}.txt"), "new b\ttemp").unwrap()));
    let tree = drive.agree();
    assert_eq!(tree.len(), 6, "{tree:?}");
    for (n, id) in ids.iter().enumerate() {
        assert_eq!(tree[&format!("x{n}.txt")], text("new b"));
        assert_eq!(drive.cloud.id(&format!("x{n}.txt")), *id, "{n}: {:?}", drive.cloud.log());
    }
}

/// The new file was only passing through that name.
#[test]
fn a_new_file_under_an_old_name_moved_over_another_document_leaves_both_alone() {
    let names: Vec<String> = (0..6).flat_map(|n| [format!("a{n}.txt"), format!("b{n}.txt")]).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    files.push(("P\\c.txt", "c"));
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let ids: Vec<_> = (0..6).map(|n| drive.cloud.id(&format!("a{n}.txt"))).collect();
    for n in 0..6 {
        let (a, b) = (format!("a{n}.txt"), format!("b{n}.txt"));
        drive.tell("save", &a, "new a\ttemp").unwrap();
        nap(200);
        drive.moves(&a, &format!("P\\{a}"));
        drive.go("write", &a, "another");
        nap(200);
        drive.moves(&a, &b);
    }
    let tree = drive.agree();
    assert_eq!(tree.len(), 14, "{tree:?}");
    for (n, id) in ids.iter().enumerate() {
        assert_eq!(tree.get(&format!("P\\a{n}.txt")), Some(&text("new a")), "{tree:?}");
        assert_eq!(tree.get(&format!("b{n}.txt")), Some(&text("another")), "{tree:?}");
        assert_eq!(drive.cloud.id(&format!("P\\a{n}.txt")), *id, "{n}: {:?}", drive.cloud.log());
    }
}

/// The folder that the first one waits for is made in the same pass as the rest is sent.
#[test]
fn a_document_that_passed_through_the_name_of_a_waiting_one_holds_up_nothing() {
    let Some(drive) = Drive::new(&[("0.txt", "old"), ("2.txt", "old"), ("3.txt", "old")]) else { return };
    drive.go("tree", "", "");
    let ids = (drive.cloud.id("0.txt"), drive.cloud.id("3.txt"));
    drive.cloud.down.store(true, Ordering::Relaxed);
    ["0.txt", "3.txt"].iter().for_each(|name| drop(drive.tell("save", name, &format!("new {name}\ttemp")).unwrap()));
    drive.go("mkdir", "N", "");
    nap(300);
    drive.moves("0.txt", "N\\0.txt");
    nap(300);
    drive.moves("3.txt", "0.txt");
    nap(300);
    drive.moves("0.txt", "2.txt");
    nap(300);
    drive.cloud.down.store(false, Ordering::Relaxed);
    let started = Instant::now();
    // Whoever saves it all the time does not hold that up either.
    while drive.cloud.id("N\\0.txt").is_none() {
        assert!(started.elapsed() < Duration::from_secs(9), "{:?}", drive.cloud.log());
        drive.tell("save", "2.txt", "newer\ttemp").unwrap();
        nap(2200);
    }
    let tree = drive.agree();
    assert_eq!((tree.len(), &tree["N\\0.txt"], &tree["2.txt"]), (3, &text("new 0.txt"), &text("newer")));
    assert_eq!((drive.cloud.id("N\\0.txt"), drive.cloud.id("2.txt")), ids, "{:?}", drive.cloud.log());
}

/// A program waits for its rename: only the document that had the name goes before it.
#[test]
fn a_rename_does_not_wait_for_documents_it_has_nothing_to_do_with() {
    let names: Vec<String> = (0..60).map(|n| format!("{n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    files.extend([("P\\c.txt", "c"), ("synced.txt", "synced")]);
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let ids: Vec<_> = names.iter().map(|name| drive.cloud.id(name)).collect();
    *drive.cloud.listing.lock().unwrap() = Duration::from_millis(60);
    names.iter().for_each(|name| drop(drive.tell("save", name, "new\ttemp").unwrap()));
    nap(300);
    names.iter().for_each(|name| drive.moves(name, &format!("P\\{name}")));
    let before = drive.cloud.log().len();
    until("they are followed", 20, || drive.cloud.log().len() > before);
    let asked = Instant::now();
    drive.moves("synced.txt", "59.txt");
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(4), "{took:?}");
    let tree = drive.agree();
    assert_eq!(tree["59.txt"], text("synced"));
    let now: Vec<_> = names.iter().map(|name| drive.cloud.id(&format!("P\\{name}"))).collect();
    assert_eq!(now, ids);
}

/// The document that had the name is no longer there on the server either.
#[test]
fn a_name_is_free_once_a_colleague_renamed_the_document_that_left_it() {
    let Some(drive) = Drive::new(&[("a.txt", "old"), ("b.txt", "b"), ("P\\c.txt", "c")]) else { return };
    drive.go("tree", "", "");
    let (a, b) = (drive.cloud.id("a.txt").unwrap(), drive.cloud.id("b.txt"));
    drive.tell("save", "a.txt", "new\ttemp").unwrap();
    nap(300);
    drive.moves("a.txt", "P\\a.txt");
    assert!(drive.cloud.act(|cloud| cloud.rename(&a, "theirs.txt")));
    drive.moves("b.txt", "a.txt");
    let tree = drive.agree();
    assert_eq!((&tree["a.txt"], &tree["P\\a.txt"]), (&text("b"), &text("new")), "{tree:?}");
    assert_eq!(drive.cloud.id("a.txt"), b);
}

/// Their folder has a name that the server gave to a file: they wait until it gets another one.
#[test]
fn documents_waiting_for_a_folder_cost_little_and_give_their_names_away() {
    let names: Vec<String> = (0..40).map(|n| format!("{n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    files.push(("b.txt", "b"));
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    drive.cloud.down.store(true, Ordering::Relaxed);
    names.iter().for_each(|name| drop(drive.tell("save", name, "new\ttemp").unwrap()));
    drive.go("mkdir", "N", "");
    names.iter().for_each(|name| drive.moves(name, &format!("N\\{name}")));
    drive.cloud.make("", "N", Some("theirs"));
    drive.cloud.down.store(false, Ordering::Relaxed);
    nap(15_000);
    let before = drive.cloud.listings.load(Ordering::Relaxed);
    nap(20_000);
    let asked = drive.cloud.listings.load(Ordering::Relaxed) - before;
    assert!(asked <= 30, "{asked} listings");
    drive.moves("b.txt", "0.txt");
    assert_eq!((drive.go("read", "0.txt", ""), drive.go("read", "N\\0.txt", "")), ("b".into(), "new".into()));
}

/// What is still being sent from its folder does not hold up a file that went up.
#[test]
fn a_file_just_sent_can_be_replaced_while_others_are_on_their_way() {
    let Some(drive) = Drive::new(&[("1.txt", "old"), ("2.txt", "old"), ("b.txt", "b")]) else { return };
    drive.go("tree", "", "");
    let id = drive.cloud.id("b.txt");
    drive.cloud.slow("2.txt", Duration::from_secs(3));
    ["1.txt", "2.txt"].iter().for_each(|name| drop(drive.tell("save", name, "new\ttemp").unwrap()));
    until("2 is on its way", 20, || drive.cloud.receives("2.txt"));
    assert!(drive.cloud.receives("1.txt"));
    drive.moves("b.txt", "1.txt");
    let tree = drive.agree();
    assert_eq!((tree.len(), &tree["1.txt"], &tree["2.txt"]), (2, &text("b"), &text("new")));
    assert_eq!(drive.cloud.id("1.txt"), id);
}

/// Windows tells of renames after they were made: by then a file is where the last one took it.
#[test]
fn a_file_is_the_document_it_was_before_all_its_renames() {
    let (_server, shared, dir) = setup();
    let at = |name: &str| dir.0.join(name);
    ["a.txt", "b.txt", "c.txt"].iter().for_each(|name| synced(&shared, &at(name), name, 1));
    let owner = |name: &str| shared.owner(cfapi::file_id(&at(name)).unwrap());
    // From a over b, and seen at b first; a file saved there before is another one.
    std::fs::write(at("b.txt"), "from a").unwrap();
    shared.see_document(&at("b.txt"));
    shared.see_renamed(&at("a.txt"), &at("b.txt"));
    assert_eq!(owner("b.txt"), Some(at("a.txt")));
    // On to c before any of it was told.
    std::fs::rename(at("b.txt"), at("c.txt")).unwrap();
    shared.see_renamed(&at("b.txt"), &at("c.txt"));
    assert_eq!(owner("c.txt"), Some(at("a.txt")));
    // And one that was never seen on its way.
    std::fs::write(at("a.txt"), "from b").unwrap();
    shared.see_renamed(&at("b.txt"), &at("c.txt"));
    shared.see_renamed(&at("c.txt"), &at("a.txt"));
    assert_eq!(owner("a.txt"), Some(at("b.txt")));
    // Saved on its way, by programs that write a new file.
    std::fs::write(at("c.txt"), "a, saved twice at b").unwrap();
    shared.see_renamed(&at("a.txt"), &at("b.txt"));
    shared.see_renamed(&at("b.txt.tmp"), &at("b.txt"));
    shared.see_renamed(&at("b.txt"), &at("~WRL0001.tmp"));
    shared.see_renamed(&at("~WRD0000.tmp"), &at("b.txt"));
    shared.see_renamed(&at("b.txt"), &at("c.txt"));
    assert_eq!(owner("c.txt"), Some(at("a.txt")));
    // One that came back is what it was.
    std::fs::remove_file(at("b.txt")).unwrap_or_default();
    std::fs::write(at("b.txt"), "b").unwrap();
    shared.see_document(&at("b.txt"));
    shared.see_renamed(&at("b.txt"), &at("c.txt"));
    shared.see_renamed(&at("c.txt"), &at("b.txt"));
    assert_eq!(owner("b.txt"), Some(at("b.txt")));
}

/// Neither before the server has followed the other one, nor after.
#[test]
fn a_document_is_not_where_another_took_its_place() {
    let (_server, shared, dir) = setup();
    let at = |name: &str| dir.0.join("root").join(name);
    for name in ["a.txt", "b.txt"] {
        synced(&shared, &at(name), name, 1);
        std::fs::write(at(name), name).unwrap();
        shared.see_document(&at(name));
    }
    std::fs::rename(at("a.txt"), at("x.txt")).unwrap();
    shared.see_document(&at("x.txt"));
    assert!(shared.went_elsewhere(&at("a.txt")));
    std::fs::rename(at("b.txt"), at("x.txt")).unwrap();
    assert!(!shared.went_elsewhere(&at("a.txt")));
    assert!(shared.went_elsewhere(&at("b.txt")));
    shared.see_document(&at("x.txt"));
    shared.forget_seen(&at("b.txt"));
    synced(&shared, &at("x.txt"), "b.txt", 1);
    shared.see_document(&at("x.txt"));
    assert!(!shared.went_elsewhere(&at("a.txt")));
}

/// What was seen at its old name while the server followed it is not that document.
#[test]
fn a_file_made_while_the_server_follows_a_document_is_another_one() {
    let (server, shared, _dir) = setup();
    let shared = Arc::new(shared);
    let sub = shared.root.join("sub");
    let (a, x) = (sub.join("a.txt"), sub.join("x.txt"));
    synced(&shared, &a, "a.txt", 5);
    std::fs::write(&a, "the document").unwrap();
    shared.see_document(&a);
    std::fs::rename(&a, &x).unwrap();
    let (made, seeing) = (a.clone(), shared.clone());
    *server.meanwhile.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(&made, "another").unwrap();
        seeing.see_document(&made);
    }));
    assert!(shared.follow_files(&sub), "it is not looked at once more");
    assert_eq!(server.names(Some("sub")), ["x.txt a.txt"]);
    assert!(!shared.is_from_elsewhere(&a), "{:?}", shared.seen_at(&x));
}

/// Its old name may be another document's by the time it is renamed again.
#[test]
fn a_document_the_server_has_followed_is_known_by_its_new_name() {
    let (_server, shared, _dir) = setup();
    let at = |name: &str| shared.root.join(name);
    synced(&shared, &at("a.txt"), "a.txt", 1);
    std::fs::write(at("b.txt"), "a, then b").unwrap();
    shared.see_renamed(&at("a.txt"), &at("b.txt"));
    shared.moved_here(&at("a.txt"), &at("b.txt"));
    synced(&shared, &at("a.txt"), "another", 1);
    std::fs::rename(at("b.txt"), at("c.txt")).unwrap();
    shared.see_renamed(&at("b.txt"), &at("c.txt"));
    assert_eq!(shared.owner(cfapi::file_id(&at("c.txt")).unwrap()), Some(at("b.txt")));
}

/// Windows tells of a file that left a name when another one, or itself again, is about to come there.
#[test]
fn a_document_on_its_way_back_is_not_missing() {
    let (_server, shared, _dir) = setup();
    let (a, x) = (shared.root.join("sub\\a.txt"), shared.root.join("x.txt"));
    synced(&shared, &a, "a.txt", 5);
    shared.note_missing(&a);
    shared.moved_here(&a, &x);
    shared.moved_here(&x, &a);
    std::thread::sleep(QUIET);
    shared.follow_files(&shared.root);
    assert!(lock(&shared.deletes).is_empty());
}

/// It was looked for there before it was known that this is not the one here any more.
#[test]
fn a_document_a_colleague_moved_right_after_it_was_saved_and_renamed_is_shown() {
    for wait in [0, 1000] {
        let Some(drive) = Drive::new(&[("a.txt", "old"), ("P\\c.txt", "c")]) else { return };
        drive.go("tree", "", "");
        let (a, p) = (drive.cloud.id("a.txt").unwrap(), drive.cloud.id("P").unwrap());
        drive.tell("save", "a.txt", "new\ttemp").unwrap();
        drive.moves("a.txt", "x.txt");
        nap(wait);
        assert!(drive.cloud.act(|cloud| cloud.move_to(&a, Some(&p))));
        let tree = drive.agree();
        let texts = ["P\\a.txt", "x.txt"].map(|name| tree.get(name).cloned().flatten());
        assert_eq!(texts, [Some("old".into()), Some("new".into())], "{wait}: {tree:?}");
    }
}
