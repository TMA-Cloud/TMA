//! Folders that are renamed, replaced or made anew, on real ones.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::names::{swap, text};
use super::real::{Drive, Program, nap, until};
use super::stress::Dice;
use crate::backend::Backend;
use crate::cloud_files::{cfapi, local};
use crate::sync_plan::Stamp;

/// The delete of the old one still waits when the new one of its name is here.
#[test]
fn a_save_in_a_folder_that_took_a_deleted_ones_name_is_sent() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "c")]) else { return };
    drive.go("tree", "", "");
    let old = drive.cloud.id("P").unwrap();
    drive.go("rmdir", "P", "");
    assert!(drive.cloud.act(|cloud| cloud.rename(&old, "P old")));
    drive.cloud.make("", "P", None);
    drive.cloud.make("P", "x.txt", Some("theirs"));
    until("theirs shows", 25, || drive.tell("read", "P\\x.txt", "").as_deref() == Ok("theirs"));
    drive.go("write", "P\\new.txt", "mine");
    assert_eq!(drive.agree()["P\\new.txt"], text("mine"));
}

/// Each save is marked synced once its program lets go, which concerns one folder only.
#[test]
fn saving_an_open_document_costs_little() {
    let paths: Vec<String> = (0..20).map(|n| format!("S{n}\\c.txt")).collect();
    let mut files: Vec<(&str, &str)> = paths.iter().map(|path| (path.as_str(), "c")).collect();
    files.push(("a.txt", "a"));
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    nap(4000);
    let before = drive.cloud.listings.load(Ordering::Relaxed);
    for n in 0..2 {
        drive.go("open", "a.txt", "");
        drive.go("put", "a.txt", &format!("saved {n}"));
        until("it is sent", 25, || drive.cloud.tree()["a.txt"] == text(&format!("saved {n}")));
        nap(1000);
        drive.go("close", "a.txt", "");
        until("it is marked", 45, || drive.is_synced("a.txt"));
    }
    nap(3000);
    let asked = drive.cloud.listings.load(Ordering::Relaxed) - before;
    assert!(asked <= 20, "{asked} listings");
}

/// A program renames a folder while all are being listed, some of those in it still to come.
#[test]
fn a_folder_renamed_during_a_full_pass_shows_what_is_new_in_it() {
    let paths: Vec<String> = (0..8).map(|n| format!("P\\S{n}\\c.txt")).collect();
    let files: Vec<(&str, &str)> = paths.iter().map(|path| (path.as_str(), "c")).collect();
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    nap(3000);
    drive.cloud.down.store(true, Ordering::Relaxed);
    (0..8).for_each(|n| drop(drive.cloud.make(&format!("P\\S{n}"), "new.txt", Some("theirs"))));
    *drive.cloud.listing.lock().unwrap() = Duration::from_millis(300);
    drive.cloud.reset.store(true, Ordering::Relaxed);
    drive.cloud.down.store(false, Ordering::Relaxed);
    until("some are listed", 30, || (0..8).any(|n| drive.at(&format!("P\\S{n}\\new.txt")).exists()));
    drive.moves("P", "Q");
    *drive.cloud.listing.lock().unwrap() = Duration::ZERO;
    until("all show", 40, || (0..8).all(|n| drive.at(&format!("Q\\S{n}\\new.txt")).exists()));
}

/// The two folders swapped names, and a program keeps them from following: the other one has an
/// `N` too.
#[test]
fn a_new_folder_is_made_in_the_one_it_is_in() {
    let Some(drive) = Drive::new(&[("P\\p.txt", "p"), ("Q\\N\\q.txt", "q")]) else { return };
    drive.go("tree", "", "");
    drive.go("open", "P\\p.txt", "");
    swap(&drive, "P", "Q");
    nap(4000);
    drive.go("mkdir", "P\\N", "");
    drive.go("write", "P\\N\\mine.txt", "mine");
    nap(5000);
    drive.go("close", "P\\p.txt", "");
    let tree = drive.agree();
    assert_eq!(tree.get("Q\\N\\mine.txt"), Some(&text("mine")), "{tree:?}");
    assert_eq!(tree.len(), 7, "{tree:?}");
}

