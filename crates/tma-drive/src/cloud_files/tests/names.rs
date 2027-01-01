//! Names that change on the server while a program here keeps the old ones, on real folders.

use std::sync::atomic::Ordering;

use super::real::{Drive, nap, until};
use crate::backend::Backend;

pub fn text(text: &str) -> Option<String> {
    Some(text.into())
}

/// Two items swap names, which this computer hears of in one answer.
pub fn swap(drive: &Drive, one: &str, two: &str) {
    let ids = [one, two].map(|path| drive.cloud.id(path).unwrap());
    drive.cloud.down.store(true, Ordering::Relaxed);
    for (id, name) in [(0, "between"), (1, one), (0, two)] {
        assert!(drive.cloud.act(|cloud| cloud.rename(&ids[id], name)));
    }
    drive.cloud.down.store(false, Ordering::Relaxed);
}

#[test]
fn swapped_names_are_followed() {
    let files = [("a.txt", "A"), ("b.txt", "B"), ("P\\p.txt", "p"), ("Q\\q.txt", "q")];
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let ids = ["a.txt", "P\\p.txt"].map(|path| drive.cloud.id(path).unwrap());
    swap(&drive, "a.txt", "b.txt");
    swap(&drive, "P", "Q");
    let tree = drive.agree();
    assert_eq!((&tree["a.txt"], &tree["Q\\p.txt"]), (&text("B"), &text("p")));
    // An edit and a delete are of what they show.
    drive.go("edit", "b.txt", "A, longer");
    drive.go("rmdir", "P", "");
    let tree = drive.agree();
    assert_eq!((tree.len(), drive.cloud.id("Q\\p.txt").as_deref()), (4, Some(ids[1].as_str())), "{tree:?}");
    assert_eq!(String::from_utf8_lossy(&drive.cloud.item(&ids[0]).data), "A, longer");
}

/// Until the program closes its file, what is here stands for what it was, whatever has its name.
#[test]
fn swapped_names_wait_for_a_program() {
    let files = [("a.txt", "A"), ("b.txt", "B"), ("P\\p.txt", "p"), ("Q\\q.txt", "q"), ("Q\\r.txt", "r")];
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let open = ["a.txt", "P\\p.txt"];
    open.iter().for_each(|path| drop(drive.go("open", path, "")));
    swap(&drive, "a.txt", "b.txt");
    swap(&drive, "P", "Q");
    nap(4000);
    assert!(drive.at("P\\p.txt").exists() && drive.at("Q\\q.txt").exists());
    assert!(drive.move_to("b.txt", "c.txt").is_err(), "it would rename the other one");
    drive.go("write", "P\\new.txt", "beside p");
    drive.go("rm", "Q\\q.txt", "");
    nap(6000);
    open.iter().for_each(|path| drop(drive.go("close", path, "")));
    let tree = drive.agree();
    let texts = ["a.txt", "b.txt", "Q\\p.txt", "Q\\new.txt", "P\\r.txt"].map(|path| tree.get(path).cloned().flatten());
    assert_eq!(texts, ["B", "A", "p", "beside p", "r"].map(text), "{tree:?}");
    assert_eq!(tree.len(), 7, "{tree:?}");
}

/// Someone put a new document in the place of the one that is open here, which may stay open for
/// hours: the server is hardly asked.
#[test]
fn a_replaced_document_that_is_open_costs_little() {
    let files = [("a.txt", "new"), ("b.txt", "old"), ("A\\a", "a"), ("B\\b", "b"), ("C\\c", "c"), ("D\\d", "d")];
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let ids = ["a.txt", "b.txt"].map(|path| drive.cloud.id(path).unwrap());
    drive.go("open", "b.txt", "");
    assert!(drive.cloud.act(|cloud| cloud.delete(&ids[1])));
    assert!(drive.cloud.act(|cloud| cloud.rename(&ids[0], "b.txt")));
    nap(4000);
    let before = drive.cloud.listings.load(Ordering::Relaxed);
    nap(20_000);
    let asked = drive.cloud.listings.load(Ordering::Relaxed) - before;
    assert!(asked <= 5, "{asked} listings in 20 seconds");
    drive.go("close", "b.txt", "");
    until("the new one is there", 15, || !drive.at("a.txt").exists() && drive.at("b.txt").exists());
    assert_eq!(drive.agree()["b.txt"], text("new"));
}

