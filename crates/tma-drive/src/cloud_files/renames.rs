//! Renames, moves and items leaving the drive folder, as the programs here make them. Windows
//! asks before each one, and the server follows before it is allowed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::cfapi::Refusal;
use super::local;
use super::saves::key;
use super::worker::{Shared, lock};
use crate::backend::Entry;
use crate::core::FsError;
use crate::paths;
use crate::sync_plan::{self, Backup, Stamp};

/// Windows makes a rename right after the drive agreed to it, or not at all. But it lets all wait
/// for seconds now and then, as when a folder of another cloud is set up.
const RENAMED_WITHIN: Duration = Duration::from_secs(4);
/// And looked for this often: the whole computer may have stood still, and Windows with it.
const RENAMED_LOOKS: u32 = 60;

/// An item being renamed or moved inside the drive folder.
#[derive(Debug, Clone)]
pub(super) struct Renamed {
    pub from: PathBuf,
    pub to: PathBuf,
    /// The placeholder's identity (see `Stamp`).
    pub identity: Vec<u8>,
    pub is_dir: bool,
}

fn unsuccessful(why: impl std::fmt::Display) -> Refusal {
    log::warn!("[drive] rename: {why}");
    Refusal::Unsuccessful
}

/// What is noted for `from` and all in it goes by the names under `to` from now on.
fn rekey<V>(noted: &mut HashMap<String, V>, from: &Path, to: &Path) {
    let (from, to) = (key(from), key(to));
    let moved: Vec<(String, V)> = noted.extract_if(|path, _| paths::is_at_or_under(path, &from)).collect();
    noted.retain(|path, _| !paths::is_at_or_under(path, &to));
    noted.extend(moved.into_iter().map(|(path, value)| (paths::moved(&path, &from, &to), value)));
}

impl Shared {
    /// The server's listing of the folder `rel` is in, or `None` when there is no answer.
    fn siblings(&self, rel: &str) -> Option<Vec<Entry>> {
        let folder = self.core.resolve(&paths::parent(rel)?).ok().flatten()?;
        Some(self.core.children(&folder).ok()?.iter().filter_map(local::entry).collect())
    }

    /// Whether a placeholder is a save's backup copy (see `sync_plan::is_save_backup`), and of
    /// which document, which the server still has under its own name.
    fn backup(&self, rel: &str, identity: &[u8], is_dir: bool) -> Backup {
        let name = paths::leaf(rel);
        let Some(stamp) = Stamp::decode(identity).filter(|_| !is_dir && sync_plan::is_local_only(name)) else {
            return Backup::No;
        };
        sync_plan::backup(name, is_dir, &stamp.id, self.siblings(rel).as_deref())
    }

    /// The drive path of the document a save's backup copy was renamed from.
    pub(super) fn backup_of(&self, rel: &str, identity: &[u8]) -> Option<String> {
        match self.backup(rel, identity, false) {
            Backup::Of(name) => Some(paths::join(&paths::parent(rel)?, &name)),
            Backup::No | Backup::Unknown => None,
        }
    }

    /// A placeholder left the drive folder: it goes to the trash, unless it is the backup a
    /// save made, or may be: the server file is then the document that was just saved.
    pub(super) fn left(&self, path: &Path, identity: &[u8], is_dir: bool) {
        let Some(stamp) = Stamp::decode(identity) else { return };
        let Some(rel) = self.rel(path) else { return };
        match self.backup(&rel, identity, is_dir) {
            Backup::No => self.queue_delete(stamp.id, stamp.version, path.to_path_buf(), is_dir),
            Backup::Of(name) => log::debug!("[drive] {rel} was the backup of {name}"),
            Backup::Unknown => log::info!("[drive] {rel} may be a backup; the server keeps its file"),
        }
    }

