//! Programs' file operations in a random order, on the mounted drive and on an ordinary
//! folder: whatever they find in one they have to find in the other, and on the server in the end.
//! `TMA_MODEL_SEED=<n>` starts at another one, `TMA_MODEL_RUNS=<n>` does more of them.

use std::fs::{self, File};
use std::io::Result;
use std::os::unix::fs::FileExt;
use std::path::Path;

use crate::core::tests::{Mock, names};
use crate::sync_plan::is_local_only;

pub(crate) mod shared;

const NAMES: [&str; 7] = ["a.txt", "b.txt", "c.cfg", "c.cfg.tmp", "~$d.docx", "A1B2C3D4", "e.tmp"];
const STEPS: usize = 60;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }
}

/// What an operation comes to: contents, or that it did not work.
fn outcome<T>(result: Result<T>) -> std::result::Result<T, String> {
    result.map_err(|e| format!("{:?}", e.kind()))
}

fn read_all(file: &File) -> Result<Vec<u8>> {
    let mut data = vec![0; 4096];
    let mut read = 0;
    while let n @ 1.. = file.read_at(&mut data[read..], read as u64)? {
        read += n;
    }
    data.truncate(read);
    Ok(data)
}

fn listed(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
    // The system's NFS client renames what is deleted while it is open.
    let mut names: Vec<_> = names.filter(|n| !n.starts_with(".nfs")).collect();
    names.sort();
    names
}

/// One program's view of both folders.
struct Pair<'a> {
    real: &'a Path,
    drive: &'a Path,
    open: Vec<(String, File, File)>,
    log: Vec<String>,
}

impl Pair<'_> {
    fn both<T: PartialEq + std::fmt::Debug>(&mut self, what: String, act: impl Fn(&Path) -> Result<T>) {
        self.log.push(what);
        let (real, drive) = (outcome(act(self.real)), outcome(act(self.drive)));
        assert_eq!(drive, real, "{}", self.log.join("\n"));
    }

    fn open(&mut self, what: String, name: &str, act: impl Fn(&Path) -> Result<File>) {
        self.log.push(what);
        match (act(&self.real.join(name)), act(&self.drive.join(name))) {
            (Ok(real), Ok(drive)) => self.open.push((name.into(), real, drive)),
            (real, drive) => {
                assert_eq!(outcome(drive.map(|_| ())), outcome(real.map(|_| ())), "{}", self.log.join("\n"))
            }
        }
    }

    fn with<T: PartialEq + std::fmt::Debug>(&mut self, at: usize, what: &str, act: impl Fn(&File) -> Result<T>) {
        let Some((name, real, drive)) = self.open.get(at) else { return };
        self.log.push(format!("{what} #{at} ({name})"));
        assert_eq!(outcome(act(drive)), outcome(act(real)), "{}", self.log.join("\n"));
    }

    fn step(&mut self, rng: &mut Rng, n: usize) {
        let (name, other) = (NAMES[rng.below(NAMES.len())], NAMES[rng.below(NAMES.len())]);
        let (at, offset) = (rng.below(self.open.len().max(1)), rng.below(12) as u64);
        let data = format!("<{n}>");
        match rng.below(14) {
            0 | 1 => self.open(format!("create {name}"), name, |p| {
                File::options().read(true).write(true).create(true).truncate(true).open(p)
            }),
            2 => self.open(format!("open {name}"), name, |p| File::options().read(true).write(true).open(p)),
            3 | 4 => {
                self.with(at, &format!("write {data} at {offset} to"), |f| f.write_all_at(data.as_bytes(), offset))
            }
            5 => self.with(at, "read", read_all),
            6 => self.with(at, "size of", |f| Ok(f.metadata()?.len())),
            7 => self.with(at, &format!("cut at {offset}"), |f| f.set_len(offset)),
            8 => self.with(at, "fsync", File::sync_all),
            9 if !self.open.is_empty() => {
                self.log.push(format!("close #{at}"));
                self.open.remove(at);
            }
            10 | 11 if name != other => {
                self.both(format!("rename {name} {other}"), |d| fs::rename(d.join(name), d.join(other)));
            }
            12 => self.both(format!("delete {name}"), |d| fs::remove_file(d.join(name))),
            _ => self.both(format!("append {data} to {name}"), |d| {
                use std::io::Write;
                File::options().append(true).create(true).open(d.join(name))?.write_all(data.as_bytes())
            }),
        }
        self.both("list".into(), |d| Ok(listed(d)));
        for name in NAMES {
            self.both(format!("look at {name}"), |d| Ok((fs::metadata(d.join(name))?.len(), fs::read(d.join(name))?)));
        }
        self.log.retain(|line| !line.starts_with("l"));
    }
}

/// The numbers of the runs that are asked for, or of so many.
fn runs(unasked: u64) -> std::ops::Range<u64> {
    let number = |name: &str| std::env::var(name).ok().and_then(|n| n.parse::<u64>().ok());
    let first = number("TMA_MODEL_SEED").unwrap_or(1);
    first..first + number("TMA_MODEL_RUNS").unwrap_or(unasked)
}

/// Run it against drives that `mount` makes, each with its server and folder; `mount`
/// returns whatever unmounts the drive when it is dropped.
pub(crate) fn run<T>(mount: impl Fn() -> (std::sync::Arc<Mock>, crate::core::tests::tempdir::Dir, T)) {
    for seed in runs(8) {
        let real = crate::core::tests::tempdir::Dir::new();
        let (mock, point, mounted) = mount();
        let mut pair =
            Pair { real: &real.0, drive: &point.0, open: Vec::new(), log: vec![format!("TMA_MODEL_SEED={seed}")] };
        let mut rng = Rng(seed);
        for n in 0..STEPS {
            pair.step(&mut rng, n);
        }
        let log = std::mem::take(&mut pair.log).join("\n");
        drop(pair);
        // The system's NFS client deletes what it renamed away just after the last one closes it.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while names(&mock).iter().any(|n| n.starts_with(".nfs")) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(mounted);
        let on_server = names(&mock);
        assert!(on_server.iter().all(|n| NAMES.contains(&n.as_str())), "{log}\n{on_server:?}");
        for name in listed(&real.0).into_iter().filter(|n| !is_local_only(n)) {
            let data = fs::read(real.0.join(&name)).unwrap();
            let there = on_server.iter().filter(|n| **n == name).count();
            // An empty one may be only here, or stand for one that was renamed to a scratch name.
            if data.is_empty() {
                assert!(there <= 1, "{log}\n{name} on the server");
            } else {
                assert_eq!(there, 1, "{log}\n{name} on the server");
                let saved = mock.bytes(&mock.find(None, &name).unwrap());
                assert_eq!(String::from_utf8_lossy(&saved), String::from_utf8_lossy(&data), "{log}\n{name}");
            }
        }
    }
}