/// What waited for a program is found again when the folder it is in is renamed here right after.
#[test]
fn what_waited_moves_with_its_folder() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "old"), ("R\\N\\d.txt", "d")]) else { return };
    drive.go("tree", "", "");
    let open = ["P\\c.txt", "R\\N\\d.txt"];
    open.iter().for_each(|path| drop(drive.go("open", path, "")));
    let ids = ["P\\c.txt", "R\\N"].map(|path| drive.cloud.id(path).unwrap());
    drive.cloud.save(&ids[0], "theirs, longer");
    assert!(drive.cloud.act(|cloud| cloud.rename(&ids[1], "M")));
    nap(4000);
    open.iter().for_each(|path| drop(drive.go("close", path, "")));
    drive.moves("P", "X");
    // Not in the moment in which the drive itself renames what is in it.
    until("it is renamed", 10, || drive.move_to("R", "Y").is_ok());
    let tree = drive.agree();
    assert_eq!((&tree["X\\c.txt"], &tree["Y\\M\\d.txt"]), (&text("theirs, longer"), &text("d")));
}

/// What was made in it under the other name shows, and what is made later.
#[test]
fn a_folder_renamed_away_and_back_is_followed() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "c")]) else { return };
    drive.go("tree", "", "");
    drive.go("open", "P\\c.txt", "");
    let folder = drive.cloud.id("P").unwrap();
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "Q")));
    nap(3000);
    drive.cloud.make("Q", "new.txt", Some("theirs"));
    drive.go("put", "P\\c.txt", "mine, longer");
    nap(3000);
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "P")));
    nap(3000);
    drive.cloud.make("P", "later.txt", Some("theirs too"));
    until("it is sent", 45, || drive.cloud.tree()["P\\c.txt"] == text("mine, longer"));
    drive.go("close", "P\\c.txt", "");
    assert_eq!(drive.agree().len(), 4);
}

/// A download that is not done had the name they gave it, until they took that back.
#[test]
fn an_edit_in_a_folder_that_could_not_be_renamed_is_sent() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "c")]) else { return };
    drive.go("tree", "", "");
    let folder = drive.cloud.id("P").unwrap();
    drive.go("write", "Q.part", "half");
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "Q.part")));
    nap(3000);
    drive.go("edit", "P\\c.txt", "mine, longer");
    nap(5000);
    assert!(drive.cloud.tree().values().all(|there| *there != text("mine, longer")), "sent before that");
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "P")));
    until("it is sent", 45, || drive.cloud.tree()["P\\c.txt"] == text("mine, longer"));
}

/// It was not shown where they moved it while it seemed deleted here.
#[test]
fn a_file_written_anew_while_they_move_it_shows_there() {
    // Before the delete is due, and just then.
    for wait in [1500, 3500] {
        let Some(drive) = Drive::new(&[("a.txt", "old"), ("B\\b.txt", "b")]) else { return };
        drive.go("tree", "", "");
        let ids = ["a.txt", "B"].map(|path| drive.cloud.id(path).unwrap());
        drive.go("rm", "a.txt", "");
        drive.cloud.save(&ids[0], "theirs, longer");
        assert!(drive.cloud.act(|cloud| cloud.move_to(&ids[0], Some(&ids[1]))));
        nap(wait);
        drive.go("write", "a.txt", "mine");
        until("theirs shows", 25, || drive.at("B\\a.txt").exists());
        let tree = drive.agree();
        let mine = tree.values().any(|there| *there == text("mine"));
        assert!(tree["B\\a.txt"] == text("theirs, longer") && mine, "{tree:?}");
    }
}

