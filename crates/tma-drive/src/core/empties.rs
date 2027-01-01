//! Empty new files. Many programs create a file empty and write it a moment later, so an
//! empty one goes to the server only once it has stayed that way for a while.

use std::time::{Duration, Instant};

use jiff::Timestamp;

use super::notes::Note;
use super::{Core, Node, lock, times};
use crate::paths;

/// How long a new file has to stay empty after it was used.
const WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Empty {
    pub modified: Timestamp,
    /// When it was closed, or opened again since: a program may be about to write it.
    pub used: Instant,
}

impl Core {
    pub(super) fn track_empty(&self, path: &str, modified: Timestamp) {
        let new = Empty { modified, used: Instant::now() };
        self.is_only_here(path);
        lock(&self.local_empty).insert(path.to_string(), new);
    }

    /// Whether it was tracked.
    pub(super) fn untrack_empty(&self, path: &str) -> bool {
        lock(&self.local_empty).extract_if(|p, _| paths::same_name(p, path)).count() > 0
    }

    /// Whether there was one.
    pub(super) fn move_empty(&self, from: &str, to: &str) -> bool {
        let mut empties = lock(&self.local_empty);
        let moved: Vec<_> = empties.extract_if(|path, _| paths::same_name(path, from)).collect();
        let any = !moved.is_empty();
        if any {
            empties.retain(|path, _| !paths::same_name(path, to));
        }
        empties.extend(moved.into_iter().map(|(_, empty)| (to.to_string(), empty)));
        any
    }

    /// All those at `from` or in it.
    pub(super) fn move_empties(&self, from: &str, to: &str) {
        let mut empties = lock(&self.local_empty);
        let moved: Vec<_> = empties.extract_if(|path, _| paths::is_at_or_under(path, from)).collect();
        empties.extend(moved.into_iter().map(|(path, empty)| (paths::moved(&path, from, to), empty)));
    }

    /// Whether there is one.
    pub(super) fn open_empty(&self, path: &str) -> bool {
        let mut empties = lock(&self.local_empty);
        let empty = empties.iter_mut().find(|(p, _)| paths::same_name(p, path));
        empty.map(|(_, empty)| empty.used = Instant::now()).is_some()
    }

    pub(super) fn date_empty(&self, path: &str, at: Timestamp) -> bool {
        let mut empties = lock(&self.local_empty);
        let empty = empties.iter_mut().find(|(p, _)| paths::same_name(p, path));
        empty.map(|(_, empty)| empty.modified = at).is_some()
    }

    /// Those in a folder, listed beside its server items.
    pub(super) fn empty_nodes(&self, folder: &str) -> Vec<Node> {
        let empties = lock(&self.local_empty);
        let here = empties.iter().filter(|(path, _)| paths::parent(path).is_some_and(|p| paths::same_name(&p, folder)));
        here.map(|(path, e)| Node { modified: e.modified, ..Node::new(path.clone(), None, false) }).collect()
    }

    /// Those at `root` or in it, for something about to happen to that. It has to come before the
    /// kept saves are looked at: see `keep_empty`.
    pub(super) fn take_empties(&self, root: &str) -> Vec<(String, Empty)> {
        // Not in the middle of that, or one deleted now would be kept for a moment.
        let _one = lock(&self.unsaved.noting);
        lock(&self.local_empty).extract_if(|path, _| paths::is_at_or_under(path, root)).collect()
    }

    /// Nothing happened after all.
    pub(super) fn give_back_empties(&self, taken: Vec<(String, Empty)>) {
        lock(&self.local_empty).extend(taken);
    }

    /// Have those that stayed empty sent like any save that is kept here, or `all` of them, as
    /// the drive closes. Whether there were any.
    pub(super) fn keep_empties(&self, all: bool) -> bool {
        let mut any = false;
        loop {
            let mut changed = false;
            let due: Vec<(String, Empty)> =
                lock(&self.local_empty).iter().map(|(path, empty)| (path.clone(), *empty)).collect();
            for (path, empty) in due {
                // What was renamed away from there is still the file's contents on the server.
                let waits = empty.used.elapsed() < WAIT || self.is_hidden(&path);
                if waits && !all {
                    continue;
                }
                match self.keep_empty(&path, empty) {
                    Ok(true) => any = true,
                    Ok(false) => changed = true,
                    Err(err) => log::warn!("[drive] the empty file {path} is not sent yet: {err}"),
                }
            }
            // One renamed just now is still to be kept, by its new name.
            if !all || !changed {
                return any;
            }
        }
    }

    /// False if it was used, renamed or deleted meanwhile. Whoever does that takes it off the list
    /// before looking for kept saves, so either finds it there or this finds it gone.
    fn keep_empty(&self, path: &str, empty: Empty) -> std::io::Result<bool> {
        let _one = lock(&self.unsaved.noting);
        // The ones before it may have taken a while.
        if lock(&self.local_empty).get(path) != Some(&empty) {
            return Ok(false);
        }
        let staged = self.new_staging_file();
        std::fs::File::create(&staged)?.set_modified(times::to_system(empty.modified))?;
        let note = Note { account: self.account(), id: None, version: 0, path: path.to_string() };
        let file = self.keep_file(&staged, &note)?;
        self.kept_changed();
        let kept = lock(&self.local_empty).extract_if(|p, now| p == path && *now == empty).count() > 0;
        if kept {
            // What a program that has it open saves takes its place.
            self.opened_kept(path, file);
        } else {
            self.drop_kept(&file);
        }
        Ok(kept)
    }

    /// Send the new files that stayed empty.
    pub(super) fn send_empties(&self) {
        if self.keep_empties(false) {
            self.retry_unsaved();
        }
    }
}
