//! Random work in real folders, by a program here and by a colleague on the server, with a slow
//! server, outages and restarts. In the end both sides hold the same and no text is lost.
//! `TMA_STRESS_RUNS` sets how many runs, `TMA_STRESS_SEED` repeats the choices of one.

use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::real::{Drive, nap};
use crate::backend::Backend;

const STEPS: usize = 30;
const AT_ONCE: u64 = 6;

pub(super) struct Dice(pub u64);

impl Dice {
    pub fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % sides
    }

    pub fn pick<'a, T>(&mut self, of: &'a [T]) -> Option<&'a T> {
        if of.is_empty() { None } else { of.get(self.roll(of.len())) }
    }
}

struct Run {
    drive: Drive,
    dice: Dice,
    /// The files as the program left them, by path.
    here: BTreeMap<String, String>,
    folders: Vec<String>,
    /// Texts nobody replaced or deleted knowingly, by what wrote them.
    needed: BTreeMap<String, String>,
    colleague: bool,
    /// The server went away before it was told of a delete or move, or that Windows refused one:
    /// what it has then comes back here. Nothing is lost by it, but names differ.
    loose: bool,
    /// Folder renames that failed here, as (from, to).
    refused: Vec<(String, String)>,
    open: Option<String>,
    made: usize,
    told: Vec<String>,
}

impl Run {
    fn say(&mut self, what: String) {
        log::debug!("[stress] {what}");
        self.told.push(what);
    }

    fn text(&mut self) -> String {
        self.made += 1;
        format!("<{}{}>", self.made, "x".repeat(self.dice.roll(3) * 3000))
    }

    fn file(&mut self) -> Option<String> {
        let files: Vec<String> = self.here.keys().cloned().collect();
        self.dice.pick(&files).cloned()
    }

    fn new_path(&mut self) -> String {
        let folder = match self.dice.roll(3) {
            0 => self.dice.pick(&self.folders).cloned(),
            _ => None,
        };
        let name = ["a.txt", "b.txt", "c.txt", "d.docx", "e.txt", "f.txt"][self.dice.roll(6)];
        folder.map_or(name.to_string(), |f| format!("{f}\\{name}"))
    }

    fn replaced(&mut self, before: &str, text: &str, path: &str) {
        self.needed.remove(before);
        self.needed.insert(text.into(), path.into());
        self.here.insert(path.into(), text.into());
    }

    fn save(&mut self) {
        let Some(path) = self.file() else { return };
        // Without a server Windows can rename nothing.
        let down = self.drive.cloud.down.load(Ordering::Relaxed);
        let ways: &[&str] =
            if down { &["edit", "append"] } else { &["edit", "append", "temp", "word", "backup", "anew"] };
        let how = self.dice.pick(ways).copied().unwrap_or("edit");
        let text = self.text();
        let at = self.drive.at(&path);
        let saved = self.drive.program.tell(&["save", at.to_str().unwrap(), &text, how]);
        self.say(format!("save {path} {how} {}: {}", &text[..text.len().min(6)], brief(&saved)));
        match saved {
            Ok(before) => {
                let whole =
                    if how == "append" && self.open.as_ref() != Some(&path) { format!("{before}{text}") } else { text };
                self.replaced(&before, &whole, &path);
            }
            Err(_) => self.look_again(),
        }
    }

    /// After a step that stopped halfway: what is here is what counts.
    fn look_again(&mut self) {
        let Ok(tree) = self.drive.tree() else { return };
        for (path, text) in &tree {
            if let (None, Some(text)) = (self.here.get(path), text) {
                self.needed.insert(text.clone(), path.clone());
            }
        }
        if !self.colleague {
            self.here = tree.into_iter().filter_map(|(path, text)| Some((path, text?))).collect();
        }
    }

    fn write_new(&mut self) {
        let (path, text) = (self.new_path(), self.text());
        if self.here.contains_key(&path) || self.drive.at(&path).exists() {
            return;
        }
        let done = self.drive.tell("write", &path, &text);
        self.say(format!("new {path} {}: {}", &text[..text.len().min(6)], brief(&done)));
        if done.is_ok() {
            self.replaced("", &text, &path);
        }
    }

