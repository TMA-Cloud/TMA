//! Saving a changed file back to the server. The content version a file had
//! when an app opened it goes with the save; if someone else saved in between,
//! the server refuses, and the save is kept beside the file as a conflicted copy
//! instead of silently overwriting the newer one.

use std::io::{BufRead, Read};
use std::path::Path;

use super::Core;
use super::handle::State;
use super::rename::{free_copy_name, names};
use crate::backend::{CONFLICT, GONE};
use crate::paths;
use crate::sync_plan;

/// Where a save's contents went, as id and content version.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Saved {
    /// Into the file itself.
    There(String, i64),
    /// Beside it as a conflicted copy: someone else saved first.
    Copy(String, i64),
}

/// A server file of the name a new file is to be saved under.
pub(super) struct Target {
    id: String,
    size: u64,
    /// What a save over it is checked against, or why there is no saving over it.
    base: Result<Option<i64>, String>,
    /// The conflicted copy its program has already, by id and version.
    copy: Option<(String, i64)>,
}

/// What a conflicted copy of `name` made now is called.
pub(super) fn conflict_name(name: &str) -> String {
    let when = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H%M").to_string();
    tma_core::names::conflict_name(name, &when)
}

/// Whether `name` is that of a conflicted copy.
pub(super) fn is_copy(name: &str) -> bool {
    name.contains(" (conflicted copy ")
}

/// Whether `name` is that of a conflicted copy of file `of`.
fn is_copy_of(name: &str, of: &str) -> bool {
    if is_copy(of) {
        return (2..100).any(|n| paths::same_name(name, &tma_core::names::numbered_name(of, n, true)));
    }
    let when = name.rsplit_once(" (conflicted copy ").and_then(|(_, rest)| rest.split_once(')'));
    when.is_some_and(|(when, _)| paths::same_name(name, &tma_core::names::conflict_name(of, when)))
}

impl Target {
    /// The id and version of what a save goes over: this, or the conflicted copy instead.
    pub fn known(&self) -> Option<(String, i64)> {
        let over = || self.base.as_ref().ok().map(|base| (self.id.clone(), base.unwrap_or(0)));
        self.copy.clone().or_else(over)
    }
}

impl Core {
    /// Save `src` over file `id` at `path`, checked against `base`. A refused save is
    /// uploaded into `parent` as a conflicted copy.
    pub(super) fn save_over(
        &self,
        id: &str,
        parent: Option<&str>,
        server_name: &str,
        src: &Path,
        base: Option<i64>,
    ) -> Result<Saved, String> {
        let replaced = {
            let _one = self.id_lock(id);
            self.keep_backup(id)?;
            self.send_over(id, server_name, src, base)
        };
        match replaced {
            Ok(version) => Ok(Saved::There(id.to_string(), version)),
            Err(err) if err == CONFLICT => self.save_apart(id, None, parent, server_name, src),
            Err(err) => Err(err),
        }
    }

    /// Save `src` beside file `id`, which is newer: into the conflicted `copy` that is there,
    /// unless someone changed that as well. Or `id` is this very save: it had arrived the last
    /// time, and only the answer got lost.
    pub(super) fn save_apart(
        &self,
        id: &str,
        copy: Option<&(String, i64)>,
        parent: Option<&str>,
        server_name: &str,
        src: &Path,
    ) -> Result<Saved, String> {
        if let Some(version) = self.version_if_same(id, src) {
            self.keep_time_of(id, version, src);
            return Ok(Saved::There(id.to_string(), version));
        }
        if let Some((copy, version)) = copy {
            match self.send_over(copy, server_name, src, sync_plan::base(*version)) {
                Err(err) if err == CONFLICT || err == GONE => {}
                saved => return Ok(Saved::Copy(copy.clone(), saved?)),
            }
        }
        self.save_beside(parent, server_name, src).map(|(id, version)| Saved::Copy(id, version))
    }

    /// The version of file `id` if that holds what `src` does. The first difference ends the
    /// download, and without an answer they count as different.
    pub(crate) fn version_if_same(&self, id: &str, src: &Path) -> Option<i64> {
        let version = self.backend.current_version(id).ok()??;
        let mut ours = std::io::BufReader::new(std::fs::File::open(src).ok()?);
        let mut compare = |theirs: &[u8]| {
            let mut part = vec![0; theirs.len()];
            let read = ours.read_exact(&mut part);
            if read.is_ok() && part == theirs { Ok(()) } else { Err("another file".to_string()) }
        };
        self.backend.download_with(id, &mut compare).ok()?;
        ours.fill_buf().is_ok_and(<[u8]>::is_empty).then_some(version)
    }