/// Within the seconds that a listing is used again.
#[test]
fn a_folder_deleted_and_made_anew_there_shows_what_it_has_now() {
    let Some(drive) = Drive::new(&[("P\\old.txt", "old")]) else { return };
    drive.go("tree", "", "");
    let old = drive.cloud.id("P").unwrap();
    assert!(drive.cloud.act(|cloud| cloud.delete(&old)));
    drive.cloud.make("", "P", None);
    drive.cloud.make("P", "new.txt", Some("new"));
    until("the new one shows", 25, || drive.tell("read", "P\\new.txt", "").as_deref() == Ok("new"));
    assert_eq!(drive.agree().len(), 2);
}

/// They moved it into a folder while it seemed deleted here, and then renamed that.
#[test]
fn a_file_moved_into_a_folder_that_is_renamed_shows() {
    let Some(drive) = Drive::new(&[("a.txt", "old"), ("P\\p.txt", "p")]) else { return };
    drive.go("tree", "", "");
    let ids = ["a.txt", "P"].map(|path| drive.cloud.id(path).unwrap());
    drive.go("rm", "a.txt", "");
    drive.cloud.save(&ids[0], "theirs, longer");
    assert!(drive.cloud.act(|cloud| cloud.move_to(&ids[0], Some(&ids[1]))));
    nap(2500);
    drive.go("write", "a.txt", "mine");
    assert!(drive.cloud.act(|cloud| cloud.rename(&ids[1], "Q")));
    until("theirs shows", 40, || drive.at("Q\\a.txt").exists());
    assert_eq!(drive.agree()["Q\\a.txt"], text("theirs, longer"));
}

#[test]
fn a_file_deleted_in_a_folder_that_is_renamed_stays_deleted() {
    let Some(drive) = Drive::new(&[("P\\a.txt", "old"), ("P\\b.txt", "b")]) else { return };
    drive.go("tree", "", "");
    drive.go("rm", "P\\a.txt", "");
    drive.moves("P", "Q");
    drive.go("mkdir", "P", "");
    drive.go("write", "P\\a.txt", "new");
    let tree = drive.agree();
    assert_eq!((tree.len(), &tree["P\\a.txt"], &tree["Q\\b.txt"]), (4, &text("new"), &text("b")), "{tree:?}");
}

/// Windows moves nothing from the cloud into a folder that is not there yet.
#[test]
fn a_file_can_be_moved_into_a_folder_made_just_now() {
    let Some(drive) = Drive::new(&[("a.txt", "a"), ("b.txt", "b"), ("P\\p.txt", "p")]) else { return };
    drive.go("tree", "", "");
    let ids = ["a.txt", "b.txt", "P"].map(|path| drive.cloud.id(path).unwrap());
    drive.go("mkdir", "N", "");
    drive.moves("a.txt", "N\\a.txt");
    drive.go("mkdir", "N\\M", "");
    drive.go("mkdir", "N\\M\\K", "");
    drive.moves("b.txt", "N\\M\\K\\b.txt");
    drive.moves("P", "N\\M\\P");
    let tree = drive.agree();
    let there = ["N\\a.txt", "N\\M\\K\\b.txt", "N\\M\\P"].map(|path| drive.cloud.id(path));
    assert_eq!((tree.len(), there), (7, ids.map(Some)), "{tree:?}");
}

