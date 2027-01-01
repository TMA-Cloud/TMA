//! Renaming and moving items, with all this drive keeps by path.

use super::handle::LOOKS;
use super::save::{conflict_name, is_copy};
use super::scratch::Hidden;
use super::seen::{Opened, Unseen};
use super::{Core, FsError, FsResult, Handle, Node, lock, notes, scratch};
use crate::backend::Entry;
use crate::paths;

fn parent_of(path: &str) -> String {
    paths::parent(path).unwrap_or_else(|| paths::ROOT.into())
}

/// Where a file was before a program renamed it here.
#[derive(Debug, Clone)]
pub(super) struct Renamed {
    pub from: String,
    pub by: u32,
    /// Kept saves with a name before this one are older than the rename.
    pub at: String,
}

/// What a file that cannot have this `name` is called instead, beside what is `there`.
pub(super) fn free_copy_name(name: &str, there: &[String]) -> String {
    // A conflicted copy is not made one twice.
    let copy = if is_copy(name) { name.to_string() } else { conflict_name(name) };
    tma_core::names::first_free(&copy, there.iter().map(String::as_str), true)
}

pub(super) fn names(there: &[Entry]) -> Vec<String> {
    there.iter().map(|e| e.name.clone()).collect()
}

impl Core {
    /// Rename or move; an item already at the destination is replaced (moved to the trash).
    pub fn rename(&self, from: &str, to: &str) -> FsResult<()> {
        self.rename_by(from, to, 0, true)
    }

    /// Rename for program `by`; without `replace`, only if nothing is at the destination.
    pub fn rename_by(&self, from: &str, to: &str, by: u32, replace: bool) -> FsResult<()> {
        self.rename_open(from, to, by, replace, None, &|_| ()).map(drop)
    }

    /// As `rename_by`, for a file that a program has `open`. Returns where it is now: `to`, or
    /// beside that as a conflicted copy, when someone else saved what it was to replace. `renamed`
    /// is told that, to pass it on to every open file concerned; it must not wait for one.
    pub fn rename_open(
        &self,
        from: &str,
        to: &str,
        by: u32,
        replace: bool,
        open: Option<&Handle>,
        renamed: &dyn Fn(&str),
    ) -> FsResult<String> {
        for _ in 0..LOOKS {
            if let Some(at) = self.try_rename(from, to, by, replace, open, renamed)? {
                return Ok(at);
            }
            self.invalidate(&parent_of(&paths::normalize(from)));
        }
        Err(FsError::Io(format!("{from} could not be found where it was listed")))
    }

    /// `None` if it was listed as a file that is only here and has got to the server since.
    fn try_rename(
        &self,
        from: &str,
        to: &str,
        by: u32,
        replace: bool,
        open: Option<&Handle>,
        renamed: &dyn Fn(&str),
    ) -> FsResult<Option<String>> {
        let (mut from, to) = (paths::normalize(from), paths::normalize(to));
        if !replace && !paths::same_name(&from, &to) {
            self.invalidate(&parent_of(&to));
            if self.resolve(&to)?.is_some() {
                return Err(FsError::Exists);
            }
        }
        if self.scratch(&from).is_some() {
            return self.rename_scratch(&from, &to, by, open).inspect(|at| renamed(at)).map(Some);
        }
        if from == to {
            return Ok(Some(to));
        }
        let was_new = open.is_some_and(|open| open.node().id.is_none());
        let sent = match open {
            // The server gets what was written so far, to rename that.
            Some(open) if open.node().id.is_none() || scratch::is_scratch_name(&to) => {
                self.save(open)?;
                Some(open)
            }
            _ => None,
        };
        // One that got to the server before may have been saved there by someone else since.
        let made = sent.filter(|open| was_new && open.hold().made);
        let is_copy = |node: &Node| node.id.is_some() && !paths::same_name(&node.path, &from);
        let mut node = match sent.map(Handle::node).filter(|node| made.is_some() || is_copy(node)) {
            Some(node) => node,
            // It may have got to the server since it was opened, or be another one by now.
            None => self.resolve(&from)?.ok_or(FsError::NotFound)?,
        };
        if node.id.is_none() && !paths::same_name(&from, &to) && self.resolve(&to)?.is_some_and(|n| n.id.is_some()) {
            // It takes the place of a file on the server, so it has to be there as well.
            node = self.send_to_rename(&from, by, open)?;
        }
        if !paths::same_name(&node.path, &from) {
            // It has just become a conflicted copy.
            from.clone_from(&node.path);
        }
        if !node.is_folder
            && let Some(id) = node.id.as_deref()
            && scratch::is_scratch_name(&to)
            && !scratch::is_scratch_name(&from)
        {
            // An editor's save backup: see `scratch.rs`.
            self.clear_for_scratch(&to)?;
            self.uncover_kept(&from, id);
            self.stash_backup(&node, id, &to, by, open);
            renamed(&to);
            return Ok(Some(to));
        }
        let pass_on = |from: &str, at: &str| {
            if let Some(open) = open {
                open.renamed(from, at);
            }
            renamed(at);
        };
        let mut at = to;
        if let Some(id) = &node.id {
            if !paths::same_name(&from, &at) {
                self.uncover_kept(&from, id);
            }
            let _until_moved = self.unsaved.renames.read();
            at = self.rename_on_server(&node, id, &from, &at, by)?;
            let cleared = self.delete_scratch(&at);
            self.move_waiting(&from, &at, || pass_on(&from, &at));
            cleared?;
        } else {
            // As it was kept: names that differ only by case are different files there.
            from.clone_from(&node.path);
            if scratch::is_scratch_name(&at) && self.new_file_at(&from).is_none() {
                self.clear_for_scratch(&at)?;
                let found = self.empty_to_scratch(&from, &at, open, made.is_some())?;
                if found {
                    renamed(&at);
                }
                return Ok(found.then_some(at));
            }
            // Empty or kept until the server takes it, it only moves here.
            self.delete_scratch(&at)?;
            if !self.move_new_file(&from, &at, made, || pass_on(&from, &at)) {
                return Ok(None);
            }
            self.move_made(&from, &at);
        }
        self.invalidate(&parent_of(&from));
        self.invalidate(&parent_of(&at));
        Ok(Some(at))
    }