    /// Upload `src` as a conflicted copy of `server_name`, or find the one that an earlier try
    /// made; returns the copy's id and version.
    pub(crate) fn save_beside(
        &self,
        parent: Option<&str>,
        server_name: &str,
        src: &Path,
    ) -> Result<(String, i64), String> {
        let size = src.metadata().map_err(|e| e.to_string())?.len();
        let there = self.backend.list(parent)?;
        let copy = free_copy_name(server_name, &names(&there));
        let mut copies =
            there.into_iter().filter(|e| !e.is_folder && e.size == size && is_copy_of(&e.name, server_name));
        if let Some(made) = copies.find_map(|e| self.version_if_same(&e.id, src).map(|version| (e.id, version))) {
            return Ok(made);
        }
        let made = self.send_new(parent, &copy, src)?;
        log::warn!("{server_name} changed on the server since it was opened; kept this save as {copy}");
        Ok(made)
    }

    /// Where the conflicted copy `id` of `name` is. The server may have numbered its name.
    pub(super) fn copy_path(&self, folder: &str, parent: Option<&str>, id: &str, name: &str) -> String {
        self.invalidate(folder);
        let there = self.backend.list(parent).ok().and_then(|all| all.into_iter().find(|e| e.id == id));
        paths::join(folder, &self.to_local_name(&there.map_or_else(|| conflict_name(name), |e| e.name)))
    }

    /// The server file a new file at `path` is a save of, if there is one. A fresh listing
    /// decides: what had the name before may have been renamed or deleted elsewhere. A file that
    /// nobody here has opened is replaced as the folder `shown` it, by id and version.
    pub(super) fn target(
        &self,
        path: &str,
        parent: Option<&str>,
        by: u32,
        shown: Option<(String, i64)>,
    ) -> Result<Option<Target>, String> {
        let there = self.look_for(path, || self.find_child(parent, paths::leaf(path), false));
        let there = there.map_err(|e| e.to_string())?;
        // Saved anew after it was renamed to a backup name: deleting the backup no longer deletes it.
        // Without an answer it stays hidden, which says that what is kept is a save of that file.
        let hidden = self.unhide(path);
        let seen = |id: &str| match hidden.as_ref().filter(|hidden| hidden.id == id) {
            Some(hidden) => self.rewritten_version(path, by, hidden),
            None if self.is_known(path) => self.opened_version(path, by, id),
            None => shown.as_ref().filter(|(shown, _)| shown == id).map(|(_, version)| *version),
        };
        Ok(there.map(|there| Target {
            copy: self.unseen(path, by, &there.id, there.version).and_then(|unseen| unseen.copy),
            base: sync_plan::rewrite_base(&there, seen(&there.id)).or_else(|unknown| {
                // Our own earlier save, of which the version is not known here yet.
                if self.is_arriving(path) { Ok(sync_plan::base(there.version)) } else { Err(unknown) }
            }),
            size: there.size,
            id: there.id,
        }))
    }

    /// Save a file that program `by` wrote anew at `path` over its `target`, or as a new one
    /// without. Also where it is now.
    pub(super) fn save_anew(
        &self,
        path: &str,
        by: u32,
        parent: Option<&str>,
        src: &Path,
        target: Option<Target>,
    ) -> Result<(Saved, String), String> {
        let from = target.as_ref().and_then(Target::known).unwrap_or_default();
        let name = self.to_server_name(paths::leaf(path));
        let over = match target {
            Some(Target { id, base: Ok(base), copy: None, .. }) => self.save_over(&id, parent, &name, src, base),
            Some(Target { id, copy, .. }) => self.save_apart(&id, copy.as_ref(), parent, &name, src),
            None => Err(GONE.into()),
        };
        let saved = match over {
            // Only then: after any other failure the file is still there, and the save is to be sent again.
            Err(err) if err == GONE => self.send_new(parent, &name, src).map(|(id, version)| Saved::There(id, version)),
            over => over,
        }?;
        let folder = paths::parent(path).unwrap_or_else(|| paths::ROOT.into());
        self.invalidate(&folder);
        let at = match &saved {
            Saved::There(id, version) => {
                self.note_saved(path, by, (&from.0, from.1), (id, *version), true);
                path.to_string()
            }
            Saved::Copy(id, version) => self.went_to_copy(path, by, (id, *version), &folder, parent),
        };
        Ok((saved, at))
    }

