//! What a save of a local file leaves behind: the version each synced path holds,
//! files sent but not yet marked synced, and refused saves kept as conflicted copies.

use std::path::Path;
use std::sync::atomic::Ordering;

use super::local;
use super::worker::{Shared, lock};
use crate::backend::{BackendResult, CONFLICT, Entry};
use crate::core::Node;
use crate::paths;
use crate::sync_plan::{self, Local, Stamp};

/// How a local file's save went.
pub(super) enum Saved {
    Replaced,
    /// Someone else saved first; the local edit went up as a conflicted copy.
    Conflicted,
}

impl Shared {
    pub(super) fn note_synced(&self, path: &Path, stamp: &Stamp) {
        let now = (stamp.id.clone(), stamp.version);
        let before = lock(&self.synced).insert(paths::key(&path.to_string_lossy()), now.clone());
        if before != Some(now) {
            self.synced_changed.store(true, Ordering::Relaxed);
        }
    }

    /// The version a file written over the synced copy of `id` at `path` started from.
    pub(super) fn synced_version(&self, path: &Path, id: &str) -> Option<i64> {
        lock(&self.synced).get(&paths::key(&path.to_string_lossy())).filter(|(sid, _)| sid == id).map(|(_, v)| *v)
    }

    /// The server file and version `path` last held when it was synced.
    pub(super) fn synced_at(&self, path: &Path) -> Option<(String, i64)> {
        lock(&self.synced).get(&paths::key(&path.to_string_lossy())).cloned()
    }

    /// The server file a new file at `path` saves into, and the version to check, when the
    /// server renamed that file while its program held it (see `sync_plan::renamed_while_open`).
    pub(super) fn renamed_away(&self, path: &Path, local: &[Local], server: &[Entry]) -> Option<(String, Option<i64>)> {
        let (id, version) = self.synced_at(path)?;
        sync_plan::renamed_while_open(local, server, &id).then(|| (id, sync_plan::base(version)))
    }

    /// Mark a file already on the server synced; false while its app still holds it.
    pub(super) fn mark_sent(&self, path: &Path, key: &str) -> bool {
        let Some((id, version)) = lock(&self.synced).get(key).cloned() else {
            lock(&self.sent).remove(key);
            return true;
        };
        let marked = local::adopt(path, &Stamp { id, version }).is_ok();
        if marked {
            lock(&self.sent).remove(key);
        }
        marked
    }

    /// A file deleted moments ago and now written again at the same path keeps its
    /// server id, and the version it was synced at (a save that deletes and rewrites).
    /// The deleted file's stamp lags when it was uploaded while its app held it (an
    /// .xls Excel marked as in use), so the newer version uploaded from here wins.
    pub(super) fn take_delete(&self, path: &Path) -> Option<(String, i64)> {
        let (id, stamped, _, _) = lock(&self.deletes).remove(&paths::key(&path.to_string_lossy()))?;
        let version = self.synced_version(path, &id).map_or(stamped, |synced| synced.max(stamped));
        Some((id, version))
    }

    /// Replace a server file with the local one. If someone else saved after this
    /// copy was synced, the server refuses; the local edit is then uploaded beside
    /// it as a conflicted copy, so neither save is lost.
    pub(super) fn save(
        &self,
        folder: &Node,
        id: &str,
        server_name: &str,
        path: &Path,
        base: BackendResult<Option<i64>>,
    ) -> Result<Saved, String> {
        match base.and_then(|base| self.core.backend().replace(id, server_name, path, base)) {
            Ok(_) => Ok(Saved::Replaced),
            Err(err) if err == CONFLICT => {
                self.core.save_beside(folder.id.as_deref(), server_name, path)?;
                Ok(Saved::Conflicted)
            }
            Err(err) => Err(err),
        }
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
