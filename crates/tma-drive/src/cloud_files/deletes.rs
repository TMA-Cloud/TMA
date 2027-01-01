//! Deletes on their way to the server. Each waits a moment, so a save that deletes and
//! rewrites a file keeps its id, and is looked into again before it is sent: what someone
//! changed meanwhile stays, and comes back here.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::local;
use super::saves::key;
use super::worker::{Again, Shared, lock};
use crate::backend::Entry;
use crate::paths;
use crate::sync_plan::{self, Stamp};

/// A server delete waits this long, so a save that deletes and rewrites a file keeps its id.
const DELETE_GRACE: Duration = Duration::from_secs(4);
/// A delete the server refuses this often (no permission, say) is given up.
const DELETE_TRIES: u32 = 5;
/// The last deletes are sent until this long after the drive was told to stop; the app
/// waits 15 seconds for all of it.
const LAST_DELETES: Duration = Duration::from_secs(13);

/// Something deleted here that the server still has.
#[derive(Debug, Clone)]
pub(super) struct Pending {
    pub id: String,
    /// The version its placeholder was synced at.
    pub version: i64,
    pub path: PathBuf,
    pub is_dir: bool,
    again: Again,
    refused: u32,
}

impl Pending {
    /// Whether it is this very item at the path: Windows did not delete it after all.
    fn is_still_there(&self) -> bool {
        local::stamp(&self.path).is_some_and(|stamp| stamp.id == self.id)
    }

    fn is_at_or_under(&self, root: &Path) -> bool {
        paths::is_at_or_under(&self.path.to_string_lossy(), &root.to_string_lossy())
    }

    #[cfg(test)]
    pub fn hurry(&mut self) {
        self.again.hurry();
    }
}

enum Outcome {
    /// In the trash, or there is nothing to delete any more.
    Done,
    /// The server's copy stays, and comes back here.
    Kept,
    /// The server did not answer.
    Unanswered,
    Refused,
}

impl Shared {
    pub fn queue_delete(&self, id: String, version: i64, path: PathBuf, is_dir: bool) {
        // What is written there anew is checked against it, also when that has to be sent twice.
        // The stamp lags when the file was uploaded while its app held it (an .xls does).
        let version = self.synced_version(&path, &id).map_or(version, |synced| synced.max(version));
        if !is_dir {
            self.note_synced(&path, &Stamp { id: id.clone(), version });
        }
        let key = paths::key(&path.to_string_lossy());
        let again = Again::after(DELETE_GRACE);
        lock(&self.deletes).insert(key, Pending { id, version, path, is_dir, again, refused: 0 });
        self.wake();
    }

    /// The server items that are not to be shown now, each with the path key it had here: deleted
    /// ones, and those that are still to be followed.
    pub(super) fn absent(&self) -> HashMap<String, String> {
        let mut absent = self.strays();
        absent.extend(lock(&self.deletes).values().map(|d| (d.id.clone(), key(&d.path))));
        absent
    }

    /// Remember what the server has in `dir` that is not shown there, as it was at another path
    /// here: someone renamed or moved it meanwhile.
    pub(super) fn note_hidden(&self, dir: &Path, server: &[Entry], absent: &HashMap<String, String>) {
        let is_elsewhere = |e: &&Entry| absent.get(&e.id).is_some_and(|at| *at != key(&dir.join(&e.name)));
        let here = server.iter().filter(is_elsewhere);
        lock(&self.hidden).extend(here.map(|e| (e.id.clone(), dir.to_path_buf())));
    }

    /// Show what is not absent any more, where the server has it.
    pub(super) fn show_hidden(&self) {
        if lock(&self.hidden).is_empty() {
            return;
        }
        let absent = self.absent();
        let dirs: HashSet<PathBuf> =
            lock(&self.hidden).extract_if(|id, _| !absent.contains_key(id)).map(|(_, dir)| dir).collect();
        for dir in dirs {
            self.forget_listing(&dir);
            self.resync_folder(&dir);
        }
    }

