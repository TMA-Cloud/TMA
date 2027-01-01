//! Documents just saved by writing a new file, which Windows does not ask the drive about, as
//! they or the folders around them are renamed: they stay the same ones on the server.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::names::text;
use super::real::{Drive, Program, nap, until};
use super::stress::Dice;

#[test]
fn a_folder_renamed_while_documents_follow_into_it_takes_them_along() {
    let names: Vec<String> = (0..12).map(|n| format!("{n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    files.push(("P\\c.txt", "c"));
    for (folder, wait) in [("P", 2300), ("P", 2700), ("N", 2700)] {
        let Some(drive) = Drive::new(&files) else { return };
        drive.go("tree", "", "");
        let ids: Vec<_> = names.iter().map(|name| drive.cloud.id(name).unwrap()).collect();
        *drive.cloud.listing.lock().unwrap() = Duration::from_millis(60);
        names.iter().for_each(|name| drop(drive.tell("save", name, &format!("new {name}\ttemp")).unwrap()));
        if folder == "N" {
            drive.go("mkdir", "N", "");
        }
        names.iter().for_each(|name| drive.moves(name, &format!("{folder}\\{name}")));
        nap(wait);
        drive.moves(folder, "M");
        let tree = drive.agree();
        for (name, id) in names.iter().zip(ids) {
            let now = format!("M\\{name}");
            assert_eq!(tree.get(&now), Some(&text(&format!("new {name}"))), "{folder} {wait}: {tree:?}");
            assert_eq!(drive.cloud.id(&now), Some(id), "{folder} {wait}: {name}");
        }
        assert_eq!(tree.len(), if folder == "P" { 14 } else { 15 }, "{folder} {wait}: {tree:?}");
    }
}

/// Someone gave a file the name of the new folder, so what is in that cannot be sent.
#[test]
fn a_document_in_a_folder_that_is_refused_stays_on_the_server() {
    let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
    drive.go("tree", "", "");
    let id = drive.cloud.id("a.txt").unwrap();
    drive.cloud.down.store(true, Ordering::Relaxed);
    drive.tell("save", "a.txt", "new\ttemp").unwrap();
    drive.go("mkdir", "N", "");
    drive.moves("a.txt", "N\\a.txt");
    drive.cloud.make("", "N", Some("theirs"));
    drive.cloud.down.store(false, Ordering::Relaxed);
    nap(15_000);
    assert_eq!(drive.cloud.id("a.txt"), Some(id.clone()), "{:?}", drive.cloud.log());
    assert_eq!(drive.go("read", "N\\a.txt", ""), "new");
    // Once the folder has a name that is free, all of it goes there.
    drive.moves("N", "M");
    until("it is sent", 60, || drive.cloud.tree().get("M\\a.txt") == Some(&text("new")));
    assert_eq!(drive.cloud.id("M\\a.txt"), Some(id));
}

#[test]
fn a_document_saved_moved_and_saved_again_stays_that_one() {
    for outage in [false, true] {
        let ways = [("temp", "temp"), ("temp", "word"), ("word", "temp"), ("word", "word")];
        let names: Vec<_> = ways.iter().map(|(first, then)| (format!("{first} {then}.txt"), *first, *then)).collect();
        let mut files: Vec<(String, &str)> = vec![("P\\c.txt".into(), "c")];
        for (name, ..) in &names {
            files.extend([(name.clone(), "old"), (format!("r {name}"), "old")]);
        }
        let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (path.as_str(), *text)).collect();
        let Some(drive) = Drive::new(&files) else { return };
        drive.go("tree", "", "");
        drive.cloud.down.store(outage, Ordering::Relaxed);
        let mut all = Vec::new();
        for (name, first, then) in &names {
            for (from, to) in [(name.clone(), format!("P\\{name}")), (format!("r {name}"), format!("s {name}"))] {
                let id = drive.cloud.id(&from).unwrap();
                drive.tell("save", &from, &format!("one\t{first}")).unwrap();
                // The watcher tells of each step within that.
                nap(200);
                drive.moves(&from, &to);
                nap(200);
                drive.tell("save", &to, &format!("two\t{then}")).unwrap();
                nap(200);
                let last = format!("P\\last {from}");
                drive.moves(&to, &last);
                all.push((last, id));
            }
        }
        if outage {
            nap(6000);
            drive.cloud.down.store(false, Ordering::Relaxed);
        }
        let tree = drive.agree();
        for (to, id) in all {
            assert_eq!(tree.get(&to), Some(&text("two")), "{to}, outage {outage}: {tree:?}");
            assert_eq!(drive.cloud.id(&to), Some(id), "{to}, outage {outage}: {:?}", drive.cloud.log());
        }
        assert_eq!(tree.len(), files.len() + 1, "{tree:?}");
    }
}

#[test]
fn a_document_follows_into_a_folder_renamed_while_that_is_made() {
    for document in [false, true] {
        let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
        drive.go("tree", "", "");
        let id = drive.cloud.id("a.txt").unwrap();
        drive.cloud.slow("N", Duration::from_millis(1500));
        drive.tell("save", "a.txt", "new\ttemp").unwrap();
        drive.go("mkdir", "N", "");
        drive.moves("a.txt", "N\\a.txt");
        until("the server makes it", 15, || drive.cloud.id("N").is_some());
        let (from, to, now) = if document { ("N\\a.txt", "N\\b.txt", "N\\b.txt") } else { ("N", "M", "M\\a.txt") };
        drive.moves(from, to);
        let tree = drive.agree();
        assert_eq!((tree.get(now), tree.len()), (Some(&text("new")), 2), "{tree:?}");
        assert_eq!(drive.cloud.id(now), Some(id), "{:?}", drive.cloud.log());
    }
}

/// The document waits for its folder, which the server cannot have. The new file does not.
#[test]
fn a_new_file_under_the_name_of_a_waiting_document_is_sent() {
    let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
    drive.go("tree", "", "");
    drive.cloud.down.store(true, Ordering::Relaxed);
    drive.tell("save", "a.txt", "new\ttemp").unwrap();
    drive.go("mkdir", "N", "");
    drive.moves("a.txt", "N\\a.txt");
    drive.cloud.make("", "N", Some("theirs"));
    drive.cloud.down.store(false, Ordering::Relaxed);
    nap(3000);
    drive.go("write", "a.txt", "another");
    until("it is sent", 30, || drive.cloud.tree().get("a.txt") == Some(&text("another")));
    nap(3000);
    let before = drive.cloud.listings.load(Ordering::Relaxed);
    nap(15_000);
    let asked = drive.cloud.listings.load(Ordering::Relaxed) - before;
    assert!(asked <= 6, "{asked} listings");
    assert_eq!(drive.go("read", "N\\a.txt", ""), "new");
    drive.moves("N", "M");
    let tree = drive.agree();
    assert_eq!((&tree["a.txt"], &tree["M\\a.txt"]), (&text("another"), &text("new")));
}

/// The one that had the name was just saved and renamed, or deleted, and the server has yet to follow.
#[test]
fn a_document_that_takes_a_name_just_freed_leaves_the_other_one_alone() {
    let ways = ["renamed", "deleted", "deleted, both saved"];
    for outage in [false, true] {
        let files: Vec<_> = (0..3).flat_map(|n| [format!("report {n}.txt"), format!("draft {n}.txt")]).collect();
        let files: Vec<_> = files.iter().map(|name| (name.as_str(), &name[..name.len() - 4])).collect();
        let Some(drive) = Drive::new(&files) else { return };
        drive.go("tree", "", "");
        let id = |path: &str| drive.cloud.id(path).unwrap();
        let ids: Vec<_> = files.iter().map(|(name, _)| id(name)).collect();
        for (n, way) in ways.iter().enumerate() {
            // Windows asks the server before it renames a file that is in sync.
            drive.cloud.down.store(outage && n == 2, Ordering::Relaxed);
            let (report, draft) = (format!("report {n}.txt"), format!("draft {n}.txt"));
            if n != 1 {
                drive.tell("save", &report, "report\tword").unwrap();
            }
            if n != 0 {
                drive.tell("save", &draft, "draft\ttemp").unwrap();
            }
            nap(300);
            if *way == "renamed" {
                drive.moves(&report, "old.txt");
            } else {
                drive.go("rm", &report, "");
            }
            nap(300);
            drive.moves(&draft, &report);
            nap(300);
        }
        nap(if outage { 5000 } else { 0 });
        drive.cloud.down.store(false, Ordering::Relaxed);
        let tree = drive.agree();
        let log = drive.cloud.log();
        for (n, (way, ids)) in ways.iter().zip(ids.chunks(2)).enumerate() {
            let report = format!("report {n}.txt");
            let draft = if n == 0 { "draft 0" } else { "draft" };
            assert_eq!(tree.get(&report), Some(&text(draft)), "{way}, outage {outage}: {tree:?}");
            assert_eq!(id(&report), ids[1], "{way}, outage {outage}: {log:?}");
        }
        assert_eq!((&tree["old.txt"], id("old.txt")), (&text("report"), ids[0].clone()), "outage {outage}: {log:?}");
        assert_eq!(tree.len(), 4, "{tree:?}");
    }
}

/// Windows tells of a folder moved into another one as if it was deleted and made anew.
#[test]
fn a_document_saved_after_its_new_folder_was_moved_stays_that_one() {
    for down in [false, true] {
        let Some(drive) = Drive::new(&[("a.txt", "old"), ("P\\c.txt", "c")]) else { return };
        drive.go("tree", "", "");
        let id = drive.cloud.id("a.txt").unwrap();
        drive.cloud.down.store(down, Ordering::Relaxed);
        drive.tell("save", "a.txt", "one\ttemp").unwrap();
        nap(200);
        drive.go("mkdir", "N", "");
        drive.moves("a.txt", "N\\a.txt");
        nap(if down { 3000 } else { 200 });
        drive.moves("N", "P\\N");
        nap(200);
        drive.tell("save", "P\\N\\a.txt", "two\tword").unwrap();
        nap(if down { 3000 } else { 0 });
        drive.cloud.down.store(false, Ordering::Relaxed);
        let tree = drive.agree();
        assert_eq!((tree.get("P\\N\\a.txt"), tree.len()), (Some(&text("two")), 4), "down {down}: {tree:?}");
        assert_eq!(drive.cloud.id("P\\N\\a.txt"), Some(id), "down {down}: {:?}", drive.cloud.log());
    }
}

/// The server follows them one after the other while they get their names back.
#[test]
fn a_rename_undone_while_the_server_follows_is_undone_there() {
    let names: Vec<String> = (0..10).map(|n| format!("{n}.txt")).collect();
    let files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let ids: Vec<_> = names.iter().map(|name| drive.cloud.id(name)).collect();
    *drive.cloud.listing.lock().unwrap() = Duration::from_millis(100);
    names.iter().for_each(|name| drop(drive.tell("save", name, "new\ttemp").unwrap()));
    nap(300);
    names.iter().for_each(|name| drive.moves(name, &format!("to {name}")));
    nap(1400);
    for name in &names {
        drive.moves(&format!("to {name}"), name);
        nap(120);
    }
    let tree = drive.agree();
    assert!(tree.len() == 10 && tree.values().all(|t| *t == text("new")), "{tree:?}");
    let now: Vec<_> = names.iter().map(|name| drive.cloud.id(name)).collect();
    assert_eq!(now, ids, "{:?}", drive.cloud.log());
}

/// The answer to the rename comes after it was undone here, or another file has the name.
#[test]
fn a_rename_undone_before_the_server_answered_it_is_undone_there() {
    for taken in [false, true] {
        let Some(drive) = Drive::new(&[("a.txt", "old")]) else { return };
        drive.go("tree", "", "");
        let id = drive.cloud.id("a.txt");
        drive.cloud.slow("b.txt", Duration::from_millis(1500));
        drive.tell("save", "a.txt", "new\ttemp").unwrap();
        nap(300);
        drive.moves("a.txt", "b.txt");
        until("the server renames it", 20, || drive.cloud.id("b.txt").is_some());
        nap(300);
        let now = if taken { "c.txt" } else { "a.txt" };
        drive.moves("b.txt", now);
        if taken {
            drive.go("write", "a.txt", "another");
        }
        let tree = drive.agree();
        assert_eq!(tree.get(now), Some(&text("new")), "{tree:?}");
        assert_eq!(drive.cloud.id(now), id, "taken {taken}: {:?}", drive.cloud.log());
        let another = taken.then(|| text("another"));
        assert_eq!((tree.get("a.txt").filter(|_| taken), tree.len()), (another.as_ref(), 1 + usize::from(taken)));
    }
}

/// Windows asks about the last one, which has the server make the folder at any moment of a pass.
#[test]
fn documents_waiting_for_a_folder_follow_when_another_file_has_it_made() {
    let names: Vec<String> = (0..8).map(|n| format!("{n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    files.push(("synced.txt", "s"));
    for wait in [1400, 1700, 2000] {
        let Some(drive) = Drive::new(&files) else { return };
        drive.go("tree", "", "");
        let ids: Vec<_> = names.iter().map(|name| drive.cloud.id(name)).collect();
        *drive.cloud.listing.lock().unwrap() = Duration::from_millis(50);
        names.iter().for_each(|name| drop(drive.tell("save", name, "new\ttemp").unwrap()));
        drive.go("mkdir", "N", "");
        names.iter().for_each(|name| drive.moves(name, &format!("N\\{name}")));
        nap(wait);
        drive.moves("synced.txt", "N\\synced.txt");
        let tree = drive.agree();
        assert_eq!(tree.len(), 10, "{wait}: {tree:?}");
        let now: Vec<_> = names.iter().map(|name| drive.cloud.id(&format!("N\\{name}"))).collect();
        assert_eq!(now, ids, "{wait}: {:?}", drive.cloud.log());
    }
}

/// The server follows the one that had the name first, whichever it looks at first.
#[test]
fn a_document_that_takes_the_name_of_one_moved_away_does_not_replace_it() {
    let names: Vec<String> = (0..6).map(|n| format!("{n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    files.push(("P\\c.txt", "c"));
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    let ids: Vec<_> = names.iter().map(|name| drive.cloud.id(name)).collect();
    names.iter().for_each(|name| drop(drive.tell("save", name, &format!("{name}\ttemp")).unwrap()));
    nap(300);
    // 0 leaves, then 1 takes its name, and so on.
    drive.moves("0.txt", "P\\0.txt");
    for n in 1..6 {
        nap(30);
        drive.moves(&names[n], &names[n - 1]);
    }
    let tree = drive.agree();
    let now = |n: usize| if n == 0 { "P\\0.txt".to_string() } else { names[n - 1].clone() };
    for (n, id) in ids.iter().enumerate() {
        assert_eq!(tree.get(&now(n)), Some(&text(&names[n])), "{tree:?}");
        assert_eq!(drive.cloud.id(&now(n)), *id, "{n}: {:?}", drive.cloud.log());
    }
}

/// Windows asks about the files that take the names while the worker follows those that had them.
#[test]
fn documents_are_followed_by_one_thread_at_a_time() {
    let old: Vec<String> = (0..8).map(|n| format!("{n}.txt")).collect();
    let synced: Vec<String> = (0..8).map(|n| format!("synced {n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = old.iter().chain(&synced).map(|name| (name.as_str(), "old")).collect();
    files.push(("P\\c.txt", "c"));
    for wait in [1300, 1600] {
        let Some(drive) = Drive::new(&files) else { return };
        drive.go("tree", "", "");
        let id = |path: &str| drive.cloud.id(path);
        let ids: Vec<_> = old.iter().chain(&synced).map(|name| id(name)).collect();
        *drive.cloud.listing.lock().unwrap() = Duration::from_millis(40);
        old.iter().for_each(|name| drop(drive.tell("save", name, "new\ttemp").unwrap()));
        nap(300);
        old.iter().for_each(|name| drive.moves(name, &format!("P\\{name}")));
        nap(wait);
        old.iter().zip(&synced).for_each(|(name, synced)| drive.moves(synced, name));
        let tree = drive.agree();
        assert_eq!(tree.len(), 18, "{wait}: {tree:?}");
        let now: Vec<_> = old.iter().map(|name| id(&format!("P\\{name}"))).chain(old.iter().map(|n| id(n))).collect();
        assert_eq!(now, ids, "{wait}: {:?}", drive.cloud.log());
    }
}

/// Documents are saved, moved and renamed, and folders made and renamed, in any order while
/// earlier steps are still on their way. `TMA_STRESS_SEED` repeats the choices of a run.
#[test]
fn documents_stay_the_same_ones_in_random_work() {
    let seed = std::env::var("TMA_STRESS_SEED").ok().and_then(|seed| seed.parse().ok());
    let seed = seed.unwrap_or_else(|| jiff::Timestamp::now().as_millisecond() as u64);
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let names: Vec<String> = (0..6).map(|n| format!("{n}.txt")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "old")).collect();
    files.push(("P\\c.txt", "c"));
    let moved: Vec<String> = (0..20).map(|n| format!("m{n}.txt")).collect();
    let in_m: Vec<String> = moved.iter().map(|name| format!("Z\\M\\{name}")).collect();
    files.extend(in_m.iter().map(|path| (path.as_str(), "m")));
    files.push(("Z\\O\\o.txt", "o"));
    let Some(drive) = Drive::new(&files) else { return };
    drive.go("tree", "", "");
    *drive.cloud.listing.lock().unwrap() = Duration::from_millis([0, 40, 100][dice.roll(3)]);
    // Another program moves many other files all the time.
    let is_over = AtomicBool::new(dice.roll(2) == 0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mover = Program::start();
            for from_to in [["Z\\M", "Z\\O"], ["Z\\O", "Z\\M"]].iter().cycle() {
                for name in &moved {
                    if is_over.load(Ordering::Relaxed) {
                        return;
                    }
                    let [from, to] = from_to.map(|dir| drive.at(dir).join(name));
                    mover.tell(&["move", from.to_str().unwrap(), to.to_str().unwrap()]).unwrap();
                }
            }
        });
        let _over = Over(&is_over);
        work_on_documents(&drive, seed, dice, &names);
    });
    let tree = drive.agree();
    assert_eq!(tree.values().filter(|text| **text == Some("m".into())).count(), moved.len(), "seed {seed}: {tree:?}");
}

/// Ends the other program's work also when the test fails.
pub(super) struct Over<'a>(pub &'a AtomicBool);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn work_on_documents(drive: &Drive, seed: u64, mut dice: Dice, names: &[String]) {
    let wait = Duration::from_millis([0, 300, 1200][dice.roll(3)]);
    // Each document's path, text and id; a new file has none yet.
    let mut documents: Vec<(String, String, Option<String>)> =
        names.iter().map(|name| (name.clone(), "old".into(), drive.cloud.id(name))).collect();
    let mut folders = vec!["P".to_string()];
    let mut told = vec![format!("seed {seed}, a folder takes {wait:?}")];
    let others = drive.cloud.tree().len() - names.len() - 2;
    let inside = |folder: &str, name: &str| if folder.is_empty() { name.into() } else { format!("{folder}\\{name}") };
    for step in 0..24 {
        let n = dice.roll(documents.len());
        let at = documents[n].0.clone();
        let (folder, name) = at.rsplit_once('\\').unwrap_or(("", &at));
        let to = match dice.roll(10) {
            0..=3 => {
                let how = ["temp", "word"][dice.roll(2)];
                documents[n].1 = format!("text {step}");
                told.push(format!("{how} {at} {step}"));
                drive.tell("save", &at, &format!("text {step}\t{how}")).unwrap();
                None
            }
            4 | 5 => {
                let to = if dice.roll(4) == 0 { String::new() } else { dice.pick(&folders).unwrap().clone() };
                Some(inside(&to, name))
            }
            6 => Some(inside(folder, &format!("d{step}.txt"))),
            7 | 8 => {
                let f = dice.roll(folders.len());
                let (from, to) = (folders[f].clone(), format!("F{step}"));
                told.push(format!("move {from} {to}"));
                drive.moves(&from, &to);
                for (path, ..) in &mut documents {
                    if let Some(rest) = path.strip_prefix(&format!("{from}\\")) {
                        *path = format!("{to}\\{rest}");
                    }
                }
                folders[f] = to;
                None
            }
            _ => {
                let new = format!("N{step}");
                told.push(format!("mkdir {new}"));
                drive.cloud.slow(&new, wait);
                drive.go("mkdir", &new, "");
                folders.push(new);
                None
            }
        };
        if dice.roll(8) == 0 && documents.len() > 3 {
            // Over another document, which goes to the trash for it.
            let over = (n + 1 + dice.roll(documents.len() - 1)) % documents.len();
            let to = documents[over].0.clone();
            told.push(format!("replace {to} by {}", documents[n].0));
            drive.moves(&documents[n].0, &to);
            documents[n].0 = to;
            documents.remove(over);
        } else if let Some(to) = to.filter(|to| documents.iter().all(|(path, ..)| path != to)) {
            told.push(format!("move {at} {to}"));
            drive.moves(&at, &to);
            documents[n].0 = to;
            nap(200);
            // Its old name goes to another document, or to a new file.
            let other = dice.roll(documents.len());
            match dice.roll(4) {
                0 if other != n => {
                    told.push(format!("move {} {at}", documents[other].0));
                    drive.moves(&documents[other].0, &at);
                    documents[other].0 = at;
                }
                1 => {
                    told.push(format!("write {at} {step}"));
                    drive.go("write", &at, &format!("text {step}"));
                    documents.push((at, format!("text {step}"), None));
                }
                _ => {}
            }
        }
        // The watcher tells of a step within the first of these.
        nap([200, 200, 400, 1000, 1700, 2500][dice.roll(6)]);
    }
    let all_saved = |tree: &BTreeMap<String, Option<String>>| {
        documents.iter().all(|(path, saved, _)| tree.get(path) == Some(&text(saved)))
            // Those that were replaced go to the trash a moment later.
            && tree.len() == documents.len() + folders.len() + 1 + others
    };
    // While the other program goes on.
    until(&format!("everything is sent: {told:?}"), 90, || all_saved(&drive.cloud.tree()));
    nap(3000);
    let tree = drive.cloud.tree();
    for (path, saved, id) in &documents {
        assert_eq!(tree.get(path), Some(&text(saved)), "{path}: {tree:?}\n{told:?}");
        let now = drive.cloud.id(path);
        assert!(id.is_none() || now == *id, "{path}: {now:?} {id:?}\n{told:?}\n{:?}", drive.cloud.log());
    }
    assert_eq!(tree.len(), documents.len() + folders.len() + 1 + others, "{tree:?}\n{told:?}");
}