    /// Have the server follow a rename; it is refused if it cannot, so both sides stay the
    /// same. Nothing is changed any more after `until`, when the program has its refusal.
    pub(super) fn follow_rename(&self, item: &Renamed, until: Instant) -> Result<(), Refusal> {
        let Renamed { from, to, identity, is_dir } = item;
        let (Some(from_rel), Some(to_rel)) = (self.rel(from), self.rel(to)) else {
            return Err(Refusal::NotUnderSyncRoot);
        };
        let same_folder =
            paths::parent(&from_rel).map(|p| paths::key(&p)) == paths::parent(&to_rel).map(|p| paths::key(&p));
        let mut server_from = from_rel.clone();
        let backup = if *is_dir { None } else { self.backup_of(&from_rel, identity) };
        if let Some(original) = backup {
            // A backup put back (the save failed) or moved to another scratch name: nothing changes on the server.
            if paths::same_name(&original, &to_rel) || sync_plan::is_local_only(paths::leaf(&to_rel)) {
                return Ok(());
            }
            server_from = original;
        } else if same_folder && !is_dir && sync_plan::is_save_backup(paths::leaf(&from_rel), paths::leaf(&to_rel)) {
            log::debug!("[drive] save backup {from_rel} -> {to_rel} stays local");
            // The new copy is checked against the version this one holds.
            if let Some((id, version)) = self.last_held(from) {
                self.note_synced(from, &Stamp { id, version });
            }
            return Ok(());
        }
        if self.is_another(from, identity, &server_from) {
            self.relist(from.parent().unwrap_or(&self.root));
            return Err(unsuccessful(format!("someone gave the name {server_from} to another one")));
        }
        if self.is_asked_again(from, to) {
            return Err(unsuccessful("Windows did not make the last one yet"));
        }
        // A change of case only finds the item itself there.
        if !paths::same_name(&from_rel, &to_rel) {
            self.send_made_folders(to.parent().unwrap_or(&self.root), until);
            if !is_dir && !self.let_go(to, until) {
                return Err(unsuccessful(format!("what was at {to_rel} is still there")));
            }
            self.may_take(identity, *is_dir, to, &to_rel)?;
        }
        if Instant::now() >= until {
            return Err(Refusal::TimedOut);
        }
        self.note_rename(from, to);
        let renamed = match self.core.rename(&server_from, &to_rel) {
            Err(FsError::NotFound) if self.is_at(&to_rel, identity) => Ok(()),
            renamed => renamed,
        };
        if renamed.is_ok() {
            self.moved_here(from, to);
            // What was deleted under that name went to the trash for it.
            lock(&self.deletes).remove(&key(to));
        }
        self.note_rename(from, to);
        renamed.map_err(|e| unsuccessful(format!("on the server: {e:?}")))
    }

    /// Whether Windows asked about this rename before and has not made it yet, which the server
    /// followed: when a file in the folder is open it asks twice, and refuses it then.
    fn is_asked_again(&self, from: &Path, to: &Path) -> bool {
        let names = (key(from), key(to));
        self.renames_under_way().iter().filter(|(old, new)| (key(old), key(new)) == names).count() > 1
    }

    /// Whether the server has this very item at `rel`: also when it went back to a name and
    /// Windows made the rename after all (see `take_back`).
    fn is_at(&self, rel: &str, identity: &[u8]) -> bool {
        let there = self.core.resolve(rel).ok().flatten().and_then(|node| node.id);
        there.is_some() && there == Stamp::decode(identity).map(|stamp| stamp.id)
    }

    /// Whether the server has another item at `rel` than the one here at `path`.
    fn is_another(&self, path: &Path, identity: &[u8], rel: &str) -> bool {
        let here = [Stamp::decode(identity).map(|stamp| stamp.id), self.last_held(path).map(|(id, _)| id)];
        let look = || {
            let there = self.core.resolve(rel).ok().flatten().and_then(|node| node.id);
            there.is_some() && !here.contains(&there)
        };
        // Not by a listing from before it was saved.
        here[0].is_some() && look() && {
            self.forget_listing(path.parent().unwrap_or(&self.root));
            look()
        }
    }