    fn move_file(&mut self) {
        let Some(from) = self.file().filter(|f| self.open.as_ref() != Some(f)) else { return };
        let to = self.new_path();
        if to == from || self.open.as_ref() == Some(&to) {
            return;
        }
        let replaced = self.drive.tell("read", &to, "").ok();
        if replaced.is_none() && self.drive.at(&to).exists() {
            return;
        }
        let done = self.drive.move_to(&from, &to);
        self.say(format!("move {from} -> {to}: {}", brief(&done)));
        if done.is_ok() {
            if let Some(replaced) = replaced {
                self.needed.remove(&replaced);
            }
            let text = self.here.remove(&from).unwrap();
            self.here.insert(to, text);
        }
    }

    fn remove(&mut self) {
        let Some(path) = self.file().filter(|f| self.open.as_ref() != Some(f)) else { return };
        let Ok(text) = self.drive.tell("read", &path, "") else { return };
        let done = self.drive.tell("rm", &path, "");
        self.say(format!("delete {path}: {}", brief(&done)));
        if done.is_ok() {
            self.needed.remove(&text);
            self.here.remove(&path);
        }
    }

    fn move_folder(&mut self) {
        let Some(from) = self.dice.pick(&self.folders).cloned() else { return };
        let to = ["P", "Q", "R", "S"][self.dice.roll(4)].to_string();
        if self.drive.at(&to).exists() {
            return;
        }
        let done = self.drive.move_to(&from, &to);
        self.say(format!("move folder {from} -> {to}: {}", brief(&done)));
        if done.is_err() {
            self.refused.push((from, to));
        } else {
            self.folders.retain(|f| *f != from);
            self.folders.push(to.clone());
            let inside = format!("{from}\\");
            let moved: Vec<String> = self.here.keys().filter(|p| p.starts_with(&inside)).cloned().collect();
            for path in moved {
                let text = self.here.remove(&path).unwrap();
                self.here.insert(format!("{to}\\{}", &path[inside.len()..]), text);
            }
        }
    }

    fn make_folder(&mut self) {
        let name = ["P", "Q", "R", "S"][self.dice.roll(4)].to_string();
        if self.drive.tell("mkdir", &name, "").is_ok() {
            self.say(format!("mkdir {name}"));
            self.folders.push(name);
        }
    }

    /// Keep a document open for a while, as an editor does.
    fn open_or_close(&mut self) {
        if let Some(path) = self.open.take() {
            self.drive.go("close", &path, "");
            return self.say(format!("close {path}"));
        }
        let Some(path) = self.file() else { return };
        if self.drive.tell("open", &path, "").is_ok() {
            self.say(format!("open {path}"));
            self.open = Some(path);
        }
    }

    fn outage(&mut self) {
        let down = !self.drive.cloud.down.fetch_xor(true, Ordering::Relaxed);
        self.loose |= down && self.refused.iter().any(|(from, to)| untold(&self.drive, from, to));
        self.say(format!("server {}", if down { "down" } else { "up" }));
    }