    /// Send a file that is only here, whatever it holds.
    pub(super) fn send_to_rename(&self, from: &str, by: u32, open: Option<&Handle>) -> FsResult<Node> {
        if let Some(open) = open {
            self.send_as_it_is(open)?;
            return Ok(open.node());
        }
        let handle = self.open_by(from, by)?;
        let sent = self.send_as_it_is(&handle);
        self.close(&handle);
        sent.map(|()| handle.node())
    }

    /// Returns where it is now, with all this drive keeps by its path.
    pub(super) fn rename_on_server(&self, node: &Node, id: &str, from: &str, to: &str, by: u32) -> FsResult<String> {
        let (old_parent, new_parent) = (parent_of(from), paths::parent(to).ok_or(FsError::AccessDenied)?);
        self.check_name(paths::leaf(to))?;
        let mut new_name = self.to_server_name(paths::leaf(to));
        let dest = self.resolve(&new_parent)?.filter(|p| p.is_folder).ok_or(FsError::PathNotFound)?;
        let mut replaced = self.find_child(dest.id.as_deref(), paths::leaf(to), node.is_folder)?.filter(|e| e.id != id);
        let there = replaced.as_ref().filter(|e| !e.is_folder);
        let unseen = there.and_then(|there| self.unseen(to, by, &there.id, there.version));
        if let Some(unseen) = &unseen {
            (replaced, new_name) = self.beside(&dest, &new_name, unseen)?;
        }
        if let Some(folder) = replaced.as_ref().filter(|e| e.is_folder) {
            self.ensure_empty(&folder.id, to)?;
        }
        let moves = !paths::same_name(&old_parent, &new_parent);
        // Renamed away here, it is no longer what is replaced: its backup is that file.
        self.unhide(to);
        let old_name = self.to_server_name(paths::leaf(from));
        let at = paths::join(&new_parent, &self.to_local_name(&new_name));
        let gone = self.replaced(&at, replaced.as_ref().map(|e| e.id.as_str()));
        let renamed = || {
            if let Some(replaced) = &replaced {
                self.keep_backup(&replaced.id)?;
                self.backend.delete(&replaced.id)?;
            }
            if moves {
                self.backend.move_to(id, dest.id.as_deref())?;
            }
            if old_name != new_name { self.backend.rename(id, &new_name) } else { Ok(()) }
        };
        renamed().map_err(|err| {
            log::warn!("rename failed: {err}");
            // Nothing took its place, so it comes back.
            if let Some(replaced) = &replaced {
                self.put_back(&replaced.id, &at);
            }
            self.invalidate(&old_parent);
            self.invalidate(&new_parent);
            FsError::AccessDenied
        })?;
        self.untrack_empty(to);
        if from != at {
            self.drop_unsaved(&gone);
        }
        if !node.is_folder {
            // A rename changes the time on the server.
            self.keep_time(id, node.version, node.modified);
        }
        // Another file may be made there anew, as editors do that keep a backup: a save of this one.
        let others = if node.is_folder || paths::same_name(from, &at) { Vec::new() } else { self.others(from, by) };
        let seen_by = self.rekey_subtree(from, &at);
        if !others.is_empty() {
            lock(&self.opened).entry(paths::key(from)).or_default().extend(others);
        }
        if !node.is_folder {
            self.note_opened(&at, by, id, node.version);
            lock(&self.renamed).insert(id.to_string(), Renamed { from: from.to_string(), by, at: notes::new_name() });
            lock(&self.away).insert(paths::key(from), (id.to_string(), node.version));
        }
        if unseen.is_some() {
            self.note_copy(to, by, (id.to_string(), node.version));
        } else if let Some(replaced) = &replaced {
            let is_it = |o: &Opened| (o.id.as_str(), o.version) == (replaced.id.as_str(), replaced.version);
            self.note_replaced(&at, seen_by, is_it, (id, node.version));
        } else if !node.is_folder {
            // What was there was deleted, or renamed to a backup, by whoever makes it anew now.
            self.note_replaced(&at, seen_by, self.knew_last(&at), (id, node.version));
        }
        Ok(at)
    }

