//! Which files were seen at the paths of documents that Windows does not ask the drive about, so
//! that `follow.rs` can tell later what became of them, and which document a file is.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::cfapi::{self, FileId};
use super::saves::key;
use super::worker::{Shared, lock};
use crate::paths;
use crate::sync_plan;

/// Windows tells of a rename within this.
const TOLD_WITHIN: Duration = Duration::from_secs(60);

/// A file seen at the path of a document.
#[derive(Debug, Clone)]
pub(super) struct Seen {
    pub id: FileId,
    pub path: PathBuf,
    /// The key of `path`, made once: there may be thousands of these.
    pub key: String,
    pub order: u64,
    /// The `order` of the first of the files that this is a later save of.
    pub since: u64,
    /// Under a scratch name when it was last looked for.
    pub backup: bool,
    /// Where it was found since, under another real name: a later save may be another file there.
    pub at: Option<Spot>,
    /// Since when it has been waiting for its folder to be on the server.
    pub waits: Option<Instant>,
}

/// A place in the drive folder, also after the folders around it were moved or renamed.
#[derive(Debug, Clone)]
pub(super) struct Spot {
    pub dir: FileId,
    pub name: String,
}

impl Spot {
    pub fn of(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().into_owned();
        Some(Self { dir: cfapi::file_id(path.parent()?).ok()?, name })
    }

    fn is(&self, other: &Self) -> bool {
        self.dir == other.dir && paths::same_name(&self.name, &other.name)
    }

    pub fn path(&self, root: &Path) -> Option<PathBuf> {
        Some(cfapi::find_file(root, self.dir).ok()??.join(&self.name))
    }
}

/// All of them, found by path or by file. A file moved over a document is noted at both paths.
#[derive(Debug, Default)]
pub(super) struct SeenFiles {
    at: HashMap<String, Vec<Seen>>,
    keys: HashMap<FileId, Vec<String>>,
}

impl SeenFiles {
    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }

    /// Those seen at one path, oldest first.
    pub fn at(&self, key: &str) -> &[Seen] {
        self.at.get(key).map_or(&[], Vec::as_slice)
    }

    pub fn at_mut(&mut self, key: &str) -> &mut [Seen] {
        self.at.get_mut(key).map_or(&mut [], Vec::as_mut_slice)
    }

    pub fn values(&self) -> impl Iterator<Item = &Seen> {
        self.at.values().flatten()
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut Seen> {
        self.at.values_mut().flatten()
    }

    /// Where the documents were that they were seen as.
    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.at.values().filter_map(|files| files.first()).map(|seen| &seen.path)
    }

    fn of(&self, id: FileId) -> impl Iterator<Item = &Seen> {
        let keys = self.keys.get(&id).into_iter().flatten();
        keys.filter_map(move |key| self.at(key).iter().find(|seen| seen.id == id))
    }

    fn add(&mut self, seen: Seen) {
        let files = self.at.entry(seen.key.clone()).or_default();
        if files.iter().all(|file| file.id != seen.id) {
            self.keys.entry(seen.id).or_default().push(seen.key.clone());
            files.push(seen);
            files.sort_by_key(|seen| seen.order);
        }
    }

    pub fn remove(&mut self, id: FileId, key: &str) {
        let there = self.take(key);
        there.into_iter().filter(|seen| seen.id != id).for_each(|seen| self.add(seen));
    }

    fn take(&mut self, key: &str) -> Vec<Seen> {
        let files = self.at.remove(key).unwrap_or_default();
        for seen in &files {
            if let Some(keys) = self.keys.get_mut(&seen.id) {
                keys.retain(|at| at != key);
                if keys.is_empty() {
                    self.keys.remove(&seen.id);
                }
            }
        }
        files
    }

    fn take_under(&mut self, top: &str) -> Vec<Seen> {
        let keys: Vec<String> = self.at.keys().filter(|at| paths::is_at_or_under(at, top)).cloned().collect();
        keys.iter().flat_map(|key| self.take(key)).collect()
    }
}

impl Shared {
    /// Remember which file is at `path`, unless it is a placeholder, which Windows asks about.
    pub(super) fn see(&self, path: &Path) {
        if self.is_plain(path)
            && let Ok(id) = cfapi::file_id(path)
        {
            self.note_seen(id, path);
        }
    }

    fn note_seen(&self, id: FileId, path: &Path) {
        let order = self.sends.fetch_add(1, Ordering::Relaxed);
        let (path, key) = (path.to_path_buf(), key(path));
        lock(&self.seen).add(Seen { id, path, key, order, since: order, backup: false, at: None, waits: None });
    }

    /// As `see`, for what the watcher reports: only a document of the server is looked at.
    pub(super) fn see_document(&self, path: &Path) {
        if self.synced_at(path).is_some() {
            self.see(path);
        }
        self.see_elsewhere(path);
    }