    /// A folder from the server gets the name `path`. What was deleted in an earlier one of that
    /// name, and what files there held, is not for what is saved in this one.
    pub(super) fn take_name(&self, path: &Path) {
        let name = key(path);
        lock(&self.synced).retain(|file, _| !paths::is_at_or_under(file, &name));
        self.synced_changed.store(true, Ordering::Relaxed);
        let mut deletes = lock(&self.deletes);
        let old: Vec<_> = deletes.extract_if(|at, _| paths::is_at_or_under(at, &name)).map(|(_, d)| d).collect();
        deletes.extend(old.into_iter().map(|d| (d.id.clone(), d)));
    }

    /// The folder `from` is called `to` now, with what was deleted in it.
    pub(super) fn move_deletes(&self, from: &Path, to: &Path) {
        let is_in = |path: &str| path != key(from) && paths::is_at_or_under(path, &key(from));
        let mut deletes = lock(&self.deletes);
        let moved: Vec<Pending> = deletes.extract_if(|at, _| is_in(at)).map(|(_, d)| d).collect();
        for mut item in moved {
            item.path = paths::moved_path(&item.path, from, to);
            deletes.insert(key(&item.path), item);
        }
        drop(deletes);
        for dir in lock(&self.hidden).values_mut() {
            *dir = paths::moved_path(dir, from, to);
        }
    }

    /// Item `id` stays after all.
    pub(super) fn forget_delete(&self, id: &str) {
        lock(&self.deletes).retain(|_, d| d.id != id);
    }

    /// Send the deletes that are due. What is in a folder goes before the folder.
    pub(super) fn run_deletes(&self) {
        self.send_deletes(|d| d.again.is_due(), || !self.stopping());
    }

    pub(super) fn has_deletes_at(&self, path: &Path) -> bool {
        lock(&self.deletes).values().any(|d| d.is_at_or_under(path))
    }

    /// Send the deletes of `path` and what was in it now, before something new takes its name:
    /// its old contents would come back in that. False while some are still to be sent.
    pub(super) fn finish_deletes_at(&self, path: &Path) -> bool {
        // It can take long, and someone may change what still waits.
        self.core.by_recent_listings(|| self.send_deletes(|d| d.is_at_or_under(path), || true));
        !self.has_deletes_at(path)
    }

    /// Send all that wait as the drive stops, giving up when the server does not answer:
    /// what is left comes back at the next start.
    pub(super) fn finish_deletes(&self) {
        let until = self.stopped_at().unwrap_or_else(Instant::now) + LAST_DELETES;
        self.send_deletes(|_| true, || Instant::now() < until);
    }

    fn send_deletes(&self, which: impl Fn(&Pending) -> bool, go_on: impl Fn() -> bool) {
        let mut due: Vec<(String, Pending)> =
            lock(&self.deletes).iter().filter(|(_, d)| which(d)).map(|(k, d)| (k.clone(), d.clone())).collect();
        due.sort_by_key(|(_, item)| std::cmp::Reverse(item.path.as_os_str().len()));
        let mut listed: HashSet<PathBuf> = HashSet::new();
        for (key, item) in due {
            if !go_on() {
                break;
            }
            let Some(parent) = item.path.parent().map(Path::to_path_buf) else { continue };
            // Kept a moment ago, because of something in it.
            if lock(&self.deletes).get(&key).is_none_or(|d| d.id != item.id) {
                continue;
            }
            // The listing the check goes by must not be from before the delete.
            if listed.insert(parent.clone()) {
                self.forget_listing(&parent);
            }
            let waits = item.is_dir && self.has_pending_under(&item.path);
            let outcome = if waits { Outcome::Unanswered } else { self.send_delete(&item, &parent) };
            match outcome {
                Outcome::Done => self.settle_delete(&key, &item.id),
                Outcome::Kept => {
                    log::warn!("[drive] {} was changed on the server and stays there", item.path.display());
                    self.keep(&item.path);
                }
                Outcome::Refused if item.refused + 1 >= DELETE_TRIES => {
                    log::warn!("[drive] gave up deleting {}", item.path.display());
                    self.keep(&item.path);
                }
                Outcome::Unanswered if self.stopping() && !waits => break,
                Outcome::Unanswered => self.delay_delete(&key, &item.id, 0),
                Outcome::Refused => self.delay_delete(&key, &item.id, 1),
            }
        }
        for dir in listed {
            self.forget_listing(&dir);
        }
    }

