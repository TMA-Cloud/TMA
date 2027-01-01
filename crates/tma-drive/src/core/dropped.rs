//! What becomes of the kept saves of a file that is deleted, renamed or moved here (see `unsaved.rs`).

use std::path::{Path, PathBuf};

use super::notes::{ASIDE, NOTE, Note, UNSURE, remove, rewrite, write_synced};
use super::rename::{Renamed, free_copy_name};
use super::{Core, Handle, lock};
use crate::paths;

/// Whether `path` is `root` or inside it. Names that differ only by case are different files here.
fn is_in(path: &str, root: &str) -> bool {
    path.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// What is deleted or replaced here.
pub(super) struct Going {
    path: String,
    /// The file on the server, if there is one.
    id: Option<String>,
    /// That is someone else's, and a new file that is kept here is hidden behind it.
    hides: bool,
    /// Kept saves that stay all the same.
    stay: Vec<PathBuf>,
    /// Where those belong, if not where they are: this one was the backup of a file made anew.
    anew: Option<String>,
}

impl Core {
    /// To be asked before it goes, and before its kept saves are set aside.
    pub(super) fn going(&self, path: &str, id: Option<&str>) -> Going {
        let is_other = |id: &str| {
            let kept = self.notes().into_iter().rfind(|(_, note)| note.id.is_none() && note.path == path);
            // It may have arrived, and only the answer got lost.
            kept.is_some_and(|(file, _)| self.version_if_same(id, &file.with_extension("data")).is_none())
        };
        Going {
            path: path.into(),
            id: id.map(Into::into),
            hides: id.is_some_and(is_other),
            stay: Vec::new(),
            anew: None,
        }
    }

    /// As `going`, for a file that another one takes the place of. That one does not hold a kept
    /// save if the file was read again since: programs got what the server has.
    pub(super) fn replaced(&self, path: &str, id: Option<&str>) -> Going {
        let notes = self.notes();
        let latest = lock(&self.unsaved.latest);
        // Nor one of a file that someone else has deleted.
        let is_held = |file: &PathBuf, note: &Note| {
            note.id.is_none() || note.id.as_deref() == id && latest.values().any(|last| last == file)
        };
        let stay = notes.into_iter().filter(|(file, note)| paths::same_name(&note.path, path) && !is_held(file, note));
        let stay = stay.map(|(file, _)| file.with_extension(NOTE)).collect();
        drop(latest);
        Going { stay, ..self.going(path, id) }
    }

    /// As `going`, for a file that a program deletes. If that is its backup of one it has written
    /// anew, as vim does, the new one takes its place.
    pub(super) fn deleted(&self, path: &str, id: Option<&str>) -> Going {
        let renamed = id.and_then(|id| lock(&self.renamed).get(id).cloned());
        let is_anew = |r: &Renamed| self.resolve(&r.from).ok().flatten().is_some_and(|now| now.id.as_deref() != id);
        let Some(Renamed { from, at, .. }) = renamed.filter(is_anew) else { return self.going(path, id) };
        let mut gone = self.replaced(path, id);
        // What was saved since then was saved in this one.
        gone.stay.retain(|file| file.file_name().is_some_and(|name| *name < *at));
        Going { anew: Some(from), ..gone }
    }

    /// File `id` at `path` is about to be renamed here. A new file kept at `path` is hidden behind
    /// it, which nobody is to take for a save of that: it is a conflicted copy from here on.
    pub(super) fn uncover_kept(&self, path: &str, id: &str) {
        let is_new = |note: &Note| note.id.is_none() && note.version == 0 && note.path == path;
        for (file, _) in self.notes().into_iter().filter(|(_, note)| is_new(note)) {
            // It may have arrived, and only the answer got lost.
            if self.version_if_same(id, &file.with_extension("data")).is_some() {
                continue;
            }
            let folder = paths::parent(path).unwrap_or_else(|| paths::ROOT.into());
            let name = free_copy_name(paths::leaf(path), &self.names_in(&folder));
            let _one = lock(&self.unsaved.settling);
            if let Some(mut note) = Note::read(&file).filter(is_new) {
                note.path = paths::join(&folder, &name);
                rewrite(&file, &note);
            }
            // Nor does what is written at `path` from here on hold it.
            lock(&self.unsaved.latest).retain(|_, last| *last != file);
            self.kept_changed();
        }
    }

    /// Deleted here, and not on the server: only its kept saves were left. Whether there were any.
    pub(super) fn delete_unsaved(&self, path: &str) -> bool {
        let gone = self.going(path, None);
        let kept = self.set_aside(path);
        let any = !kept.is_empty();
        self.settle(kept, true, &gone);
        any
    }

    /// Deleted here, with all it holds: its kept saves must not bring it back. Whether one of its
    /// own was dropped.
    pub(super) fn drop_unsaved(&self, gone: &Going) -> bool {
        self.settle(self.set_aside(&gone.path), true, gone)
    }

    /// A copy of the last save of file `id` that waits here to be sent.
    pub(super) fn copy_of_kept(&self, path: &str, id: &str) -> Option<PathBuf> {
        let is_it = |note: &Note| note.id.as_deref() == Some(id) && paths::same_name(&note.path, path);
        let (file, _) = self.notes().into_iter().rfind(|(_, note)| is_it(note))?;
        let (data, copy) = (file.with_extension("data"), self.new_staging_file());
        let made = std::fs::copy(&data, &copy).and_then(|_| {
            data.metadata()?
                .modified()
                .and_then(|at| std::fs::File::options().write(true).open(&copy)?.set_modified(at))
        });
        if let Err(err) = made {
            log::warn!("[drive] what waits to be sent of {path} is not in its backup: {err}");
            let _ = std::fs::remove_file(&copy);
            return None;
        }
        Some(copy)
    }

    /// Drop the kept save of the note `file`, also if it is being renamed or was set aside.
    pub(super) fn drop_kept(&self, file: &Path) {
        let _one = lock(&self.unsaved.settling);
        remove(file);
        remove(&file.with_extension(ASIDE));
        self.kept_changed();
    }

    /// Stop sending the kept saves of `root` and all it holds, until `settle` is told what came of it.
    pub(super) fn set_aside(&self, root: &str) -> Vec<PathBuf> {
        let _one = lock(&self.unsaved.settling);
        let mut kept: Vec<PathBuf> =
            self.notes().into_iter().filter(|(_, note)| is_in(&note.path, root)).map(|(file, _)| file).collect();
        for file in &mut kept {
            let aside = file.with_extension(ASIDE);
            match std::fs::rename(&*file, &aside) {
                Ok(()) => *file = aside,
                Err(err) => log::warn!("[drive] could not set a kept save aside: {err}"),
            }
        }
        self.kept_changed();
        kept
    }

    /// Drop what was set aside once its file is `deleted`; else find out later what came of that.
    /// What is kept of another file, which someone replaced by the one that is `gone`, nobody here
    /// deleted: it is sent. Whether something was dropped.
    pub(super) fn settle(&self, kept: Vec<PathBuf>, deleted: bool, gone: &Going) -> bool {
        if deleted {
            lock(&self.unsaved.latest).retain(|_, last| !kept.iter().any(|file| file.with_extension(NOTE) == *last));
        }
        let _one = lock(&self.unsaved.settling);
        let mut any = false;
        for file in kept {
            let Some(mut note) = Note::read(&file) else { continue };
            let stays = gone.stay.contains(&file.with_extension(NOTE));
            let own = !stays && if note.id.is_none() { !gone.hides } else { note.id == gone.id };
            if own && deleted {
                any = true;
                remove(&file);
                continue;
            }
            if let Some(path) = gone.anew.as_ref().filter(|_| stays && deleted) {
                note.path.clone_from(path);
                rewrite(&file, &note);
            }
            let is_other = stays || !own && gone.id.is_some() && note.path == gone.path;
            if let Err(err) = std::fs::rename(&file, file.with_extension(if is_other { NOTE } else { UNSURE })) {
                log::warn!("[drive] a kept save is sent again only after a restart: {err}");
            }
        }
        self.kept_changed();
        any
    }

    /// The server did not say whether it deleted the file of `note`: drop the save if that is
    /// gone, and send it if not.
    pub(super) fn look_again(&self, file: PathBuf, note: &Note) {
        let there = match &note.id {
            Some(id) => self.backend.current_version(id).map(|version| version.is_some()),
            // The server never had it, so it can't tell, and this may be the only copy.
            None => Ok(true),
        };
        let _one = lock(&self.unsaved.settling);
        let done = match there {
            Ok(true) if file.exists() => std::fs::rename(&file, file.with_extension(NOTE)).map_err(|e| e.to_string()),
            Ok(true) => Ok(()),
            Ok(false) => {
                log::info!("[drive] {} was deleted, and its kept save with it", note.path);
                remove(&file);
                Ok(())
            }
            Err(err) => Err(err),
        };
        self.kept_changed();
        match done {
            Ok(()) => _ = lock(&self.unsaved.refused).remove(&file),
            Err(err) => {
                log::warn!("[drive] cannot tell whether {} is deleted: {err}", note.path);
                self.wait_longer(file);
            }
        }
    }

    /// The kept save in `file` has arrived as `note` said, in a new file if it `made` one. Whether
    /// it is still wanted; `None` if it was renamed here and the server did not see that, so that
    /// it has to be sent again.
    pub(super) fn end_sent(&self, file: &Path, note: &Note, made: Option<&(String, i64)>) -> Option<bool> {
        let mut at = note.path.clone();
        loop {
            {
                let _one = lock(&self.unsaved.settling);
                let now = made.and_then(|_| Note::read(file)).filter(|now| now.path != at);
                let Some(now) = now else {
                    let wanted = file.exists();
                    // Also when its file is being deleted: that has the contents now.
                    if wanted || made.is_none() {
                        remove(file);
                    }
                    self.kept_changed();
                    return Some(wanted);
                };
                at = now.path;
            }
            let (id, version) = made.filter(|(id, _)| self.is_at(id, &at))?;
            // Its folder was renamed: under that name too it is no one else's file.
            let from = (note.id.as_deref().unwrap_or_default(), note.version);
            self.note_saved(&at, 0, from, (id, *version), true);
        }
    }

    /// The new file kept in `file` is a save of file `id`, from this version on. Noted before it
    /// is sent, as that may fail.
    pub(super) fn note_kept_of(&self, file: &Path, id: &str, version: i64) -> Result<(), String> {
        let _one = lock(&self.unsaved.settling);
        let note = Note::read(file).ok_or("it is being deleted")?;
        self.note_save_of(&note.path, id, version);
        {
            let mut latest = lock(&self.unsaved.latest);
            if let Some(last) = latest.remove(&(note.path.clone(), None)) {
                latest.insert((note.path.clone(), Some(id.to_string())), last);
            }
        }
        let draft = file.with_extension("new");
        let text = Note { id: Some(id.to_string()), version, ..note }.text();
        write_synced(&draft, &text).and_then(|()| std::fs::rename(&draft, file)).map_err(|e| e.to_string())?;
        self.kept_changed();
        Ok(())
    }

    /// All that waits here under `from` goes to `to`, the open files too, which `renamed` sees to:
    /// one that is closed meanwhile is noted by the old path before this or by the new one after.
    pub(super) fn move_waiting(&self, from: &str, to: &str, renamed: impl FnOnce()) {
        let _one = lock(&self.unsaved.noting);
        renamed();
        self.move_empties(from, to);
        self.move_kept_turn(from, to);
        self.move_unsaved(from, to, None);
        self.move_arrived(from, to, None);
        // One that is on its way gets there with its folder.
        if let Some(path) = lock(&self.unsaved.arriving).as_mut().filter(|path| is_in(path, from)) {
            path.replace_range(..from.len(), to);
        }
    }

    /// As `move_waiting`, for the file `id` that a backup hides: what is at its old name `from`
    /// is a new file, and stays.
    pub(super) fn move_waiting_of(&self, id: &str, from: &str, to: &str) {
        let _one = lock(&self.unsaved.noting);
        self.move_unsaved(from, to, Some(id));
        self.move_arrived(from, to, Some(id));
    }

    /// As `move_waiting`, for a file that is only here, empty or kept. False if it is not: the
    /// server has got it. One that a program has just `made` may have nothing here yet.
    pub(super) fn move_new_file(&self, from: &str, to: &str, made: Option<&Handle>, renamed: impl FnOnce()) -> bool {
        let _one = lock(&self.unsaved.noting);
        let writing = made.is_some_and(Handle::is_unsaved);
        // Empties first: `keep_empty` takes a file from there to the kept saves.
        let empty = self.move_empty(from, to);
        if !(empty || writing || self.notes().iter().any(|(_, note)| is_in(&note.path, from))) {
            return false;
        }
        if !empty {
            self.untrack_empty(to);
        }
        self.is_only_here(to);
        self.drop_unsaved(&self.replaced(to, None));
        self.move_kept_turn(from, to);
        let found = self.move_unsaved(from, to, None) || empty || writing;
        if found {
            renamed();
        }
        found
    }

    /// Renamed or moved here: its kept saves go along, or only those `of` one file. Whether there
    /// were any.
    fn move_unsaved(&self, from: &str, to: &str, of: Option<&str>) -> bool {
        let goes = |path: &str, id: &Option<String>| is_in(path, from) && (of.is_none() || id.as_deref() == of);
        {
            // An open file goes on being a later save of the same one.
            let mut latest = lock(&self.unsaved.latest);
            let moved: Vec<_> = latest.extract_if(|(path, id), _| goes(path, id)).collect();
            let there = |path: String| format!("{to}{}", &path[from.len()..]);
            latest.extend(moved.into_iter().map(|((path, id), file)| ((there(path), id), file)));
        }
        let _one = lock(&self.unsaved.settling);
        let mut any = false;
        for (file, mut note) in self.notes().into_iter().filter(|(_, note)| goes(&note.path, &note.id)) {
            any = true;
            note.path.replace_range(..from.len(), to);
            rewrite(&file, &note);
        }
        self.kept_changed();
        any
    }
}
