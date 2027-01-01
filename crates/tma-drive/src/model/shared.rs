//! Someone else saves the files that a program here works with, at any moment. No version that
//! the program had not seen may go, and neither may what it saved last.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{Rng, outcome, read_all, runs};
use crate::core::Core;
use crate::core::tests::{Mock, names, someone_else_saves, tempdir};

const NAMES: [&str; 3] = ["a.txt", "b.txt", "c.cfg"];
const STEPS: usize = 40;

/// The texts in a file. Each is written once, so it says who wrote it and when.
fn texts(data: &[u8]) -> Vec<String> {
    let data = String::from_utf8_lossy(data).into_owned();
    data.split_inclusive('>').filter_map(|t| t.rfind('<').map(|at| t[at..].to_string())).collect()
}

struct World<'a> {
    mock: &'a Mock,
    core: &'a Core,
    point: &'a Path,
    open: Vec<(&'static str, File)>,
    /// Theirs that are on the server and not seen here yet.
    unseen: HashSet<String>,
    /// The names that the program has read or written.
    known: HashSet<&'static str>,
    /// What it saved last under each name.
    mine: HashMap<&'static str, String>,
    log: Vec<String>,
}

impl World<'_> {
    fn on_server(&self) -> Vec<(String, Vec<u8>)> {
        let all = names(self.mock).into_iter();
        all.filter_map(|name| self.mock.find(None, &name).map(|id| (id.clone(), self.mock.bytes(&id)))).collect()
    }

    fn see(&mut self, data: &[u8]) {
        for text in texts(data) {
            self.unseen.remove(&text);
        }
    }

    /// The program replaces the file, if it can: one that it never saw may go.
    fn write(&mut self, how: &str, name: &'static str, text: &str, act: impl FnOnce(&Path) -> std::io::Result<()>) {
        self.log.push(format!("{how} {text} to {name}"));
        if self.known.insert(name)
            && let Some(id) = self.mock.find(None, name)
        {
            self.see(&self.mock.bytes(&id));
        }
        let done = outcome(act(self.point));
        assert_eq!(done, Ok(()), "{}", self.log.join("\n"));
        self.mine.insert(name, text.to_string());
    }

    fn someone_else_saves(&mut self, rng: &mut Rng, text: String) {
        let all = self.on_server();
        if all.is_empty() {
            return;
        }
        let (id, before) = &all[rng.below(all.len())];
        self.log.push(format!("someone saves {text} over {}", String::from_utf8_lossy(before)));
        // They saw what they replace.
        let gone = texts(before);
        self.mine.retain(|_, mine| !gone.contains(mine));
        self.see(before);
        someone_else_saves(self.mock, id, text.as_bytes());
        self.unseen.insert(text);
    }

    fn step(&mut self, rng: &mut Rng, n: usize, alone: bool, names_programs: bool) {
        let (name, at) = (NAMES[rng.below(NAMES.len())], rng.below(self.open.len().max(1)));
        let text = format!("<mine {n}>");
        match rng.below(16) {
            0..=2 if !alone => self.someone_else_saves(rng, format!("<theirs {n}>")),
            3 => {
                self.log.push("the listings expire".into());
                self.core.invalidate_all();
            }
            4 | 5 => {
                if let Ok(data) = fs::read(self.point.join(name)) {
                    self.log.push(format!("read {name}: {}", String::from_utf8_lossy(&data)));
                    self.known.insert(name);
                    self.see(&data);
                }
            }
            6 => {
                let read = std::process::Command::new("cat").arg(self.point.join(name)).output().unwrap();
                self.log.push(format!("another program reads {name}"));
                if !names_programs {
                    self.see(&read.stdout);
                }
            }
            7 | 8 => self.write("write", name, &text, |d| fs::write(d.join(name), &text)),
            9 | 10 => {
                let temp = ["x.new", "x.tmp"][rng.below(2)];
                self.open.retain(|(of, _)| *of != name);
                self.write(&format!("rename from {temp}"), name, &text, |d| {
                    fs::write(d.join(temp), &text)?;
                    fs::rename(d.join(temp), d.join(name))
                });
            }
            11 if self.known.contains(name) => {
                self.open.retain(|(of, _)| *of != name);
                let backup = format!("{name}{}", ["~", ".tmp"][rng.below(2)]);
                self.write(&format!("with backup {backup}, write"), name, &text, |d| {
                    fs::rename(d.join(name), d.join(&backup))?;
                    fs::write(d.join(name), &text)?;
                    fs::remove_file(d.join(&backup))
                });
            }
            12 => {
                if let Ok(file) = File::options().read(true).write(true).open(self.point.join(name)) {
                    self.log.push(format!("open {name}"));
                    let data = read_all(&file).unwrap();
                    self.see(&data);
                    self.known.insert(name);
                    self.open.push((name, file));
                }
            }
            13 | 14 if !self.open.is_empty() => {
                let (name, file) = &self.open[at];
                let (name, whole) = (*name, rng.below(2) == 0);
                let file = file.try_clone().unwrap();
                self.write(if whole { "cut and write" } else { "write over" }, name, &text, |_| {
                    if whole {
                        file.set_len(0)?;
                    }
                    file.write_all_at(text.as_bytes(), 0)
                });
            }
            15 if !self.open.is_empty() => {
                self.log.push(format!("close {}", self.open[at].0));
                self.open.remove(at);
            }
            // Long enough for a drive that saves what is no longer written to.
            _ if !names_programs && rng.below(3) == 0 => {
                self.log.push("wait".into());
                std::thread::sleep(Duration::from_millis(2700));
            }
            _ => {}
        }
    }

    fn check(&mut self, there: &HashSet<String>) {
        let all = names(self.mock).into_iter().map(|n| {
            let data = self.mock.bytes(&self.mock.find(None, &n).unwrap());
            format!("{n}: {}", String::from_utf8_lossy(&data))
        });
        let state = format!("    on the server {}", all.collect::<Vec<_>>().join(", "));
        self.log.push(state);
        for text in self.unseen.iter() {
            assert!(there.contains(text), "{}\n{text} is lost", self.log.join("\n"));
        }
    }

    fn texts(&self) -> HashSet<String> {
        self.on_server().iter().flat_map(|(_, data)| texts(data)).collect()
    }
}

/// As `super::run`. `names_programs` says that the system tells the drive which program asks.
pub(crate) fn run<T>(names_programs: bool, mount: impl Fn() -> (Arc<Mock>, Arc<Core>, tempdir::Dir, T)) {
    // Without that it saves only after a while, which takes many times longer to wait for.
    for seed in runs(if names_programs { 8 } else { 2 }) {
        let (mock, core, point, mounted) = mount();
        let mut world = World {
            mock: &mock,
            core: &core,
            point: &point.0,
            open: Vec::new(),
            unseen: HashSet::new(),
            known: HashSet::new(),
            mine: HashMap::new(),
            log: vec![format!("TMA_MODEL_SEED={seed}")],
        };
        let mut rng = Rng(seed);
        for n in 0..STEPS {
            world.step(&mut rng, n, seed % 4 == 0, names_programs);
            world.check(&world.texts());
        }
        world.open.clear();
        drop(mounted);
        let there = world.texts();
        world.check(&there);
        let log = world.log.join("\n");
        for text in world.mine.values() {
            assert!(there.contains(text), "{log}\n{text} is lost");
        }
        let copies = names(&mock).iter().any(|name| name.contains("conflicted copy"));
        assert!(!copies || seed % 4 != 0, "{log}\n{:?}", names(&mock));
    }
}