    /// Whether a rename to `to` can go ahead: Windows can make it, and the server has
    /// nothing there but what this folder showed, as that goes to the trash.
    fn may_take(&self, identity: &[u8], is_dir: bool, to: &Path, to_rel: &str) -> Result<(), Refusal> {
        if local::is_read_only(to) {
            log::info!("[drive] refused a rename over {to_rel}, which is read-only");
            return Err(Refusal::AccessDenied);
        }
        if !local::replaceable(to) {
            log::info!("[drive] refused a rename over {to_rel}, which is open");
            return Err(Refusal::InUse);
        }
        // Another folder may have that name on the server until this one gets its new one here.
        if to.parent().is_some_and(|dir| matches!(self.folder(dir), Ok(None))) {
            self.relist(to.parent().and_then(Path::parent).filter(|dir| self.rel(dir).is_some()).unwrap_or(&self.root));
            return Err(unsuccessful(format!("the folder of {to_rel} has another name there")));
        }
        // A folder deleted here a moment ago is not empty on the server until that is sent.
        if is_dir && !self.finish_deletes_at(to) {
            return Err(unsuccessful("what had the new name is still on the server"));
        }
        let dir = paths::parent(to_rel).ok_or(Refusal::AccessDenied)?;
        self.core.invalidate(&dir);
        let server = self.siblings(to_rel).ok_or_else(|| unsuccessful("no answer about the new name"))?;
        let (id, name) = (Stamp::decode(identity).map(|s| s.id), paths::leaf(to_rel));
        let there = server.iter().find(|e| e.is_folder == is_dir && paths::same_name(&e.name, name));
        let Some(there) = there.filter(|e| Some(&e.id) != id.as_ref()) else { return Ok(()) };
        if sync_plan::may_replace(self.last_held(to).as_ref(), there) {
            return Ok(());
        }
        log::warn!("[drive] refused a rename over {to_rel}: the server has another one there");
        if let Some(dir) = to.parent() {
            self.relist(dir);
        }
        Err(Refusal::Unsuccessful)
    }

    /// Wait until Windows made the rename the server followed, or take it back there: Windows
    /// refuses to rename a folder while a file in it is open, but only after the drive agreed.
    pub(super) fn settle_rename(&self, item: &Renamed) {
        let Renamed { from, to, identity, .. } = item;
        let Some(id) = Stamp::decode(identity).map(|stamp| stamp.id) else { return };
        let is_there = |path: &Path| local::stamp(path).is_some_and(|stamp| stamp.id == id);
        if key(from) == key(to) {
            return;
        }
        let (started, mut looks) = (Instant::now(), 0);
        while is_there(from) {
            looks += 1;
            if started.elapsed() >= RENAMED_WITHIN && looks >= RENAMED_LOOKS {
                return self.take_back(from, to, &id);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Give server item `id` its name `from` back, unless the rename to `to` stayed here.
    fn take_back(&self, from: &Path, to: &Path, id: &str) {
        let (Some(from_rel), Some(to_rel)) = (self.rel(from), self.rel(to)) else { return };
        let there = self.core.resolve(&to_rel).ok().flatten().and_then(|node| node.id);
        if there.as_deref() != Some(id) {
            return;
        }
        log::info!("[drive] Windows did not rename {from_rel}; the server goes back to that name");
        self.note_rename(from, to);
        if self.core.rename(&to_rel, &from_rel).is_ok() {
            self.moved_here(to, from);
        }
        self.note_rename(from, to);
        if let Some(replaced) = local::stamp(to).filter(|stamp| stamp.id != id) {
            // Still here, it was trashed for the rename.
            let _ = self.core.backend().restore(&replaced.id);
            self.note_synced(to, &replaced);
        }
        [from, to].into_iter().filter_map(|p| p.parent()).for_each(|dir| self.relist(dir));
    }

    /// `from` is called `to` now, on both sides: what is noted by path goes along. Otherwise a
    /// new file under the old name would pass for a save of the one renamed away.
    pub(super) fn moved_here(&self, from: &Path, to: &Path) {
        {
            let mut synced = lock(&self.synced);
            rekey(&mut synced, from, to);
            rekey(&mut lock(&self.sending), from, to);
            lock(&self.moves).note(from, to);
        }
        rekey(&mut lock(&self.sent), from, to);
        rekey(&mut lock(&self.kept), from, to);
        self.move_refused(from, to);
        self.move_deletes(from, to);
        self.move_seen(from, to);
        // Another document may get that name.
        lock(&self.came).retain(|_, (first, _)| !paths::is_at_or_under(&key(first), &key(from)));
        self.synced_changed.store(true, Ordering::Relaxed);
        if from.is_dir() || to.is_dir() {
            // What was still to be sent from the folders in it is found by their new names.
            self.look_through(to);
        }
        for dir in lock(&self.open_folders).values_mut() {
            *dir = paths::moved_path(dir, from, to);
        }
    }
}