    fn colleague_acts(&mut self) {
        let there: Vec<String> = self.drive.cloud.tree().into_keys().collect();
        let Some(path) = self.dice.pick(&there).cloned() else { return };
        let (Some(id), cloud) = (self.drive.cloud.id(&path), self.drive.cloud.clone()) else { return };
        let is_folder = cloud.item(&id).is_folder;
        let text = self.text();
        match self.dice.roll(6) {
            0 | 1 if !is_folder => {
                if let Some(before) = cloud.save(&id, &text) {
                    self.say(format!("colleague saves {path} {}", &text[..text.len().min(6)]));
                    self.needed.remove(&before);
                    self.needed.insert(text, format!("colleague's {path}"));
                }
            }
            2 if self.dice.roll(2) == 0 => self.colleague_takes_a_name(&there, &path, &id),
            2 => {
                let name = format!("theirs {}{}", self.made, if is_folder { "" } else { ".txt" });
                let done = cloud.act(|c| c.rename(&id, &name));
                self.say(format!("colleague renames {path} -> {name}: {done}"));
            }
            3 => {
                let to = self.dice.pick(&self.folders).filter(|f| !f.starts_with(&path)).and_then(|f| cloud.id(f));
                let done = cloud.act(|c| c.move_to(&id, to.as_deref()));
                self.say(format!("colleague moves {path} to {to:?}: {done}"));
            }
            4 => {
                let done = cloud.act(|c| c.delete(&id));
                self.say(format!("colleague deletes {path}: {done}"));
                for text in cloud.texts_in(&id) {
                    self.needed.remove(&text);
                }
            }
            _ => {
                let name = ["a.txt", "b.txt", "new.txt"][self.dice.roll(3)];
                let folder = if is_folder { path } else { String::new() };
                let whole = if folder.is_empty() { name.to_string() } else { format!("{folder}\\{name}") };
                if cloud.id(&whole).is_none() {
                    cloud.make(&folder, name, Some(&text));
                    self.say(format!("colleague makes {whole} {}", &text[..text.len().min(6)]));
                    self.needed.insert(text, format!("colleague's {whole}"));
                }
            }
        }
    }

    /// Two items swap their names, or one replaces the other.
    fn colleague_takes_a_name(&mut self, there: &[String], path: &str, id: &str) {
        let cloud = self.drive.cloud.clone();
        let (folder, name) = path.rsplit_once('\\').unwrap_or(("", path));
        let is_folder = cloud.item(id).is_folder;
        let beside: Vec<String> = there
            .iter()
            .filter(|other| *other != path && other.rsplit_once('\\').map_or("", |(folder, _)| folder) == folder)
            .filter(|other| cloud.id(other).is_some_and(|id| cloud.item(&id).is_folder == is_folder))
            .cloned()
            .collect();
        let Some(other) = self.dice.pick(&beside).cloned() else { return };
        let Some(other_id) = cloud.id(&other) else { return };
        let other_name = other.rsplit_once('\\').map_or(other.as_str(), |(_, name)| name);
        if self.dice.roll(2) == 0 {
            let between = format!("between {}", self.made);
            let done = [(id, between.as_str()), (&other_id, name), (id, other_name)]
                .map(|(id, name)| cloud.act(|c| c.rename(id, name)));
            self.say(format!("colleague swaps {path} and {other}: {done:?}"));
        } else {
            for text in cloud.texts_in(&other_id) {
                self.needed.remove(&text);
            }
            let done = [cloud.act(|c| c.delete(&other_id)), cloud.act(|c| c.rename(id, other_name))];
            self.say(format!("colleague puts {path} in the place of {other}: {done:?}"));
        }
    }

    fn step(&mut self) {
        // What someone else did here is found by looking.
        if self.colleague
            && let Ok(tree) = self.drive.tree()
        {
            self.folders = tree.iter().filter(|(_, text)| text.is_none()).map(|(path, _)| path.clone()).collect();
            self.here = tree.into_iter().filter_map(|(path, text)| Some((path, text?))).collect();
        }
        match self.dice.roll(21) {
            0..=6 => self.save(),
            7 | 8 => self.write_new(),
            9..=11 => self.move_file(),
            12 => self.remove(),
            13 | 14 => self.move_folder(),
            15 => self.make_folder(),
            16 => self.open_or_close(),
            17 => self.outage(),
            18 if self.open.is_none() && self.dice.roll(3) == 0 => {
                self.say("restart".into());
                self.loose |= self.drive.cloud.down.load(Ordering::Relaxed);
                self.drive.restart();
            }
            _ if self.colleague => self.colleague_acts(),
            _ => {}
        }
        // Often faster than the drive, sometimes long enough for a pass.
        nap([0, 0, 50, 300, 1200, 2500][self.dice.roll(6)]);
    }

