//! Renaming and moving items, with all this drive keeps by path.

use super::{Core, FsError, FsResult, lock, scratch};
use crate::paths;

impl Core {
    /// Rename or move; an item already at the destination is replaced (moved to the trash).
    pub fn rename(&self, from: &str, to: &str) -> FsResult<()> {
        let (from, to) = (paths::normalize(from), paths::normalize(to));
        if self.scratch(&from).is_some() {
            return self.rename_scratch(&from, &to);
        }
        let node = self.resolve(&from)?.ok_or(FsError::NotFound)?;
        if from == to {
            return Ok(());
        }
        if !node.is_folder
            && let Some(id) = node.id.as_deref()
            && scratch::is_scratch_name(&to)
            && !scratch::is_scratch_name(&from)
        {
            // An editor's save backup: see `scratch.rs`.
            self.stash_backup(&node, id, &to);
            return Ok(());
        }
        let old_parent = paths::parent(&from).unwrap_or_else(|| paths::ROOT.into());
        let new_parent = paths::parent(&to).ok_or(FsError::AccessDenied)?;
        let new_name = paths::leaf(&to).to_string();
        let Some(id) = node.id.clone() else {
            // A local placeholder only moves locally.
            self.untrack_empty(&from);
            self.untrack_empty(&to);
            self.track_empty(&to);
            self.move_unsaved(&from, &to);
            self.invalidate(&old_parent);
            self.invalidate(&new_parent);
            return Ok(());
        };
        if !paths::is_safe_name(&new_name) {
            return Err(FsError::AccessDenied);
        }
        self.untrack_empty(&to);
        let dest_parent = self.resolve(&new_parent)?;
        let dest_parent_id = dest_parent.as_ref().and_then(|p| p.id.clone());
        let conflict = match self.created_id(&to) {
            Some(cid) if cid != id => Some(cid),
            Some(_) => None,
            None => self
                .find_child(dest_parent_id.as_deref(), &new_name, node.is_folder)?
                .map(|e| e.id)
                .filter(|cid| *cid != id),
        };
        let moves = paths::key(&old_parent) != paths::key(&new_parent);
        if moves && !dest_parent.as_ref().is_some_and(|p| p.is_folder) {
            return Err(FsError::PathNotFound);
        }
        if let Some(conflict) = &conflict {
            if let Err(err) = self.backend.delete(conflict) {
                log::warn!("rename: could not replace the existing item: {err}");
            }
            lock(&self.created).remove(&paths::key(&to));
        }
        let fail = |err: String| {
            log::warn!("rename failed: {err}");
            // Nothing took its place, so it comes back.
            if let Some(Err(err)) = conflict.as_ref().map(|id| self.backend.restore(id)) {
                log::warn!("rename: the item it would have replaced stays in the trash: {err}");
            }
            FsError::AccessDenied
        };
        if moves {
            self.backend.move_to(&id, dest_parent_id.as_deref()).map_err(fail)?;
            self.invalidate(&new_parent);
        }
        if paths::leaf(&from) != new_name {
            self.backend.rename(&id, &self.to_server_name(&new_name)).map_err(fail)?;
        }
        self.rekey_subtree(&from, &to);
        self.move_unsaved(&from, &to);
        self.track_created(&to, &id);
        self.invalidate(&old_parent);
        self.invalidate(&new_parent);
        Ok(())
    }

    fn rekey_subtree(&self, old: &str, new: &str) {
        let old_len = paths::key(old).len();
        let moved: Vec<(String, String)> = {
            let mut created = lock(&self.created);
            let keys: Vec<String> = created.keys().filter(|k| paths::is_at_or_under(k, old)).cloned().collect();
            keys.into_iter()
                .filter_map(|k| created.remove(&k).map(|id| (format!("{new}{}", &k[old_len.min(k.len())..]), id)))
                .collect()
        };
        for (path, id) in moved {
            self.track_created(&path, &id);
        }
        let empties: Vec<String> = {
            let mut set = lock(&self.local_empty);
            let hits: Vec<String> = set.iter().filter(|k| paths::is_at_or_under(k, old)).cloned().collect();
            for h in &hits {
                set.remove(h);
            }
            hits
        };
        for path in empties {
            self.track_empty(&format!("{new}{}", &path[old.len().min(path.len())..]));
        }
        // A folder moved with a save in progress inside: its scratch files move along.
        let mut scratch = lock(&self.scratch);
        let hits: Vec<String> = scratch.keys().filter(|k| paths::is_at_or_under(k, old)).cloned().collect();
        for key in hits {
            if let Some(mut s) = scratch.remove(&key) {
                s.path = format!("{new}{}", &s.path[old.len().min(s.path.len())..]);
                scratch.insert(paths::key(&s.path), s);
            }
        }
        drop(scratch);
        lock(&self.dirs).retain(|k, _| !paths::is_at_or_under(k, old));
    }
}
