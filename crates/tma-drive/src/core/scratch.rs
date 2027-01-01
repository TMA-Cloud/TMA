//! Scratch files apps keep beside a document while saving: Office's backup and
//! temporary copies, LibreOffice's `lu*.tmp`, lock files (see
//! `sync_plan::is_local_only`). They exist only here, so a save never uploads
//! them, and the new copy replaces the document on the server under its id.
//!
//! Word renames the document to a backup name, writes the new copy, renames it
//! over the document's name and deletes the backup. The first rename only hides
//! the server file here; the second replaces its contents.

use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

use jiff::Timestamp;

use super::handle::Handle;
use super::on_the_way::Noted;
use super::save::{Saved, Target};
use super::{Core, FsError, FsResult, Node, handle, lock, times};
use crate::{editing, paths, sync_plan};

#[derive(Debug, Clone)]
pub(super) struct Scratch {
    pub path: String,
    /// The local contents, once something wrote or read them.
    pub staging: Option<PathBuf>,
    /// The server file this is a backup of; its contents until `staging` holds them.
    pub backup_of: Option<String>,
    /// The server file it was a backup of before something was saved over that.
    pub copy_of: Option<String>,
    /// Where that file was.
    pub original: String,
    /// Office made it, and deletes it again.
    pub by_office: bool,
    /// That file got other contents since, and nothing kept the old ones.
    pub lost: bool,
    pub size: u64,
    pub modified: Timestamp,
}

/// A document that was renamed to a backup name. The server has it as it was.
#[derive(Debug, Clone)]
pub(super) struct Hidden {
    pub id: String,
    pub path: String,
    /// The version that the program which renamed it had seen.
    pub version: i64,
}

pub(super) fn is_scratch_name(path: &str) -> bool {
    sync_plan::is_local_only(paths::leaf(path))
}

/// Whether `backup` is the name Office gives `document` while it saves over it, only to delete
/// that right after.
fn is_office_backup(document: &str, backup: &str) -> bool {
    let (document, name) = (paths::leaf(document), paths::leaf(backup).to_lowercase());
    if !editing::has_owner_files(document) && !editing::open_by_handle(document) {
        return false;
    }
    let number = name.strip_prefix("ppt").and_then(|rest| rest.strip_suffix(".tmp"));
    name.starts_with("~wrl")
        || number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_hexdigit()))
        || !name.contains('.')
}

fn parent_of(path: &str) -> String {
    paths::parent(path).unwrap_or_else(|| paths::ROOT.into())
}

impl Core {
    pub(super) fn scratch(&self, path: &str) -> Option<Scratch> {
        lock(&self.scratch).get(&paths::key(path)).cloned()
    }

    /// A new scratch file, replacing any scratch file already at `path`.
    pub(super) fn add_scratch(&self, path: &str, staging: PathBuf) {
        let old = lock(&self.scratch).insert(
            paths::key(path),
            Scratch {
                path: path.to_string(),
                staging: Some(staging),
                backup_of: None,
                copy_of: None,
                original: String::new(),
                by_office: false,
                lost: false,
                size: 0,
                modified: times::now(),
            },
        );
        if let Some(old) = old.and_then(|s| s.staging) {
            let _ = std::fs::remove_file(old);
        }
        self.invalidate(&parent_of(path));
        self.settle_edits(&parent_of(path));
    }

    /// Date the scratch file at `path`. Whether there is one.
    pub(super) fn date_scratch(&self, path: &str, at: Timestamp) -> FsResult<bool> {
        let mut scratch = lock(&self.scratch);
        let Some(s) = scratch.get_mut(&paths::key(path)) else { return Ok(false) };
        s.modified = at;
        s.staging.as_ref().map_or(Ok(()), |staging| times::date(staging, at)).map_err(handle::io)?;
        Ok(true)
    }

    /// Where a scratch file's contents now live (after a first read or write).
    pub(super) fn keep_scratch(&self, path: &str, staging: PathBuf) {
        if let Some(s) = lock(&self.scratch).get_mut(&paths::key(path)) {
            s.staging = Some(staging);
        }
    }

    /// Whether a server file is hidden because an app renamed it to a backup name.
    pub(super) fn is_hidden(&self, path: &str) -> bool {
        lock(&self.hidden).contains_key(&paths::key(path))
    }