    pub(super) fn forget_listing(&self, dir: &Path) {
        if let Some(rel) = self.rel(dir) {
            self.core.invalidate(&rel);
        }
    }

    fn has_pending_under(&self, dir: &Path) -> bool {
        lock(&self.deletes).values().any(|d| d.path != dir && d.path.starts_with(dir))
    }

    /// Give up deleting `path`, and with it the folders around it: the trash would take it along.
    fn keep(&self, path: &Path) {
        let mut parents = Vec::new();
        lock(&self.deletes).retain(|_, d| {
            let holds = path.starts_with(&d.path);
            if holds {
                parents.extend(d.path.parent().map(Path::to_path_buf));
            }
            !holds
        });
        for dir in parents {
            self.relist(&dir);
        }
    }

    /// Unless the path was deleted anew meanwhile, as another item.
    pub(super) fn settle_delete(&self, key: &str, id: &str) {
        let mut deletes = lock(&self.deletes);
        if deletes.get(key).is_some_and(|d| d.id == id) {
            deletes.remove(key);
        }
    }

    fn delay_delete(&self, key: &str, id: &str, refused: u32) {
        if let Some(d) = lock(&self.deletes).get_mut(key).filter(|d| d.id == id) {
            d.again = d.again.later();
            d.refused += refused;
        }
    }

    /// Whether something new is at the path of an item that has to go all the same: a folder,
    /// what was in one, or a file where a folder is now.
    fn is_replaced(&self, item: &Pending) -> bool {
        let with_folder = item.is_dir
            || item.path.is_dir()
            || lock(&self.deletes).values().any(|d| d.is_dir && d.path != item.path && item.path.starts_with(&d.path));
        with_folder && !item.is_still_there()
    }

    /// The deleted folder that `dir`, made here since, or one around it has the name of, if
    /// the server still has that: what is in `dir` must not go into the old one.
    pub(super) fn replaced_folder(&self, dir: &Path) -> Option<PathBuf> {
        let deletes = lock(&self.deletes);
        // One from the server is another one, that someone gave the name since.
        let above =
            deletes.values().filter(|d| d.is_dir && dir.starts_with(&d.path) && local::stamp(&d.path).is_none());
        above.map(|d| d.path.clone()).min_by_key(|path| path.as_os_str().len())
    }

    fn send_delete(&self, item: &Pending, parent: &Path) -> Outcome {
        match item.path.try_exists() {
            Ok(false) => {}
            Ok(true) if self.is_replaced(item) => {}
            // Still there, or written again: its save finds the server's copy by name.
            Ok(true) => return Outcome::Done,
            Err(_) => return Outcome::Unanswered,
        }
        let now = match self.folder(parent) {
            Ok(Some(node)) => match self.server(&node) {
                Some(entries) => entries.iter().find(|e| e.id == item.id).map(|e| e.version),
                None => return Outcome::Unanswered,
            },
            // The folder has another name there now, or went first.
            Ok(None) => match self.core.backend().current_version(&item.id) {
                Ok(version) => version,
                Err(_) => return Outcome::Unanswered,
            },
            Err(_) => return Outcome::Unanswered,
        };
        let Some(now) = now else {
            // Gone already, or moved to another folder by someone. It was not shown there so far.
            return match self.core.backend().current_version(&item.id) {
                Ok(None) => Outcome::Done,
                Ok(Some(_)) => {
                    self.relist_tree(&self.root);
                    Outcome::Done
                }
                Err(_) => Outcome::Unanswered,
            };
        };
        let synced = self.synced_version(&item.path, &item.id).map_or(item.version, |v| v.max(item.version));
        if !sync_plan::as_synced(item.is_dir, synced, now) {
            return Outcome::Kept;
        }
        match self.core.backend().delete(&item.id) {
            Ok(()) => {
                self.forget_synced(&item.path, &item.id);
                Outcome::Done
            }
            Err(err) => {
                log::warn!("[drive] delete of {} failed: {err}", item.path.display());
                Outcome::Refused
            }
        }
    }
}
