//! What becomes of an open file: saved, kept here while the server does not take it,
//! or deleted.

use std::sync::Arc;

use super::handle::{Handle, Held, LOOKS, State, io};
use super::save::conflict_name;
use super::{Core, FsError, FsResult, lock};
use crate::paths;

impl Core {
    /// Refuse to delete a folder that is not empty.
    pub fn can_delete(&self, handle: &Handle) -> FsResult<()> {
        let node = handle.node();
        match &node.id {
            _ if !handle.is_dir => Ok(()),
            Some(id) => self.ensure_empty(id, &node.path),
            None => Err(FsError::AccessDenied),
        }
    }

    /// Delete what is at `path`, which programs may have `open`.
    pub fn remove(&self, path: &str, open: &[Arc<Handle>]) -> FsResult<()> {
        self.orphan(open, || {
            for _ in 0..LOOKS {
                // Whoever deletes it has not read it: if that fails, a save still must not replace it.
                let handle = match self.open_for(path, None) {
                    // Never saved: still being written, or only kept to be sent again.
                    Err(FsError::NotFound) if self.delete_unsaved(&paths::normalize(path)) || !open.is_empty() => {
                        return Ok(true);
                    }
                    handle => handle?,
                };
                self.can_delete(&handle)?;
                let found = self.delete_found(&handle);
                self.close(&handle);
                if found? {
                    return Ok(true);
                }
            }
            Err(FsError::Io(format!("{path} could not be found where it was listed")))
        })
    }

    /// Delete the file or folder, to the trash.
    pub fn delete(&self, handle: &Handle) -> FsResult<()> {
        self.delete_found(handle).map(drop)
    }

    /// False if there was nothing to delete. One that was only here when it was opened has got
    /// to the server since then.
    pub(super) fn delete_found(&self, handle: &Handle) -> FsResult<bool> {
        let mut state = handle.hold();
        let path = state.node.path.clone();
        if state.scratch {
            self.delete_scratch(&path)?;
            (state.deleted, state.dirty) = (true, false);
            return Ok(true);
        }
        // First, or one sent just after the file is gone would make it again.
        let empties = self.take_empties(&path);
        let gone = self.deleted(&path, state.node.id.as_deref());
        let kept = self.set_aside(&path);
        let found = state.node.id.is_some() || !empties.is_empty() || !kept.is_empty();
        let deleted = state.node.id.as_ref().map_or(Ok(()), |id| self.delete_or_keep(id, &path));
        self.settle(kept, deleted.is_ok(), &gone);
        self.invalidate(&paths::parent(&path).unwrap_or_else(|| paths::ROOT.into()));
        if deleted.is_err() {
            self.give_back_empties(empties);
        }
        deleted?;
        state.deleted = true;
        self.forget_subtree(&path);
        Ok(found)
    }

    /// Move an item to the trash. One that is gone already needs no deleting.
    pub(super) fn delete_on_server(&self, id: &str) -> FsResult<()> {
        match self.backend.delete(id) {
            Err(err) if self.backend.current_version(id) != Ok(None) => {
                Err(FsError::Io(format!("delete failed: {err}")))
            }
            _ => Ok(()),
        }
    }

    /// Delete or replace the file that `open` stands for, which programs still have open. If
    /// `act` says that it is gone they keep what it was, as on any disk, and nothing of it is
    /// saved any more. An open file that someone has moved elsewhere on the server is not the
    /// one that goes, though it is known here by the same path: it goes on under a path of its own.
    pub fn orphan(&self, open: &[Arc<Handle>], act: impl FnOnce() -> FsResult<bool>) -> FsResult<()> {
        let mut held: Vec<_> = open.iter().map(|h| h.hold()).collect();
        for state in &mut held {
            // Afterwards the server has it no more.
            if let Err(err) = self.ensure_file(state) {
                log::warn!("[drive] {} goes while a program still has it open: {err}", state.node.path);
            }
        }
        let stay = held.iter_mut().map(|state| self.is_elsewhere(state)).collect::<FsResult<Vec<bool>>>()?;
        if !act()? {
            return Ok(());
        }
        for (state, stays) in held.iter_mut().zip(stay) {
            if stays {
                self.step_aside(state);
            } else {
                (state.deleted, state.dirty, state.noted) = (true, false, None);
            }
        }
        Ok(())
    }