    fn end(&mut self) {
        if self.open.is_some() {
            self.open_or_close();
        }
        if self.drive.cloud.down.load(Ordering::Relaxed) {
            self.outage();
        }
        let tree = self.drive.agree();
        let texts: Vec<&String> = tree.values().flatten().collect();
        // A known limit: what a colleague saved just before a program deletes its backup of the
        // document can go to the trash in that.
        let backups = self.drive.cloud.backups_in_trash();
        let in_backup = |text: &str, whose: &str| whose.starts_with("colleague's") && backups.iter().any(|b| b == text);
        let left = |text: &String, whose: &str| texts.contains(&text) || in_backup(text, whose);
        let lost: Vec<_> = self.needed.iter().filter(|(text, whose)| !left(text, whose)).collect();
        assert!(lost.is_empty(), "lost {lost:?}\nleft {tree:?}\nlog {:?}", self.drive.cloud.log());
        if !self.colleague && !self.loose {
            let files: BTreeMap<String, String> = tree.into_iter().filter_map(|(p, text)| Some((p, text?))).collect();
            assert_eq!(files, self.here, "each file as the program left it");
        }
    }
}

/// Whether the server followed the rename of a folder that Windows refused, and was not told yet.
fn untold(drive: &Drive, from: &str, to: &str) -> bool {
    drive.stamp(from).is_some_and(|id| drive.cloud.id(to) == Some(id))
}

fn brief(done: &Result<String, String>) -> &str {
    done.as_ref().map_or_else(String::as_str, |_| "ok")
}

/// `None` where no drive can be made.
fn run(seed: u64) -> Option<Result<(), String>> {
    let items = [("a.txt", "<a>"), ("b.txt", "<b>"), ("d.docx", "<d>"), ("P\\a.txt", "<Pa>"), ("P\\N\\c.txt", "<PNc>")];
    let drive = Drive::new(&items)?;
    let mut dice = Dice(seed | 1);
    for _ in 0..20 {
        dice.roll(2);
    }
    for name in ["a.txt", "b.txt", "c.txt", "d.docx"] {
        if dice.roll(3) == 0 {
            drive.cloud.slow(name, Duration::from_millis(200 + 400 * dice.roll(5) as u64));
        }
    }
    drive.go("tree", "", "");
    let text = |(path, text): &(&str, &str)| (path.to_string(), text.to_string());
    let here: BTreeMap<String, String> = items.iter().map(text).collect();
    let needed = here.iter().map(|(path, text)| (text.clone(), path.clone())).collect();
    let folders = vec!["P".to_string()];
    let colleague = dice.roll(2) == 0;
    let mut run = Run {
        drive,
        dice,
        here,
        folders,
        needed,
        colleague,
        loose: false,
        refused: Vec::new(),
        open: None,
        made: 0,
        told: Vec::new(),
    };
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
        (0..STEPS).for_each(|_| run.step());
        run.end();
    }));
    let failed = |why: Box<dyn std::any::Any + Send>| {
        let why = why.downcast_ref::<String>().cloned().unwrap_or_default();
        let root = run.drive.at("");
        format!(
            "run {seed} ({}) in {}:\n{}\n{why}",
            if colleague { "shared" } else { "alone" },
            root.display(),
            run.told.join("\n")
        )
    };
    Some(outcome.map_err(failed))
}

#[test]
fn random_work_loses_nothing() {
    let number = |name: &str| std::env::var(name).ok().and_then(|n| n.parse::<u64>().ok());
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
    let (runs, seed) = (number("TMA_STRESS_RUNS").unwrap_or(2), number("TMA_STRESS_SEED"));
    let next = AtomicU64::new(0);
    let work = || {
        let mut failures = Vec::new();
        loop {
            let n = next.fetch_add(1, Ordering::Relaxed);
            if n >= runs {
                return failures;
            }
            match run(seed.unwrap_or_else(|| now().wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 24)) {
                Some(Ok(())) => {}
                Some(Err(why)) => {
                    println!("{why}");
                    failures.push(why);
                }
                None => return failures,
            }
        }
    };
    let failures: Vec<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..AT_ONCE.min(runs)).map(|_| scope.spawn(work)).collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect()
    });
    assert!(failures.is_empty(), "{} of {runs} runs failed\n\n{}", failures.len(), failures.join("\n\n"));
}