    /// Where the file at `path` was before it was renamed here. What is written there anew has
    /// to be saved before that goes.
    pub fn renamed_from(&self, path: &str) -> Option<String> {
        if let Some(backup) = self.scratch(path) {
            return self.hidden_original(&backup.backup_of?);
        }
        let id = self.resolve(path).ok()??.id?;
        lock(&self.renamed).get(&id).map(|renamed| renamed.from.clone())
    }

    /// A program deletes file `id`. If that was its backup of a file it has written anew since,
    /// and someone else had saved it before the program looked, it stays as a conflicted copy.
    pub(super) fn delete_or_keep(&self, id: &str, path: &str) -> FsResult<()> {
        let Some(Renamed { from, by, .. }) = lock(&self.renamed).get(id).cloned() else {
            return self.delete_on_server(id);
        };
        // Forgotten only then: if this is refused, a second try still has to know.
        let forget = |()| _ = lock(&self.renamed).remove(id);
        let folder = self.resolve(&parent_of(&from))?.and_then(|folder| folder.id);
        let there = self.backend.list(folder.as_deref()).map_err(FsError::Io)?;
        let theirs = there.iter().any(|e| e.id == id && self.unseen(path, by, id, e.version).is_some());
        if !theirs || self.resolve(&from)?.is_none_or(|now| now.id.as_deref() == Some(id)) {
            return self.delete_on_server(id).map(forget);
        }
        let name = self.to_server_name(paths::leaf(&from));
        let free = free_copy_name(&name, &names(&there));
        log::warn!("[drive] {name} had changed on the server before it was saved anew; that version is {free}");
        self.backend.rename(id, &free).map_err(FsError::Io).map(forget)
    }

    /// What a file replaces, and its name, when it goes beside `name` as a conflicted copy: the
    /// one its program made before, if nobody changed that since.
    fn beside(&self, folder: &Node, name: &str, unseen: &Unseen) -> FsResult<(Option<Entry>, String)> {
        let there = self.backend.list(folder.id.as_deref()).map_err(FsError::Io)?;
        let is_copy =
            |e: &&Entry| unseen.copy.as_ref().is_some_and(|(id, version)| *id == e.id && *version == e.version);
        if let Some(copy) = there.iter().find(is_copy) {
            return Ok((Some(copy.clone()), copy.name.clone()));
        }
        // One that waits here may have such a name already.
        let taken = [names(&there), self.names_in(&folder.path)].concat();
        let free = free_copy_name(name, &taken);
        log::warn!("[drive] {name} changed on the server since it was opened; what was to replace it is {free}");
        Ok((None, free))
    }

    /// What is known by path under `old` goes to `new`; what waits follows (see `move_waiting`). Returns who had seen what was there.
    fn rekey_subtree(&self, old: &str, new: &str) -> Vec<Opened> {
        // An app with a file open saves it at the new place from the version it opened.
        let mut opened = lock(&self.opened);
        let hits: Vec<String> = opened.keys().filter(|k| paths::is_at_or_under(k, old)).cloned().collect();
        let hits: Vec<_> = hits.into_iter().filter_map(|key| opened.remove(&key).map(|o| (key, o))).collect();
        let gone = opened.remove(&paths::key(new)).unwrap_or_default();
        opened.extend(hits.into_iter().map(|(key, o)| (paths::key(&paths::moved(&key, old, new)), o)));
        drop(opened);
        // A folder moved with a save in progress inside: its scratch files move along.
        let mut scratch = lock(&self.scratch);
        let hits: Vec<String> = scratch.keys().filter(|k| paths::is_at_or_under(k, old)).cloned().collect();
        for key in hits {
            if let Some(mut s) = scratch.remove(&key) {
                s.path = paths::moved(&s.path, old, new);
                scratch.insert(paths::key(&s.path), s);
            }
        }
        // So does what is hidden in it behind a backup, wherever that is.
        let is_inside = |path: &str| paths::is_at_or_under(path, old) && !paths::same_name(path, old);
        for s in scratch.values_mut().filter(|s| is_inside(&s.original)) {
            s.original = paths::moved(&s.original, old, new);
        }
        drop(scratch);
        let mut hidden = lock(&self.hidden);
        let hits: Vec<_> = hidden.extract_if(|key, _| is_inside(key)).collect();
        for (_, away) in hits {
            let path = paths::moved(&away.path, old, new);
            hidden.insert(paths::key(&path), Hidden { path, ..away });
        }
        drop(hidden);
        let mut away = lock(&self.away);
        let hits: Vec<_> = away.extract_if(|key, _| is_inside(key)).collect();
        away.extend(hits.into_iter().map(|(key, file)| (paths::key(&paths::moved(&key, old, new)), file)));
        drop(away);
        let mut dirs = lock(&self.dirs);
        dirs.forget(old);
        // An empty folder may have been there.
        dirs.forget(new);
        drop(dirs);
        gone
    }
}