    /// The scratch files in a folder, listed beside its server items.
    pub(super) fn scratch_nodes(&self, folder: &str) -> Vec<Node> {
        let folder = paths::key(folder);
        lock(&self.scratch)
            .values()
            .filter(|s| paths::parent(&s.path).map(|p| paths::key(&p)) == Some(folder.clone()))
            .map(|s| {
                let staged = s.staging.as_ref().and_then(|p| std::fs::metadata(p).ok());
                Node {
                    size: staged.as_ref().map_or(s.size, std::fs::Metadata::len),
                    modified: staged.as_ref().and_then(times::of).unwrap_or(s.modified),
                    ..Node::new(s.path.clone(), None, false)
                }
            })
            .collect()
    }

    /// A document renamed to a backup name: the server keeps it as it is. A program that has it
    /// `open` goes on with the backup.
    pub(super) fn stash_backup(&self, node: &Node, id: &str, to: &str, by: u32, open: Option<&Handle>) {
        let staging = open.and_then(|open| {
            let mut state = open.hold();
            // What was read before someone else saved, or replaced it, is not what is renamed.
            let is_it = state.node.id.as_deref() == Some(id) && state.node.version == node.version;
            is_it.then(|| state.become_scratch(to)).flatten()
        });
        // A save the server did not take yet is what the file holds for all here.
        let staging = staging.or_else(|| self.copy_of_kept(&node.path, id));
        // What is written there anew is a save over what is renamed away now.
        self.note_opened(&node.path, by, id, node.version);
        let version = self.opened_version(&node.path, by, id).unwrap_or(node.version);
        let hidden = Hidden { id: id.to_string(), path: node.path.clone(), version };
        lock(&self.hidden).insert(paths::key(&node.path), hidden);
        let backup = Scratch {
            path: to.to_string(),
            staging,
            backup_of: Some(id.to_string()),
            copy_of: None,
            original: node.path.clone(),
            by_office: is_office_backup(&node.path, to),
            lost: false,
            size: node.size,
            modified: node.modified,
        };
        lock(&self.scratch).insert(paths::key(to), backup);
        self.invalidate(&parent_of(&node.path));
        self.invalidate(&parent_of(to));
    }

    /// Server file `id` is about to get other contents, or to go. A backup made of it, which
    /// is a file of its own by now, first gets a copy of what it is a backup of.
    pub(super) fn keep_backup(&self, id: &str) -> Result<(), String> {
        // Hidden, the document is still that same file.
        if self.hidden_original(id).is_some() {
            return Ok(());
        }
        let is_backup = |s: &&mut Scratch| s.backup_of.as_deref() == Some(id);
        // One that has its contents here has nothing to do with the file any more.
        lock(&self.scratch)
            .values_mut()
            .filter(is_backup)
            .filter(|s| s.staging.is_some())
            .for_each(|s| s.copy_of = s.backup_of.take());
        let backup =
            lock(&self.scratch).values_mut().find(is_backup).map(|s| (s.path.clone(), s.by_office, s.modified));
        let Some((path, by_office, modified)) = backup else { return Ok(()) };
        let staging = if by_office {
            None
        } else {
            let local = self.new_staging_file();
            match self.backend.download(id, &local) {
                Ok(()) => {
                    let _ = times::date(&local, modified);
                    Some(local)
                }
                Err(_) if self.backend.current_version(id) == Ok(None) => None,
                Err(err) => {
                    let _ = std::fs::remove_file(&local);
                    return Err(format!("could not keep the contents of {path}: {err}"));
                }
            }
        };
        if let Some(s) = lock(&self.scratch).values_mut().find(is_backup) {
            (s.copy_of, s.lost, s.staging) = (s.backup_of.take(), staging.is_none(), staging);
        }
        Ok(())
    }

    /// Where the document a backup was made from is hidden, if it still is.
    pub(super) fn hidden_original(&self, id: &str) -> Option<String> {
        lock(&self.hidden).values().find(|hidden| hidden.id == id).map(|hidden| hidden.path.clone())
    }

    pub(super) fn unhide(&self, path: &str) -> Option<Hidden> {
        lock(&self.hidden).remove(&paths::key(path))
    }