/// It was not looked at while the folder around it had another name on the server.
#[test]
fn what_is_new_deep_in_a_folder_shows_once_that_is_renamed() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "c"), ("P\\S\\d.txt", "d")]) else { return };
    drive.go("tree", "", "");
    drive.go("open", "P\\c.txt", "");
    let folder = drive.cloud.id("P").unwrap();
    assert!(drive.cloud.act(|cloud| cloud.rename(&folder, "Q")));
    nap(3000);
    drive.cloud.make("Q\\S", "new.txt", Some("theirs"));
    nap(4000);
    drive.go("close", "P\\c.txt", "");
    until("it has its name", 45, || drive.at("Q").exists());
    // At once, not only at the next look for what was refused.
    until("it shows", 6, || drive.at("Q\\S\\new.txt").exists());
}

/// It is not a save of the file of that name which was in the deleted folder.
#[test]
fn a_new_file_does_not_go_into_the_one_of_a_deleted_folder() {
    // They make a new folder, or give another one that is open here the name; also once the
    // server is back, seconds before the delete is tried again.
    for (another, outage) in [(false, false), (true, false), (false, true)] {
        let Some(drive) = Drive::new(&[("P\\c.txt", "old"), ("R\\x.txt", "theirs")]) else { return };
        drive.go("tree", "", "");
        let ids = ["P\\c.txt", "P", "R"].map(|path| drive.cloud.id(path).unwrap());
        drive.cloud.down.store(outage, Ordering::Relaxed);
        drive.go("rmdir", "P", "");
        if outage {
            nap(17_000);
        }
        assert!(drive.cloud.act(|cloud| cloud.rename(&ids[1], "P old")));
        if another {
            assert!(drive.cloud.act(|cloud| cloud.rename(&ids[2], "P")));
        } else {
            drive.cloud.make("", "P", None);
            drive.cloud.make("P", "x.txt", Some("theirs"));
        }
        drive.cloud.down.store(false, Ordering::Relaxed);
        until("theirs shows", 40, || drive.tell("read", "P\\x.txt", "").as_deref() == Ok("theirs"));
        drive.go("write", "P\\c.txt", "mine, longer");
        let tree = drive.agree();
        assert_eq!(tree.get("P\\c.txt"), Some(&text("mine, longer")), "{another} {outage}: {tree:?}");
        assert_eq!(drive.cloud.item(&ids[0]).data, b"old", "{another} {outage}");
    }
}

