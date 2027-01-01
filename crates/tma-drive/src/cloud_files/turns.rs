//! Sending a file and a program renaming it take turns. The server is told of a file by its id,
//! while the file itself is opened by name: in between, that name must not become another file's.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::saves::key;
use super::worker::{Shared, lock};
use crate::paths;

/// A file being sent has been opened by then; from there on its name may change.
const OPENED_WITHIN: Duration = Duration::from_millis(300);
/// Many more than are made while the server is asked something.
const RENAMES_KEPT: usize = 1000;

/// A file being sent.
#[derive(Debug, Clone, Copy)]
pub(super) struct Sending {
    number: u64,
    since: Instant,
}

/// A program's rename, from when Windows asks until it is made here or taken back.
#[derive(Debug)]
pub(super) struct Rename {
    number: u64,
    from: PathBuf,
    to: PathBuf,
}

/// The last renames, and how many there were: what was asked before one may be outdated.
#[derive(Debug, Default)]
pub(super) struct Renames {
    pub count: u64,
    last: VecDeque<(PathBuf, PathBuf)>,
}

impl Renames {
    pub fn note(&mut self, from: &Path, to: &Path) {
        self.count += 1;
        self.last.push_back((from.into(), to.into()));
        if self.last.len() > RENAMES_KEPT {
            self.last.pop_front();
        }
    }

    fn any_since(&self, count: u64, is_it: impl Fn(&Path, &Path) -> bool) -> bool {
        let since = usize::try_from(self.count - count).unwrap_or(usize::MAX);
        since > self.last.len() || self.last.iter().rev().take(since).any(|(from, to)| is_it(from, to))
    }

    /// Whether one changed what is in `dir`, or its name, since there were `count` of them.
    pub fn any_in_since(&self, dir: &Path, count: u64) -> bool {
        self.any_since(count, |from, to| touches(dir, from, to))
    }
}

/// Ends the rename when dropped.
pub(super) struct Renaming<'a>(&'a Shared, u64);

impl Drop for Renaming<'_> {
    fn drop(&mut self) {
        lock(&self.0.renaming).retain(|r| r.number != self.1);
        self.0.wake();
    }
}

pub(super) fn concerns(path: &Path, top: &Path) -> bool {
    paths::is_at_or_under(&path.to_string_lossy(), &top.to_string_lossy())
}

/// Whether what is at `path` may be another one by this rename.
pub(super) fn is_renamed(path: &Path, from: &Path, to: &Path) -> bool {
    concerns(path, from) || concerns(path, to)
}

/// Whether a rename changes what is in the folder `dir`, or its own name.
fn touches(dir: &Path, from: &Path, to: &Path) -> bool {
    let dir_key = key(dir);
    [from, to].iter().any(|at| at.parent().is_some_and(|parent| key(parent) == dir_key) || concerns(dir, at))
}

impl Shared {
    /// Begin a rename: nothing at either name is sent from here on, once what was just
    /// about to be is open.
    pub(super) fn start_renaming(&self, from: &Path, to: &Path) -> Renaming<'_> {
        let number = self.sends.fetch_add(1, Ordering::Relaxed);
        lock(&self.renaming).push(Rename { number, from: from.into(), to: to.into() });
        let opening = || {
            let sending = lock(&self.sending);
            let ours = sending.iter().filter(|(path, _)| [from, to].iter().any(|top| concerns(Path::new(path), top)));
            ours.map(|(_, s)| OPENED_WITHIN.saturating_sub(s.since.elapsed())).max().filter(|left| !left.is_zero())
        };
        while opening().is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Renaming(self, number)
    }

    pub(super) fn is_renaming(&self, path: &Path) -> bool {
        lock(&self.renaming).iter().any(|r| is_renamed(path, &r.from, &r.to))
    }

    /// Whether something in `dir`, or a folder around it, is being renamed: names here and on the
    /// server may differ until that is over.
    pub(super) fn is_renaming_in(&self, dir: &Path) -> bool {
        lock(&self.renaming).iter().any(|r| touches(dir, &r.from, &r.to))
    }

    /// Whether something is being renamed that is at `top` or under it, or comes there.
    pub(super) fn is_renaming_under(&self, top: &Path) -> bool {
        lock(&self.renaming).iter().any(|r| concerns(&r.from, top) || concerns(&r.to, top))
    }

    /// The names of what is being renamed, old and new.
    pub(super) fn renames_under_way(&self) -> Vec<(PathBuf, PathBuf)> {
        lock(&self.renaming).iter().map(|r| (r.from.clone(), r.to.clone())).collect()
    }

    /// The server starts or ends following the rename of `from`.
    pub(super) fn note_rename(&self, from: &Path, to: &Path) {
        lock(&self.renames).note(from, to);
    }

    pub(super) fn renames_so_far(&self) -> u64 {
        lock(&self.renames).count
    }

    /// Whether a rename changed what is in `dir`, or its name, since there were `count` of them.
    pub(super) fn renamed_in_since(&self, dir: &Path, count: u64) -> bool {
        lock(&self.renames).any_in_since(dir, count)
    }

    /// Whether what is at `path` may be another one, by a rename since there were `count` of them.
    pub(super) fn renamed_at_since(&self, path: &Path, count: u64) -> bool {
        lock(&self.renames).any_since(count, |from, to| is_renamed(path, from, to))
    }

    /// Whether another rename than that of `from` to `to` concerned either, since there were `count`.
    pub(super) fn renamed_otherwise_since(&self, from: &Path, to: &Path, count: u64) -> bool {
        lock(&self.renames).any_since(count, |old, new| {
            (old, new) != (from, to) && [from, to].iter().any(|at| is_renamed(at, old, new))
        })
    }

    /// The file at `path` is about to be sent. The number finds it again if a program renames
    /// it before `note_sent`.
    pub(super) fn start_sending(&self, path: &Path) -> u64 {
        let number = self.sends.fetch_add(1, Ordering::Relaxed);
        lock(&self.sending).insert(key(path), Sending { number, since: Instant::now() });
        number
    }

    /// The path key that the file being sent as `number` goes by now.
    pub(super) fn sent_as(&self, number: u64) -> Option<String> {
        lock(&self.sending).iter().find(|(_, s)| s.number == number).map(|(path, _)| path.clone())
    }

    /// As `sent_as`, and the sending is over with it.
    pub(super) fn stop_sending(&self, number: u64) -> Option<String> {
        lock(&self.sending).extract_if(|_, s| s.number == number).next().map(|(path, _)| path)
    }

    /// Whether the file being sent as `number` can be opened (again) under `path`: no program
    /// renamed it meanwhile, or can before it is open.
    pub(super) fn may_open(&self, number: u64, path: &Path) -> bool {
        let renewed =
            lock(&self.sending).get_mut(&key(path)).filter(|s| s.number == number).map(|s| s.since = Instant::now());
        renewed.is_some() && !self.is_renaming(path)
    }
}