    /// What is written anew where a backup came from is not saved meanwhile: until that is done
    /// or has yet to begin, the old contents are neither the backup's nor the document's.
    fn original_lock(&self, s: &Scratch) -> Option<MutexGuard<'_, ()>> {
        s.backup_of.as_ref().map(|_| self.path_lock(&s.original))
    }

    /// A scratch file deleted. A backup deleted while its document is still
    /// hidden was a real file renamed by hand, so that file is deleted for good.
    pub(super) fn delete_scratch(&self, path: &str) -> FsResult<()> {
        let _guard = self.scratch(path).and_then(|s| self.original_lock(&s));
        let Some(s) = self.scratch(path) else { return Ok(()) };
        if let Some(id) = &s.backup_of
            && let Some(original) = self.hidden_original(id)
        {
            let gone = self.going(&original, Some(id));
            let kept = self.set_aside(&original);
            let deleted = self.delete_on_server(id);
            self.settle(kept, deleted.is_ok(), &gone);
            deleted?;
            self.unhide(&original);
            self.invalidate(&parent_of(&original));
        }
        lock(&self.scratch).remove(&paths::key(path));
        if let Some(staging) = &s.staging {
            let _ = std::fs::remove_file(staging);
        }
        self.settle_edits(&parent_of(path));
        self.invalidate(&parent_of(path));
        Ok(())
    }

    /// A scratch file is about to get the name `to`: what has it goes, a file on the server too.
    pub(super) fn clear_for_scratch(&self, to: &str) -> FsResult<()> {
        if self.scratch(to).is_some() {
            // It is only here, and hides what the server may have under that name. The server is
            // not asked: without an answer the rename would fail with this gone.
            return self.delete_scratch(to);
        }
        self.untrack_empty(to);
        let there = self.resolve(to)?.filter(|n| !n.is_folder).and_then(|n| n.id);
        let gone = self.going(to, there.as_deref());
        let kept = self.set_aside(to);
        let deleted = there.as_deref().map_or(Ok(()), |id| self.delete_on_server(id));
        self.settle(kept, deleted.is_ok(), &gone);
        self.invalidate(&parent_of(to));
        deleted
    }

    /// A file that is only here, and empty, is renamed to a scratch name: it is never sent then.
    /// False if it is not here any more: it was sent before. Nothing but `open` has one just `made`.
    pub(super) fn empty_to_scratch(&self, from: &str, to: &str, open: Option<&Handle>, made: bool) -> FsResult<bool> {
        let mut open = open.map(Handle::hold);
        if let Some(open) = &mut open {
            self.ensure_file(open)?;
        }
        let staged = open.as_ref().and_then(|open| open.local.clone());
        let staging = staged.clone().unwrap_or_else(|| self.new_staging_file());
        std::fs::OpenOptions::new().append(true).create(true).open(&staging).map_err(handle::io)?;
        let empty = self.untrack_empty(from);
        if !(self.drop_unsaved(&self.going(from, None)) || empty || made) {
            if staged.is_none() {
                let _ = std::fs::remove_file(&staging);
            }
            return Ok(false);
        }
        if let Some(open) = &mut open {
            open.become_scratch(to);
        }
        self.add_scratch(to, staging);
        Ok(true)
    }

    /// Rename a scratch file: to another scratch name it stays local; onto a
    /// real name it becomes that file, replacing the server copy under its id. So does the
    /// one a program has `open`, which may go on writing to it. Returns where it is now.
    pub(super) fn rename_scratch(&self, from: &str, to: &str, by: u32, open: Option<&Handle>) -> FsResult<String> {
        // Nothing is written to it meanwhile.
        let mut open = open.filter(|h| h.is_scratch()).map(Handle::hold);
        if is_scratch_name(to) {
            if !paths::same_name(from, to) {
                self.clear_for_scratch(to)?;
            }
        } else if let Some(original) = self.scratch(from).and_then(|s| self.hidden_original(&s.backup_of?))
            && !paths::same_name(&original, to)
            && self.resolve(&original)?.is_some()
        {
            // Written anew, but only here so far: sent now, it stays when the backup goes.
            let sent = self.send_to_rename(&original, by, None);
            // Else the program's own save of it was faster.
            if self.is_hidden(&original) {
                sent?;
            }
        }
        let mut guard = self.scratch(from).and_then(|s| self.original_lock(&s));
        let Some(mut s) = lock(&self.scratch).remove(&paths::key(from)) else { return Err(FsError::NotFound) };
        if s.staging.is_some() {
            guard = None;
        }
        // As the folder last showed it: a fresh listing would have what nobody here saw.
        let shown = self.resolve(to).ok().flatten().and_then(|node| Some((node.id?, node.version)));
        self.invalidate(&parent_of(from));
        self.invalidate(&parent_of(to));
        if is_scratch_name(to) {
            s.path = to.to_string();
            lock(&self.scratch).insert(paths::key(to), s);
            return Ok(to.to_string());
        }
        let restore = |s: Scratch| {
            lock(&self.scratch).insert(paths::key(from), s);
        };
        let there = self.resolve(to).ok().flatten().and_then(|node| node.id);
        let gone = self.replaced(to, there.as_deref());
        let saved = match s.staging.clone() {
            Some(staging) => match self.never_replaced(&s, &staging, there.as_deref()) {
                Some((id, version)) => Ok((Some(id), version, to.to_string())),
                None => self.upload_scratch(&staging, to, by, shown).map_err(|err| {
                    log::warn!("upload failed for {to}: {err}");
                    FsError::AccessDenied
                }),
            },
            None => self.put_back_scratch(&s, to, by),
        };
        drop(guard);
        let (id, version, at) = saved.inspect_err(|_| restore(s.clone()))?;
        if !paths::same_name(&s.original, to) && paths::same_name(&at, to) {
            // It takes the place of what is kept there. A backup put back does not: that is a newer save.
            self.drop_unsaved(&gone);
        }
        match &mut open {
            Some(open) => open.leave_scratch(&at, id, version),
            None => _ = s.staging.map(std::fs::remove_file),
        }
        Ok(at)
    }

    /// The id and version of the document that this is put back as, as the save it made room for
    /// was refused: that has never been replaced. A program that puts back its backup has not
    /// seen what is in it, so that is no save.
    fn never_replaced(&self, s: &Scratch, staging: &Path, there: Option<&str>) -> Option<(String, i64)> {
        let id = s.copy_of.as_deref().filter(|id| there == Some(*id))?;
        self.version_if_same(id, staging).map(|version| (id.to_string(), version))
    }

    /// A scratch file never read or written gets a real name: a backup put back, moved
    /// elsewhere, or an empty file. Its server id and version, if it has any, and where it is.
    fn put_back_scratch(&self, s: &Scratch, to: &str, by: u32) -> FsResult<(Option<String>, i64, String)> {
        if s.lost {
            return Err(FsError::AccessDenied);
        }
        let Some(id) = &s.backup_of else {
            self.track_empty(to, s.modified);
            return Ok((None, 0, to.to_string()));
        };
        let original = self.hidden_original(id).ok_or(FsError::AccessDenied)?;
        let hidden = self.unhide(&original);
        let mut at = to.to_string();
        if !paths::same_name(&original, to) {
            let renamed = || {
                let node = self.resolve(&original)?.filter(|node| node.id.as_ref() == Some(id));
                self.rename_on_server(&node.ok_or(FsError::NotFound)?, id, &original, to, by)
            };
            at = renamed().inspect_err(|_| {
                lock(&self.hidden).extend(hidden.map(|hidden| (paths::key(&original), hidden)));
            })?;
            self.move_waiting_of(id, &original, &at);
            self.invalidate(&parent_of(&original));
            self.invalidate(&parent_of(&at));
        } else {
            // An empty file made there anew is replaced.
            self.untrack_empty(to);
        }
        let version = self.resolve(&at).ok().flatten().map_or(0, |node| node.version);
        Ok((Some(id.clone()), version, at))
    }

    /// Put a scratch file's contents at `to`: over the file there (also one an app hid by
    /// renaming it to a backup name), keeping its id, or as a new file. Returns id and version,
    /// and where it is. The folder has `shown` what is there, by id and version.
    fn upload_scratch(
        &self,
        staging: &Path,
        to: &str,
        by: u32,
        shown: Option<(String, i64)>,
    ) -> Result<(Option<String>, i64, String), String> {
        // Should the app be killed, the program was not told that this failed.
        let mut noted = self.note_staged(staging, None, 0, to);
        let parent = self.resolve(&parent_of(to)).map_err(|e| e.to_string())?.filter(|p| p.is_folder);
        let parent = parent.ok_or("the folder is gone")?.id;
        let _guard = self.path_lock(to);
        let _turn = self.save_at(to);
        // Checked against the version the app opened the document at.
        let target = self.target(to, parent.as_deref(), by, shown)?;
        if let Some((id, version)) = target.as_ref().and_then(Target::known) {
            noted.take().into_iter().for_each(Noted::leave);
            noted = self.note_staged(staging, Some(id), version, to);
        }
        let (Saved::There(id, version) | Saved::Copy(id, version), at) =
            self.save_anew(to, by, parent.as_deref(), staging, target)?;
        drop(noted);
        self.untrack_empty(to);
        Ok((Some(id), version, at))
    }
}