/// Not even while a document is open that was saved a moment ago, and other saves go on.
#[test]
fn moving_into_a_folder_made_just_now_is_quick() {
    let names: Vec<String> = (0..10).map(|n| format!("f{n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "f")).collect();
    files.push(("a.txt", "a"));
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    drive.tell("save", "a.txt", "saved\tword").unwrap();
    drive.go("open", "a.txt", "");
    drive.go("write", "new.txt", "new");
    let started = Instant::now();
    drive.go("mkdir", "N", "");
    names.iter().for_each(|name| drive.moves(name, &format!("N\\{name}")));
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "{took:?}");
    until("the others are sent", 15, || {
        let there = drive.cloud.tree();
        there.contains_key("new.txt") && there["a.txt"] == text("saved")
    });
    drive.go("close", "a.txt", "");
    assert_eq!(drive.agree().len(), 13);
}

#[test]
fn a_folder_filled_and_renamed_at_once_has_only_its_new_name() {
    let Some(drive) = Drive::new(&[("a.txt", "a"), ("b.txt", "b")]) else { return };
    drive.go("tree", "", "");
    let id = drive.cloud.id("a.txt").unwrap();
    drive.go("mkdir", "N", "");
    drive.moves("a.txt", "N\\a.txt");
    drive.moves("N", "M");
    drive.go("mkdir", "K", "");
    drive.moves("b.txt", "K\\b.txt");
    drive.moves("K\\b.txt", "b.txt");
    drive.go("rmdir", "K", "");
    let tree = drive.agree();
    assert_eq!((tree.len(), drive.cloud.id("M\\a.txt")), (3, Some(id)), "{tree:?}");
}

/// Without the server it is refused, and nothing is lost.
#[test]
fn moving_into_a_new_folder_in_an_outage_is_refused_at_once() {
    let Some(drive) = Drive::new(&[("a.txt", "a")]) else { return };
    drive.go("tree", "", "");
    drive.cloud.down.store(true, Ordering::Relaxed);
    drive.go("mkdir", "N", "");
    let started = Instant::now();
    assert!(drive.move_to("a.txt", "N\\a.txt").is_err());
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    drive.cloud.down.store(false, Ordering::Relaxed);
    assert_eq!(drive.agree().len(), 2);
    drive.moves("a.txt", "N\\a.txt");
}

/// "Always keep on this device" was asked for during an outage.
#[test]
fn what_is_to_be_kept_here_is_found_in_a_renamed_folder() {
    let Some(drive) = Drive::new(&[("P\\S\\a.txt", "a")]) else { return };
    drive.go("list", "", "");
    drive.go("list", "P", "");
    drive.go("list", "P\\S", "");
    drive.cloud.down.store(true, Ordering::Relaxed);
    drive.go("attrib", "P\\S\\a.txt", "+P");
    nap(4000);
    drive.cloud.down.store(false, Ordering::Relaxed);
    drive.moves("P", "Q");
    until("it is here", 40, || !drive.state("Q\\S\\a.txt").partial);
}

/// Replaced and deleted, which Windows does not ask the drive about.
#[test]
fn a_document_deleted_just_before_its_folder_is_renamed_stays_deleted() {
    let Some(drive) = Drive::new(&[("P\\a.txt", "a"), ("P\\b.txt", "b")]) else { return };
    drive.go("tree", "", "");
    drive.go("write", "P\\x.tmp", "new");
    drive.moves("P\\x.tmp", "P\\a.txt");
    drive.go("rm", "P\\a.txt", "");
    nap(300);
    drive.moves("P", "Q");
    let tree = drive.agree();
    assert_eq!(tree.len(), 2, "{tree:?}");
}

/// Windows does not ask about that move: the file is not a placeholder again yet.
#[test]
fn a_document_saved_and_moved_into_a_new_folder_stays_that_one() {
    let saves = ["word", "temp"];
    let files = saves.map(|how| (format!("{how}.txt"), how));
    let Some(drive) = Drive::new(&files.each_ref().map(|(name, how)| (name.as_str(), *how))) else { return };
    drive.go("tree", "", "");
    let ids = files.each_ref().map(|(name, _)| drive.cloud.id(name).unwrap());
    for (name, how) in &files {
        drive.tell("save", name, &format!("saved\t{how}")).unwrap();
        drive.go("mkdir", &format!("N {how}"), "");
        drive.go("mkdir", &format!("N {how}\\in"), "");
        drive.moves(name, &format!("N {how}\\in\\{name}"));
    }
    let tree = drive.agree();
    for ((name, how), id) in files.iter().zip(ids) {
        let now = format!("N {how}\\in\\{name}");
        assert_eq!((tree[&now].clone(), drive.cloud.id(&now)), (text("saved"), Some(id)), "{how}: {tree:?}");
    }
    assert_eq!(tree.len(), 6, "{tree:?}");
}

#[test]
fn a_folder_renamed_while_it_is_made_has_only_its_new_name() {
    let Some(drive) = Drive::new(&[]) else { return };
    drive.go("tree", "", "");
    drive.cloud.slow("N", Duration::from_secs(1));
    drive.go("mkdir", "N", "");
    until("the server makes it", 15, || drive.cloud.id("N").is_some());
    drive.moves("N", "M");
    until("it has its new name", 15, || drive.cloud.id("M").is_some());
    let tree = drive.agree();
    assert_eq!(tree.keys().collect::<Vec<_>>(), ["M"]);
}

#[test]
fn a_folder_renamed_while_it_is_made_stays_if_someone_uses_it() {
    let Some(drive) = Drive::new(&[]) else { return };
    drive.go("tree", "", "");
    drive.cloud.slow("N", Duration::from_secs(1));
    drive.go("mkdir", "N", "");
    until("the server makes it", 15, || drive.cloud.id("N").is_some());
    drive.cloud.make("N", "a.txt", Some("theirs"));
    drive.moves("N", "M");
    until("it has its new name", 15, || drive.cloud.id("M").is_some());
    let tree = drive.agree();
    assert_eq!(tree.keys().collect::<Vec<_>>(), ["M", "N", "N\\a.txt"]);
}

/// A program that keeps its last results: `P` becomes `P old`, and a new one is made.
#[test]
fn a_new_file_goes_into_the_folder_that_took_the_name_during_an_upload() {
    let Some(drive) = Drive::new(&[("P\\c.txt", "c")]) else { return };
    drive.go("tree", "", "");
    *drive.cloud.answer.lock().unwrap() = Duration::from_millis(1500);
    drive.go("write", "P\\a.txt", "first a");
    drive.go("write", "P\\b.txt", "first b");
    until("the first is there", 15, || drive.cloud.id("P\\a.txt").is_some());
    drive.moves("P", "P old");
    drive.go("mkdir", "P", "");
    drive.go("write", "P\\b.txt", "second b");
    let tree = drive.agree();
    assert_eq!((&tree["P\\b.txt"], &tree["P old\\b.txt"]), (&text("second b"), &text("first b")), "{tree:?}");
    assert_eq!(tree.len(), 6, "{tree:?}");
}

/// Windows does not ask the drive about that rename yet.
#[test]
fn a_folder_renamed_just_as_it_is_marked_is_not_the_servers_one_of_its_old_name() {
    let Some(drive) = Drive::new(&[]) else { return };
    drive.go("tree", "", "");
    drive.cloud.down.store(true, Ordering::Relaxed);
    let stamp = Stamp { id: "made".into(), version: 0 };
    for is_made_again in [false, true] {
        let [from, to] = ["N", "M"].map(|name| format!("{name} {is_made_again}"));
        drive.go("mkdir", &from, "");
        let at = drive.at(&from);
        let (id, opened) = (cfapi::file_id(&at).unwrap(), cfapi::Handle::open(&at, true, false).unwrap());
        drive.moves(&from, &to);
        if is_made_again {
            drive.go("mkdir", &from, "");
        }
        assert!(local::adopt_opened(opened, id, &at, &stamp).is_err());
        assert_eq!([&from, &to].map(|name| drive.stamp(name)), [None, None], "{is_made_again}");
    }
    drive.cloud.down.store(false, Ordering::Relaxed);
    assert_eq!(drive.agree().len(), 3);
}

/// As after a rename that kept the drive from marking it. Else Windows would not ask about the
/// next one, and its files would stay in the server's folder of the old name.
#[test]
fn a_folder_is_marked_before_what_is_in_it_is_sent() {
    let Some(drive) = Drive::new(&[]) else { return };
    drive.go("tree", "", "");
    let id = drive.cloud.make("", "N", None);
    drive.go("mkdir", "N", "");
    drive.go("write", "N\\a.txt", "a");
    let shared = &drive.mounted.as_ref().unwrap().shared;
    assert_eq!(drive.stamp("N"), None, "too slow to tell");
    assert!(shared.upload_folder(&drive.at("N")));
    assert_eq!(drive.stamp("N"), Some(id.clone()));
    drive.moves("N", "M");
    let tree = drive.agree();
    assert_eq!((tree.len(), drive.cloud.id("M")), (2, Some(id)), "{tree:?}");
}

/// It does so with one folder after another, while the drive makes them on the server.
#[test]
fn folders_that_give_their_name_to_a_new_one_keep_their_files() {
    let seed = std::env::var("TMA_STRESS_SEED").ok().and_then(|seed| seed.parse().ok());
    let seed: u64 = seed.unwrap_or_else(|| jiff::Timestamp::now().as_millisecond() as u64);
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let Some(drive) = Drive::new(&[]) else { return };
    drive.go("tree", "", "");
    *drive.cloud.listing.lock().unwrap() = Duration::from_millis(40 * dice.roll(5) as u64);
    drive.cloud.slow("out", Duration::from_millis(100 * dice.roll(4) as u64));
    let rounds = 12;
    for round in 0..rounds {
        drive.go("mkdir", "out", "");
        (0..5).for_each(|n| drop(drive.go("write", &format!("out\\{n}.txt"), &format!("{round} {n}"))));
        nap(1500 + 50 * dice.roll(30) as u64);
        until("it is renamed", 15, || drive.move_to("out", &format!("out {round}")).is_ok());
    }
    let tree = drive.agree();
    let kept =
        |round: usize, n: usize| tree.get(&format!("out {round}\\{n}.txt")) == Some(&text(&format!("{round} {n}")));
    let lost: Vec<_> = (0..rounds * 5).map(|n| (n / 5, n % 5)).filter(|(round, n)| !kept(*round, *n)).collect();
    assert!(lost.is_empty(), "seed {seed}: not in their folders: {lost:?}\n{tree:?}\n{:?}", drive.cloud.log());
    assert_eq!(tree.len(), rounds * 6, "seed {seed}: {tree:?}");
}

/// Nobody here had it open when the change was told.
#[test]
fn what_changes_while_a_folder_is_first_listed_shows_up() {
    let Some(drive) = Drive::new(&[("A\\a.txt", "a")]) else { return };
    let saved = drive.cloud.id("A\\a.txt").unwrap();
    drive.go("list", "", "");
    nap(3000);
    drive.cloud.forget_listings();
    *drive.cloud.listing.lock().unwrap() = Duration::from_secs(2);
    std::thread::scope(|scope| {
        let before = drive.cloud.listings.load(Ordering::Relaxed);
        scope.spawn(|| drive.go("list", "A", ""));
        // After the folder around it.
        until("it is asked for", 15, || drive.cloud.listings.load(Ordering::Relaxed) >= before + 2);
        drive.cloud.make("A", "new.txt", Some("new"));
        drive.cloud.save(&saved, "theirs, longer");
    });
    *drive.cloud.listing.lock().unwrap() = Duration::ZERO;
    let tree = drive.agree();
    assert_eq!((&tree["A\\a.txt"], &tree["A\\new.txt"]), (&text("theirs, longer"), &text("new")));
}

/// Someone's new file is heard of before this is known under its new name.
#[test]
fn a_folder_renamed_while_it_is_first_listed_is_kept_up_to_date() {
    let Some(drive) = Drive::new(&[("A\\a.txt", "a")]) else { return };
    drive.go("list", "", "");
    nap(3000);
    drive.cloud.forget_listings();
    *drive.cloud.listing.lock().unwrap() = Duration::from_secs(2);
    std::thread::scope(|scope| {
        let before = drive.cloud.listings.load(Ordering::Relaxed);
        scope.spawn(|| drive.tell("list", "A", ""));
        until("it is asked for", 15, || drive.cloud.listings.load(Ordering::Relaxed) >= before + 2);
        // Only that one takes long.
        nap(200);
        *drive.cloud.listing.lock().unwrap() = Duration::ZERO;
        Program::start().tell(&["move", drive.at("A").to_str().unwrap(), drive.at("B").to_str().unwrap()]).unwrap();
    });
    drive.go("tree", "", "");
    nap(4000);
    drive.cloud.make("B", "new.txt", Some("new"));
    drive.go("save", "B\\a.txt", "newer\ttemp");
    until("it shows up", 25, || drive.at("B\\new.txt").exists());
    let tree = drive.agree();
    assert_eq!(tree.keys().collect::<Vec<_>>(), ["B", "B\\a.txt", "B\\new.txt"]);
    assert_eq!(tree["B\\a.txt"], text("newer"));
}