    /// What program `by` saved at `path` is in conflicted copy `copy`. Returns where that is.
    fn went_to_copy(&self, path: &str, by: u32, copy: (&str, i64), folder: &str, parent: Option<&str>) -> String {
        self.note_copy(path, by, (copy.0.to_string(), copy.1));
        let at = self.copy_path(folder, parent, copy.0, &self.to_server_name(paths::leaf(path)));
        self.note_seen(&at, by, copy.0, copy.1);
        at
    }

    /// Upload a file program `by` changed: over the file it was opened from, checked against
    /// that version, or as a new file (over a same-named one if the app recreated it).
    pub(super) fn upload_back(&self, state: &mut State, by: u32) -> Result<(), String> {
        let Some(src) = state.local.clone() else { return Ok(()) };
        let path = state.node.path.clone();
        let by = state.unseen.as_ref().map_or(by, |unseen| unseen.by);
        let (saved, at) = if let (false, Some(id)) = (state.is_new, state.node.id.clone()) {
            let parent_path = paths::parent(&path).unwrap_or_else(|| paths::ROOT.into());
            let parent = self.resolve(&parent_path).ok().flatten().and_then(|p| p.id);
            let base = sync_plan::base(state.node.version);
            let server_name = self.to_server_name(&state.node.name);
            let saved = match &state.unseen {
                Some(unseen) => self.save_apart(&id, unseen.copy.as_ref(), parent.as_deref(), &server_name, &src)?,
                None => match self.save_over(&id, parent.as_deref(), &server_name, &src, base) {
                    // Deleted meanwhile, it is a new file, and one of that name is another file.
                    Err(err) if err == GONE => {
                        let found = self.find_child(parent.as_deref(), paths::leaf(&path), false);
                        if let Some(there) = found.map_err(|e| e.to_string())? {
                            self.save_apart(&there.id, None, parent.as_deref(), &server_name, &src)?
                        } else {
                            let gone = (state.node.id.take(), state.node.version, state.is_new);
                            (state.node.version, state.is_new) = (0, true);
                            return self.upload_back(state, by).inspect_err(|_| {
                                (state.node.id, state.node.version, state.is_new) = gone;
                            });
                        }
                    }
                    saved => saved?,
                },
            };
            self.invalidate(&parent_path);
            let at = match &saved {
                Saved::There(now, version) => {
                    let whole = state.unseen.is_some();
                    self.note_saved(&path, by, (&id, state.node.version), (now, *version), whole);
                    path
                }
                Saved::Copy(copy, version) => {
                    self.went_to_copy(&path, by, (copy, *version), &parent_path, parent.as_deref())
                }
            };
            (saved, at)
        } else {
            let parent_path = paths::parent(&path).unwrap_or_else(|| paths::ROOT.into());
            let parent = match &state.parent {
                Some(parent) if paths::same_name(&parent.path, &parent_path) => parent.id.clone(),
                // Renamed since it was created.
                _ => self.resolve(&parent_path).map_err(|e| e.to_string())?.ok_or("the folder is gone")?.id,
            };
            let _guard = self.path_lock(&path);
            let _turn = self.save_at(&path);
            // Replace a file of the same name rather than making a "name (2)" copy.
            let anew = self.is_hidden(&path);
            let target = self.target(&path, parent.as_deref(), by, None)?;
            if let Some(target) = &target {
                // An empty save never clobbers a file that has content, unless that was renamed away
                // or emptied here.
                let emptied = state.emptied && target.copy.is_none() && target.base.is_ok();
                if !(anew || emptied) && target.size > 0 && std::fs::metadata(&src).is_ok_and(|m| m.len() == 0) {
                    self.invalidate(&parent_path);
                    return Ok(());
                }
                // If this fails, what is kept is a save of that file.
                if let Some((id, version)) = target.known() {
                    (state.node.id, state.node.version) = (Some(id), version);
                    self.note_save(state);
                }
            }
            self.save_anew(&path, by, parent.as_deref(), &src, target)?
        };
        (state.is_new, state.emptied, state.unseen) = (false, false, None);
        // What else this open file writes belongs to the conflicted copy too, if it became one.
        state.copy_at = matches!(saved, Saved::Copy(..)).then_some(at);
        let (Saved::There(id, version) | Saved::Copy(id, version)) = saved;
        (state.node.id, state.node.version) = (Some(id), version);
        Ok(())
    }
}