    /// Whether the server has another file, or none, where this open one was. Without an answer
    /// nothing is to be deleted either.
    fn is_elsewhere(&self, state: &mut State) -> FsResult<bool> {
        self.notice_arrival(state);
        let path = &state.node.path;
        // Also one written without what the server has having been seen: see `State::unseen`.
        if state.node.id.is_none() || state.is_new || state.scratch || state.deleted {
            return Ok(false);
        }
        self.invalidate(&paths::parent(path).unwrap_or_else(|| paths::ROOT.into()));
        Ok(self.resolve(path)?.is_none_or(|there| there.id != state.node.id))
    }

    /// Go by the name of a conflicted copy, which it becomes if its file is gone altogether.
    fn step_aside(&self, state: &mut State) {
        let folder = paths::parent(&state.node.path).unwrap_or_else(|| paths::ROOT.into());
        let mut name = state.node.name.clone();
        for _ in 0..LOOKS {
            name = conflict_name(&name);
            state.node.path = paths::join(&folder, &name);
            if self.resolve(&state.node.path).is_ok_and(|there| there.is_none()) {
                break;
            }
        }
        if state.unseen.is_none() {
            // Else it is saved as a conflicted copy of its old name anyway.
            state.node.name = name;
        }
        state.aside = true;
    }

    /// Whether another program that opens the file at `path` can use this open file of it: it
    /// holds what the server does not have, or what that has still. The two then see what
    /// each other writes, and neither saves over the other.
    pub fn is_current(&self, handle: &Handle, path: &str, by: u32) -> FsResult<bool> {
        if handle.node().id.is_none() && !handle.is_busy() {
            self.notice_arrival(&mut handle.hold());
        }
        let node = handle.node();
        if node.id.is_none() && !handle.is_scratch() {
            self.note_made(path, by);
        }
        if node.id.is_none() || handle.is_scratch() {
            return Ok(true);
        }
        // What it holds may not be for others to read.
        if !self.may_read(path) {
            return Ok(false);
        }
        let there = self.resolve(path)?.filter(|there| there.id == node.id);
        let current = there.is_some_and(|there| there.version == node.version || handle.is_unsaved());
        if current && let Some(id) = &node.id {
            self.note_opened(path, by, id, node.version);
        }
        Ok(current)
    }

    /// An app closed the file: upload what it wrote, so it hears if that fails. Other
    /// descriptors may still have it open; a file not written yet waits for `cleanup`.
    pub fn flush(&self, handle: &Handle) -> FsResult<()> {
        self.send(handle, |state| state.written)
    }

    /// As `flush`, where nobody says that a file is closed: one only truncated is saved too.
    pub fn save(&self, handle: &Handle) -> FsResult<()> {
        self.send(handle, |state| !state.is_placeholder())
    }

    /// Upload an open file's changes, if it `counts` as changed. It stays open, and what
    /// is written to it from then on is for the next time.
    fn send(&self, handle: &Handle, counts: impl Fn(&State) -> bool) -> FsResult<()> {
        let mut state = handle.hold();
        self.notice_arrival(&mut state);
        if handle.is_dir || state.scratch || state.deleted || !state.dirty || !counts(&state) {
            return Ok(());
        }
        if let Some(file) = &state.file {
            file.sync_all().map_err(io)?;
        }
        self.note_save(&mut state);
        let was = state.node.id.clone();
        self.upload_back(&mut state, handle.by).map_err(FsError::Io)?;
        (state.dirty, state.noted) = (false, None);
        self.saved(&mut state, was);
        self.saved_in_renamed(&mut state, handle.by);
        Ok(())
    }