    /// The file at `path` may be a document that came there from another path, or a later save of it.
    fn see_elsewhere(&self, path: &Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if lock(&self.seen).is_empty() || sync_plan::is_local_only(&name) || !self.is_plain(path) {
            return;
        }
        let Ok(id) = cfapi::file_id(path) else { return };
        let (here, Some(spot)) = (key(path), Spot::of(path)) else { return };
        let mut seen = lock(&self.seen);
        let from: HashSet<String> = seen.of(id).map(|s| s.key.clone()).filter(|key| *key != here).collect();
        for key in from.iter().chain([&here]) {
            let files = seen.at_mut(key).iter_mut().filter(|s| s.id == id);
            files.for_each(|s| s.at = (*key != here).then(|| spot.clone()));
        }
        let is_there = |s: &Seen| s.at.as_ref().is_some_and(|at| at.is(&spot));
        if from.is_empty() {
            let order = self.sends.fetch_add(1, Ordering::Relaxed);
            let later: Vec<Seen> = seen.values().filter(|s| is_there(s)).cloned().collect();
            later.into_iter().for_each(|s| seen.add(Seen { id, order, backup: false, ..s }));
        } else {
            // It took the place of the document that was moved there before.
            seen.values_mut().filter(|s| is_there(s) && !from.contains(&s.key)).for_each(|s| s.at = None);
        }
    }

    pub(super) fn is_plain(&self, path: &Path) -> bool {
        matches!(cfapi::state(path), Ok(None)) && !path.is_dir()
    }

    /// The watcher saw the file now at `to` renamed from `from`, maybe before it was ever seen
    /// there, and after it was seen here.
    pub(super) fn see_renamed(&self, from: &Path, to: &Path) {
        let now = || Some(to).filter(|to| self.is_plain(to)).and_then(|to| cfapi::file_id(to).ok());
        let leaf = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if from.parent() == to.parent() && sync_plan::is_save_backup(&leaf(from), &leaf(to)) {
            // What is saved there now is the same document.
            if let Some(id) = now()
                && self.synced_at(from).is_some()
            {
                self.note_seen(id, from);
            }
            return;
        }
        let first = {
            let mut came = lock(&self.came);
            came.retain(|_, (_, at)| at.elapsed() < TOLD_WITHIN);
            let first = came.remove(&key(from)).map(|(first, _)| first).filter(|p| self.synced_at(p).is_some());
            let first = first.unwrap_or_else(|| from.into());
            if self.synced_at(&first).is_none() {
                // A save of the one at `to`, if that is a document.
                return;
            }
            came.insert(key(to), (first.clone(), Instant::now()));
            first
        };
        let Some(id) = now() else { return };
        for path in [&first, from] {
            if self.synced_at(path).is_some() {
                self.note_seen(id, path);
            }
        }
        // What it was moved over is not what it is.
        let (first, here) = (key(&first), [key(from), key(to)]);
        for at in here.iter().filter(|at| **at != first) {
            let since = self.sends.fetch_add(1, Ordering::Relaxed);
            lock(&self.seen).at_mut(at).iter_mut().filter(|s| s.id == id).for_each(|s| s.since = since);
        }
    }

    /// The file at `path` is a placeholder now.
    pub(super) fn forget_seen(&self, path: &Path) {
        lock(&self.seen).take(&key(path));
    }

    /// The documents seen here whose name is free: what the server still has under it is not
    /// to be shown before it is known what became of them. By id, with their path keys.
    pub(super) fn strays(&self) -> HashMap<String, String> {
        let mut paths: HashSet<PathBuf> = lock(&self.seen).paths().cloned().collect();
        paths.extend(lock(&self.missing).keys().cloned());
        let free = paths.into_iter().filter(|path| matches!(path.try_exists(), Ok(false)));
        free.filter_map(|path| Some((self.synced_at(&path)?.0, key(&path)))).collect()
    }

    pub(super) fn seen_at(&self, path: &Path) -> Vec<Seen> {
        lock(&self.seen).at(&key(path)).to_vec()
    }

    /// The document that file `id` is: the first that it, or an earlier save, was seen as. What
    /// it was moved over since was replaced by it.
    pub(super) fn owner(&self, id: FileId) -> Option<PathBuf> {
        let mut of: Vec<(u64, PathBuf)> = lock(&self.seen).of(id).map(|s| (s.since, s.path.clone())).collect();
        of.sort_by_key(|(since, _)| *since);
        of.into_iter().map(|(_, path)| path).find(|path| self.synced_at(path).is_some())
    }

    /// The files seen under `from` are to be found under `to` once a folder was renamed. What
    /// was at `to` before is gone from there.
    pub(super) fn move_seen(&self, from: &Path, to: &Path) {
        let spot = Spot::of(to);
        let mut seen = lock(&self.seen);
        let moved = seen.take_under(&key(from));
        seen.take_under(&key(to));
        for s in moved {
            let path = paths::moved_path(&s.path, from, to);
            seen.add(Seen { key: key(&path), path, ..s });
        }
        let replaced = |s: &&mut Seen| s.at.as_ref().zip(spot.as_ref()).is_some_and(|(at, spot)| at.is(spot));
        seen.values_mut().filter(replaced).for_each(|s| s.at = None);
    }
}