/// The deletes of the old ones still wait for the server when the new ones of their names are saved.
#[test]
fn a_save_does_not_go_into_a_deleted_file_that_was_renamed() {
    let saves = [("b.txt", "word"), ("c.txt", "temp")];
    let Some(drive) = Drive::new(&[("b.txt", "b.txt"), ("c.txt", "c.txt")]) else { return };
    drive.go("tree", "", "");
    let ids = saves.map(|(name, _)| drive.cloud.id(name).unwrap());
    drive.cloud.down.store(true, Ordering::Relaxed);
    saves.iter().for_each(|(name, _)| drop(drive.go("rm", name, "")));
    // The next try is seconds away then.
    nap(17_000);
    for (id, (name, _)) in ids.iter().zip(saves) {
        assert!(drive.cloud.act(|cloud| cloud.rename(id, &format!("old {name}"))));
        drive.cloud.make("", name, Some("theirs"));
    }
    drive.cloud.down.store(false, Ordering::Relaxed);
    for (name, how) in saves {
        until("theirs shows", 40, || drive.tell("read", name, "").as_deref() == Ok("theirs"));
        drive.tell("save", name, &format!("theirs and mine\t{how}")).unwrap();
    }
    let tree = drive.agree();
    for (name, how) in saves {
        assert_eq!((&tree[name], &tree[&format!("old {name}")]), (&text("theirs and mine"), &text(name)), "{how}");
    }
    assert_eq!(tree.len(), 4, "{tree:?}");
}

/// Someone renamed it before the delete was sent, and another one has its name now.
#[test]
fn a_file_renamed_there_while_it_was_deleted_here_shows() {
    let Some(drive) = Drive::new(&[("b.txt", "B"), ("c.txt", "C")]) else { return };
    drive.go("tree", "", "");
    let id = drive.cloud.id("b.txt").unwrap();
    drive.go("rm", "b.txt", "");
    assert!(drive.cloud.act(|cloud| cloud.rename(&id, "b-old.txt")));
    drive.cloud.make("", "b.txt", Some("theirs"));
    until("both show", 25, || drive.at("b-old.txt").exists() && drive.at("b.txt").exists());
    assert_eq!(drive.agree().len(), 3);
}

/// A download that is not done has the name until it is deleted here. The server hears of that no more
/// than of the download.
#[test]
fn a_folder_gets_its_name_once_that_is_free() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "c")]) else { return };
    drive.go("tree", "", "");
    let folder = drive.cloud.id("P").unwrap();
    drive.go("write", "Q.part", "half");
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "Q.part")));
    nap(3000);
    drive.go("edit", "P\\c.txt", "mine, longer");
    nap(3000);
    drive.go("rm", "Q.part", "");
    until("it has its name", 45, || drive.at("Q.part").is_dir());
    assert_eq!(drive.agree()["Q.part\\c.txt"], text("mine, longer"));
}

/// The folders in it are not listed again for that, but what is made in them later shows.
#[test]
fn renaming_a_folder_costs_little() {
    let paths: Vec<String> = (0..20).map(|n| format!("P\\S{n}\\c.txt")).collect();
    let files: Vec<(&str, &str)> = paths.iter().map(|path| (path.as_str(), "c")).collect();
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    nap(3000);
    let folder = drive.cloud.id("P").unwrap();
    let before = drive.cloud.listings.load(Ordering::Relaxed);
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "Q")));
    until("it has its name", 15, || drive.at("Q").exists());
    nap(4000);
    let asked = drive.cloud.listings.load(Ordering::Relaxed) - before;
    assert!(asked <= 6, "{asked} listings");
    drive.cloud.make("Q\\S7", "later.txt", Some("theirs"));
    until("what is new shows", 15, || drive.at("Q\\S7\\later.txt").exists());
}

/// Two folders swapped names, and a program keeps the second one from getting its own.
#[test]
fn a_file_does_not_move_into_the_other_folder_of_that_name() {
    let Some(drive) = Drive::new(&[("a.txt", "a"), ("P\\p.txt", "p"), ("Q\\q.txt", "q")]) else { return };
    drive.go("tree", "", "");
    let folder = drive.cloud.id("P").unwrap();
    drive.go("open", "Q\\q.txt", "");
    swap(&drive, "P", "Q");
    nap(4000);
    assert!(drive.at("P\\p.txt").exists() && drive.at("Q\\q.txt").exists(), "all or none");
    let moved = drive.move_to("a.txt", "P\\a.txt").is_ok();
    drive.go("close", "Q\\q.txt", "");
    let tree = drive.agree();
    assert_eq!(drive.cloud.id("Q").as_deref(), Some(folder.as_str()));
    assert!(!tree.contains_key("P\\a.txt") && tree.contains_key("Q\\a.txt") == moved, "{tree:?}");
}

