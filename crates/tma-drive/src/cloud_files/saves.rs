//! What a save of a local file leaves behind: the version each synced path holds,
//! files sent but not yet marked synced, and refused saves kept as conflicted copies.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::local;
use super::worker::{Shared, lock};
use crate::backend::{BackendResult, CONFLICT, Entry, GONE};
use crate::core::Node;
use crate::paths;
use crate::sync_plan::{self, Stamp};

/// What a save goes into: a server file, and the version to check or why there is no saving over it.
pub(super) type Target = (String, BackendResult<Option<i64>>);

/// How a local file's save went.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Saved {
    /// It is this server file and version now.
    There(Stamp),
    /// It went up as a conflicted copy, and its place here belongs to this server file.
    Beside(String),
}

/// What is noted of a local file goes by this.
pub(super) fn key(path: &Path) -> String {
    paths::key(&path.to_string_lossy())
}

impl Shared {
    pub(super) fn note_synced(&self, path: &Path, stamp: &Stamp) {
        let now = (stamp.id.clone(), stamp.version);
        let before = lock(&self.synced).insert(key(path), now.clone());
        if before != Some(now) {
            self.synced_changed.store(true, Ordering::Relaxed);
        }
    }

    /// Note what the files in `dir` were seen to hold when there had been `moves`. `None` when
    /// one changed what is in it since: a name may be another file's by now.
    pub(super) fn note_unless_moved<'a>(
        &self,
        dir: &Path,
        files: impl Iterator<Item = (&'a str, &'a Stamp)>,
        moves: u64,
    ) -> Option<()> {
        let mut synced = lock(&self.synced);
        if lock(&self.moves).any_in_since(dir, moves) {
            return None;
        }
        for (name, stamp) in files {
            let now = (stamp.id.clone(), stamp.version);
            if synced.insert(key(&dir.join(name)), now.clone()) != Some(now) {
                self.synced_changed.store(true, Ordering::Relaxed);
            }
        }
        Some(())
    }

    /// The file sent as `number` is this server file and version now, or was not saved as one.
    /// Returns what it is called by now: a program may have renamed it meanwhile. `None` if one
    /// moved another file into its place.
    pub(super) fn note_sent(&self, number: u64, stamp: Option<&Stamp>) -> Option<PathBuf> {
        let mut synced = lock(&self.synced);
        let now = self.stop_sending(number)?;
        if let Some(stamp) = stamp {
            synced.insert(now.clone(), (stamp.id.clone(), stamp.version));
            self.synced_changed.store(true, Ordering::Relaxed);
        }
        Some(PathBuf::from(now))
    }

    /// As `note_sent`, for what is still to be marked synced at the end of the pass: a program may
    /// rename it, or another file over it, before that.
    pub(super) fn note_went_up(&self, number: u64, stamp: &Stamp) {
        let mut synced = lock(&self.synced);
        if let Some(now) = self.sent_as(number) {
            synced.insert(now, (stamp.id.clone(), stamp.version));
            self.synced_changed.store(true, Ordering::Relaxed);
        }
    }

    /// The folder `dir` was filled from this listing, but for what was `here` before. `None` when
    /// it or something in it was renamed since there had been `moves`.
    pub(super) fn note_listed(&self, dir: &Path, entries: &[Entry], here: &[String], moves: u64) -> Option<()> {
        let files = entries.iter().filter(|e| !e.is_folder && !here.contains(&paths::key(&e.name)));
        let stamps: Vec<_> = files.map(|e| (e.name.as_str(), Stamp::of(e))).collect();
        self.note_unless_moved(dir, stamps.iter().map(|(name, stamp)| (*name, stamp)), moves)
    }

    /// The file at `path` is in the trash: what is written there later is another one.
    pub(super) fn forget_synced(&self, path: &Path, id: &str) {
        let mut synced = lock(&self.synced);
        if synced.get(&key(path)).is_some_and(|(sid, _)| sid == id) {
            synced.remove(&key(path));
        }
        self.synced_changed.store(true, Ordering::Relaxed);
    }

    /// The version a file written over the synced copy of `id` at `path` started from.
    pub(super) fn synced_version(&self, path: &Path, id: &str) -> Option<i64> {
        lock(&self.synced).get(&key(path)).filter(|(sid, _)| sid == id).map(|(_, v)| *v)
    }

    /// The server file and version `path` last held when it was synced.
    pub(super) fn synced_at(&self, path: &Path) -> Option<(String, i64)> {
        lock(&self.synced).get(&key(path)).cloned()
    }

    /// The server file and version `path` holds here, or held until it was deleted or
    /// renamed away: whichever is newest, as a stamp lags while an app holds its file.
    pub(super) fn last_held(&self, path: &Path) -> Option<(String, i64)> {
        let deleted = || {
            let deletes = lock(&self.deletes);
            deletes.get(&key(path)).filter(|d| self.is_last_at(path, &d.id)).map(|d| (d.id.clone(), d.version))
        };
        let Some((id, version)) = local::stamp(path).map(|s| (s.id, s.version)).or_else(deleted) else {
            return self.synced_at(path);
        };
        let version = self.synced_version(path, &id).map_or(version, |synced| synced.max(version));
        Some((id, version))
    }

    /// Whether no other file than `id` has been at `path` since: one of that name may have come
    /// from the server while the delete of this one waits.
    fn is_last_at(&self, path: &Path, id: &str) -> bool {
        self.synced_at(path).is_none_or(|(last, _)| last == id)
    }

    /// The server file a new file at `path` saves into, and the version to check, when the
    /// server renamed that file while its program held it (see `sync_plan::renamed_while_open`).
    pub(super) fn renamed_away(&self, path: &Path, server: &[Entry]) -> Option<(String, Option<i64>)> {
        let (id, version) = self.synced_at(path)?;
        let here = local::read(path.parent()?).ok()?.items;
        sync_plan::renamed_while_open(&here, server, &id).then(|| (id, sync_plan::base(version)))
    }

    /// Mark a file already on the server synced, which holds what was `sent`; false while its app
    /// still holds it.
    pub(super) fn mark_sent(&self, path: &Path, key: &str, sent: &local::Snapshot) -> bool {
        let Some((id, version)) = lock(&self.synced).get(key).cloned() else {
            lock(&self.sent).remove(key);
            return true;
        };
        let marked = local::adopt(path, &Stamp { id, version }, sent).is_ok();
        if marked {
            self.forget_seen(path);
            lock(&self.sent).remove(key);
            // What someone saved while the app held it could not come down before.
            if let Some(dir) = path.parent() {
                self.relist(dir);
            }
        }
        marked
    }

    /// A file deleted moments ago and now written again at the same path keeps its
    /// server id, and the version it was synced at (a save that deletes and rewrites).
    /// The deleted file's stamp lags when it was uploaded while its app held it (an
    /// .xls Excel marked as in use), so the newer version uploaded from here wins.
    pub(super) fn take_delete(&self, path: &Path) -> Option<(String, i64)> {
        let deleted = {
            let mut deletes = lock(&self.deletes);
            deletes.get(&key(path)).filter(|d| !d.is_dir && self.is_last_at(path, &d.id))?;
            deletes.remove(&key(path))?
        };
        let synced = self.synced_version(path, &deleted.id);
        Some((deleted.id, synced.map_or(deleted.version, |v| v.max(deleted.version))))
    }

    /// Send the file at `path` into its `target`, or as a new file without one. If someone else
    /// saved after this copy was synced, it goes beside theirs as a conflicted copy, so neither
    /// save is lost; if the file is in the trash by now, it is saved anew. `number` is what
    /// `start_sending` gave: the file is opened once for each of these.
    pub(super) fn save(
        &self,
        folder: &Node,
        target: Option<Target>,
        server_name: &str,
        path: &Path,
        number: u64,
    ) -> Result<Saved, String> {
        let backend = self.core.backend();
        let same = || self.may_open(number, path).then_some(()).ok_or("it was renamed meanwhile");
        let made = |(id, version)| Saved::There(Stamp { id, version });
        let Some((id, base)) = target else {
            return backend.upload(folder.id.as_deref(), server_name, path).map(made);
        };
        let taken = match base.and_then(|base| backend.replace(&id, server_name, path, base)) {
            Ok(version) => return Ok(made((id, version))),
            Err(err) if err == CONFLICT => {
                same()?;
                // This very save, when the app closed or the answer got lost after it arrived.
                if let Some(version) = self.core.version_if_same(&id, path) {
                    return Ok(made((id, version)));
                }
                id
            }
            Err(err) if err == GONE => {
                self.core.invalidate(&folder.path);
                let server = self.server(folder).ok_or("no answer about the folder")?;
                let name = paths::leaf(&path.to_string_lossy()).to_string();
                match server.into_iter().find(|e| !e.is_folder && paths::same_name(&e.name, &name)) {
                    Some(another) => {
                        same()?;
                        // A backup of this very save may have been put there.
                        if let Some(version) = self.core.version_if_same(&another.id, path) {
                            return Ok(made((another.id, version)));
                        }
                        another.id
                    }
                    None => {
                        same()?;
                        log::info!("[drive] {} was deleted on the server and is saved anew", path.display());
                        return backend.upload(folder.id.as_deref(), server_name, path).map(made);
                    }
                }
            }
            Err(err) => return Err(err),
        };
        same()?;
        self.core.save_beside(folder.id.as_deref(), server_name, path)?;
        Ok(Saved::Beside(taken))
    }

    /// Where the synced versions are kept between runs: what was saved here while the app
    /// was closed is then still checked against the version it started from.
    fn synced_file(&self) -> std::path::PathBuf {
        // In a folder of its own: loose files there are cleared out when the drive starts.
        self.core.staging().join("synced").join("versions.txt")
    }

    pub(super) fn load_synced(&self) {
        if let Ok(text) = std::fs::read_to_string(self.synced_file()) {
            let mut synced = sync_plan::read_synced(&text);
            synced.retain(|path, _| Path::new(path).exists());
            *lock(&self.synced) = synced;
        }
    }

    /// Write the synced versions down if they changed since last time.
    pub(super) fn store_synced(&self) {
        if !self.synced_changed.swap(false, Ordering::Relaxed) {
            return;
        }
        let text = sync_plan::write_synced(&lock(&self.synced));
        // Through a second file, so one cut off halfway never replaces a whole one.
        let (file, fresh) = (self.synced_file(), self.synced_file().with_extension("new"));
        let stored = std::fs::create_dir_all(file.with_file_name(""))
            .and_then(|()| std::fs::write(&fresh, &text))
            .and_then(|()| std::fs::rename(&fresh, &file));
        if let Err(err) = stored {
            log::warn!("[drive] could not keep the synced versions: {err}");
            self.synced_changed.store(true, Ordering::Relaxed);
        }
    }
}