    /// Where a folder was renamed while the file was sent, its program has seen what is there too.
    fn saved_in_renamed(&self, state: &mut Held<'_>, by: u32) {
        let before = state.node.path.clone();
        if state.aside {
            return;
        }
        state.follow_rename();
        if state.node.path != before
            && let Some(id) = &state.node.id
        {
            self.note_seen(&state.node.path, by, id, state.node.version);
        }
    }

    /// Upload a file whatever it holds, also nothing at all: another one's place is to be taken.
    pub(super) fn send_as_it_is(&self, handle: &Handle) -> FsResult<()> {
        {
            let mut state = handle.hold();
            self.ensure_file(&mut state)?;
            state.dirty = true;
        }
        self.send(handle, |_| true)?;
        if handle.node().id.is_some() { Ok(()) } else { Err(FsError::AccessDenied) }
    }

    /// The last handle closed: upload changes.
    pub fn cleanup(&self, handle: &Handle) {
        self.finish(&mut handle.hold(), handle.by, |state| {
            self.note_save(state);
            self.upload_back(state, handle.by)
        });
    }

    /// The drive closes while the file may still be open. What was not saved yet is kept on
    /// this computer, to be sent by `retry_unsaved`; the program gets errors from now on.
    pub fn keep(&self, handle: &Handle) {
        {
            let mut state = handle.hold();
            self.finish(&mut state, handle.by, |_| Err("Cloud Drive is closing".into()));
            state.shut = true;
        }
        self.close(handle);
    }

    /// Close the drive: `keep` all that is open, then send what the server takes. Once all is
    /// kept nothing can be lost, however long the sending takes or if it is cut off.
    pub fn keep_all(&self, mut open: Vec<Arc<Handle>>) {
        // Those in the middle of a transfer have to wait for it.
        open.sort_by_cached_key(|handle| handle.is_busy());
        for handle in open {
            self.keep(&handle);
        }
        self.keep_empties(true);
        self.retry_unsaved();
    }

    fn finish(&self, state: &mut Held<'_>, by: u32, upload: impl FnOnce(&mut State) -> Result<(), String>) {
        if state.deleted {
            return;
        }
        if state.scratch {
            if let (Some(file), Some(local)) = (&state.file, &state.local) {
                let _ = file.sync_all();
                self.keep_scratch(&state.node.path, local.clone());
            }
            state.dirty = false;
            return;
        }
        if !state.dirty {
            return;
        }
        self.notice_arrival(state);
        if !state.dirty {
            return;
        }
        let synced = state.let_go().is_none_or(|file| file.sync_all().is_ok());
        let was = state.node.id.clone();
        let sent = if state.is_placeholder() { None } else { Some(upload(state)) };
        if let Some(Ok(())) = sent {
            self.saved(state, was);
            self.saved_in_renamed(state, by);
        } else {
            self.stays_here(state, by, was, sent.and_then(Result::err), synced);
        }
        (state.dirty, state.noted) = (false, None);
    }

    /// A closed file that is empty, or that the server did not take (`refused`), waits here.
    /// Renamed while it was closed, it does so under its new path.
    fn stays_here(&self, state: &mut Held<'_>, by: u32, was: Option<String>, refused: Option<String>, synced: bool) {
        let _one = lock(&self.unsaved.noting);
        state.follow_rename();
        let path = state.node.path.clone();
        if refused.is_none() || state.node.id.is_none() {
            self.note_made(&path, by);
        }
        if let Some(err) = refused {
            log::warn!("upload failed for {path}: {err}");
            self.keep_unsaved(state, by, was, synced);
            // Else that would be sent as well, or be shown in its place.
            self.untrack_empty(&path);
        } else {
            self.track_empty(&path, state.node.modified);
            self.end_kept(state, was);
        }
    }

    pub fn close(&self, handle: &Handle) {
        let mut state = handle.hold();
        drop(state.let_go());
        (state.kept, state.noted) = (None, None);
        if state.scratch {
            return;
        }
        if let Some(local) = state.local.take() {
            let _ = std::fs::remove_file(local);
        }
    }
}