/// The server asks for a full pass, which finds the folder renamed and what is new in it.
#[test]
fn a_full_pass_goes_on_in_a_renamed_folder() {
    let Some(drive) = Drive::new(&[("P\\S\\c.txt", "c")]) else { return };
    drive.go("tree", "", "");
    nap(3000);
    let folder = drive.cloud.id("P").unwrap();
    drive.cloud.down.store(true, Ordering::Relaxed);
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "Q")));
    drive.cloud.make("Q\\S", "new.txt", Some("theirs"));
    drive.cloud.reset.store(true, Ordering::Relaxed);
    drive.cloud.down.store(false, Ordering::Relaxed);
    until("what is new shows", 30, || drive.at("Q\\S\\new.txt").exists());
    assert!(!drive.cloud.reset.load(Ordering::Relaxed), "it asked for one");
}

/// Windows held a rename up for so long that the server went back to the old name, and then made
/// it after all.
#[test]
fn a_rename_to_the_name_it_has_on_the_server_is_made() {
    let Some(drive) = Drive::new(&[("a.txt", "a"), ("P\\p.txt", "p"), ("Q\\q.txt", "q")]) else { return };
    drive.go("tree", "", "");
    for (from, to) in [("a.txt", "b.txt"), ("P", "R")] {
        // The drive is not told.
        drive.cloud.rename(&drive.cloud.id(from).unwrap(), to).unwrap();
        drive.cloud.forget_listings();
        drive.moves(from, to);
    }
    // Another one is not taken for it.
    drive.cloud.rename(&drive.cloud.id("Q").unwrap(), "O").unwrap();
    drive.cloud.make("", "S", None);
    drive.cloud.forget_listings();
    assert!(drive.move_to("Q", "S").is_err());
    let tree = drive.agree();
    let paths: Vec<_> = tree.keys().map(String::as_str).collect();
    assert_eq!(paths, ["O", "O\\q.txt", "R", "R\\p.txt", "S", "b.txt"]);
}

/// Windows asks twice about the folder, and then refuses it.
#[test]
fn a_document_in_a_folder_that_is_not_renamed_stays_the_same_one() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "old"), ("P\\e.txt", "e")]) else { return };
    drive.go("tree", "", "");
    let id = drive.cloud.id("P\\c.txt");
    drive.go("open", "P\\e.txt", "");
    drive.go("save", "P\\c.txt", "new\ttemp");
    nap(300);
    assert!(drive.move_to("P", "S").is_err());
    drive.go("close", "P\\e.txt", "");
    until("the server went back", 20, || drive.cloud.id("P").is_some());
    drive.moves("P\\c.txt", "d.txt");
    let tree = drive.agree();
    assert_eq!(tree.keys().collect::<Vec<_>>(), ["P", "P\\e.txt", "d.txt"]);
    assert_eq!((&tree["d.txt"], drive.cloud.id("d.txt")), (&text("new"), id));
}

/// It is tried again with another case before the server went back to the old name.
#[test]
fn a_refused_rename_that_is_tried_again_keeps_what_was_saved() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "old"), ("P\\e.txt", "e")]) else { return };
    drive.go("tree", "", "");
    drive.go("open", "P\\e.txt", "");
    drive.go("save", "P\\c.txt", "new\ttemp");
    nap(300);
    assert!(drive.move_to("P", "reports").is_err());
    drive.go("close", "P\\e.txt", "");
    until("it is renamed", 20, || drive.move_to("P", "Reports").is_ok());
    let tree = drive.agree();
    assert_eq!(tree.len(), 3, "{tree:?}");
    assert_eq!(tree["Reports\\c.txt"], text("new"));
}
