//! Sending one folder's local changes: new files and folders, edits saved over
//! synced files (checked against the version they started from), and restamping
//! what went up so the next save builds on it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::backend::Entry;
use crate::cloud_files::cfapi::{self, FileId};
use crate::cloud_files::local;
use crate::cloud_files::saves::{self, Saved, Target};
use crate::cloud_files::worker::{Shared, lock};
use crate::core::Node;
use crate::paths;
use crate::sync_plan::{self, Local, Stamp, Upload};

/// A listing of the server's folder is used this long for deciding on the files of a long pass.
const LISTED_FOR: Duration = Duration::from_secs(5);

/// A file that went up: where it was, what it is on the server now, what was sent, and the
/// number it was sent under.
type Sent = (PathBuf, Stamp, local::Snapshot, u64);

/// One look at a folder with something to send.
struct Pass<'a> {
    dir: &'a Path,
    /// Which folder it is: a program may give its name to another one.
    id: Option<FileId>,
    node: &'a Node,
    server: Vec<Entry>,
    /// When `server` was asked for, and how many renames there had been.
    listed: (Instant, u64),
    /// False to look at the folder again.
    done: bool,
    /// Files sent but still held by the app that saved them (Excel keeps a workbook open).
    held: Vec<PathBuf>,
    uploaded: Vec<Sent>,
    conflicted: Vec<PathBuf>,
    repaired: bool,
    /// Something was saved into a file that the server has elsewhere now.
    moved: bool,
}

impl Shared {
    /// Upload what changed in one folder. Returns false to retry later.
    pub(super) fn upload_folder(&self, dir: &Path) -> bool {
        // Before a file renamed here is taken for a new one.
        if !self.follow_files(dir) {
            return false;
        }
        let id = cfapi::file_id(dir).ok();
        let Ok(folder) = local::read(dir) else { return !dir.exists() };
        folder.pinned.iter().for_each(|path| self.note_pin(path));
        if let Some(parent) = self.replaced_folder(dir).as_deref().and_then(Path::parent) {
            // Uploads the new one once the old one is in the trash, and then what is in it.
            self.look_into(parent.to_path_buf());
            return true;
        }
        let node = match self.folder(dir) {
            Ok(Some(node)) => node,
            Ok(None) => {
                // The folder itself is new: its parent uploads it first.
                if let Some(parent) = dir.parent().filter(|p| self.rel(p).is_some()) {
                    self.look_into(parent.to_path_buf());
                    if local::stamp(dir).is_some() {
                        // Deleted or renamed on the server. Not if Windows just refused that rename,
                        // which it reports as a change of the folder too.
                        self.note_away(dir);
                        if !lock(&self.refused).contains_key(dir) {
                            self.relist(parent);
                        }
                    }
                }
                return true;
            }
            Err(err) => {
                log::warn!("[drive] could not look up {}: {err}", dir.display());
                return false;
            }
        };
        if node.id.is_some() && local::stamp(dir).is_none() {
            // Windows does not ask about renaming it yet: what is sent from it would stay with
            // the server's folder of the old name. What it holds is looked at again then.
            match self.send_made_folder(dir) {
                Ok(()) => return true,
                Err(err) => log::debug!("[drive] {} is not marked yet: {err}", dir.display()),
            }
        }
        if self.waits_in(dir) && !(self.follow_files(dir) && !self.waits_in(dir)) {
            return false;
        }
        let listed = (Instant::now(), self.renames_so_far());
        let Some(server) = self.server(&node) else { return false };
        let mut pass = Pass {
            dir,
            id,
            node: &node,
            server,
            listed,
            done: true,
            held: Vec::new(),
            uploaded: Vec::new(),
            conflicted: Vec::new(),
            repaired: false,
            moved: false,
        };
        for step in sync_plan::uploads(&folder.items, &pass.server) {
            // The drive stops: what is left is sent at the next start.
            if self.out_of_time() {
                pass.done = false;
                break;
            }
            log::debug!("[drive] upload in {}: {step:?}", dir.display());
            let planned = folder.items.iter().find(|item| item.name == step.name());
            let sent = planned.is_some_and(|planned| self.take_step(&mut pass, planned));
            pass.done &= sent;
        }
        self.finish_pass(pass)
    }

    /// Send one planned item, decided anew on what its path holds now: a program may have renamed
    /// it, or put another file there, while the ones before it were sent. False to look again.
    fn take_step(&self, pass: &mut Pass<'_>, planned: &Local) -> bool {
        let path = pass.dir.join(&planned.name);
        let number = self.start_sending(&path);
        // From here on a rename waits until the file is open, or this gives way to it.
        let is_there = pass.id.is_some() && cfapi::file_id(pass.dir).ok() == pass.id;
        let is_planned = || is_there && local::look(&path).as_ref() == Some(planned);
        let another = || !is_planned() || self.went_elsewhere(&path) || self.is_from_elsewhere(&path);
        let went_up = if self.is_renaming(&path) || another() {
            log::debug!("[drive] {} changed since it was planned", path.display());
            // Looked at again once it is quiet, also while the drive stops.
            self.changed(pass.dir.to_path_buf());
            Some(false)
        } else if self.list_again(pass) {
            let step = sync_plan::uploads(std::slice::from_ref(planned), &pass.server).pop();
            step.map_or(Some(true), |step| self.send_step(pass, &step, &path, number))
        } else {
            Some(false)
        };
        if went_up.is_some() {
            self.note_sent(number, None);
        }
        went_up.unwrap_or(true)
    }

    /// Ask for the server's listing again if it is old or from before a rename.
    fn list_again(&self, pass: &mut Pass<'_>) -> bool {
        let renames = self.renames_so_far();
        if pass.listed.0.elapsed() < LISTED_FOR && !self.renamed_in_since(pass.dir, pass.listed.1) {
            return true;
        }
        let Some(server) = self.server(pass.node) else { return false };
        (pass.server, pass.listed) = (server, (Instant::now(), renames));
        true
    }

    /// `None` when the file went up as `number`, else whether nothing is left to do for it.
    fn send_step(&self, pass: &mut Pass<'_>, step: &Upload, path: &Path, number: u64) -> Option<bool> {
        let server_name = self.core.to_server_name(step.name());
        let failed = |err: String| {
            log::warn!("[drive] upload of {} failed: {err}", path.display());
            Some(false)
        };
        if let Upload::Folder { existing, .. } = step {
            return match self.upload_made_folder(pass.node, path, &server_name, existing.clone()) {
                Ok(()) => Some(true),
                Err(err) => failed(err),
            };
        }
        let before = local::snapshot(path);
        if before.is_none() {
            return Some(false);
        }
        let key = saves::key(path);
        if lock(&self.kept).get(&key).is_some_and(|(kept, _)| *kept == before) {
            pass.conflicted.push(path.to_path_buf());
            return Some(true);
        }
        // Sent unchanged before: sending it again would only bump its version.
        if lock(&self.sent).get(&key) == Some(&before) {
            if !self.mark_sent(path, &key, &before) {
                pass.held.push(path.to_path_buf());
            }
            return Some(true);
        }
        // Not an edit: as synced, it is refreshed from the server like any other copy.
        match local::mark_unedited(path, sync_plan::synced_size(step, &pass.server)) {
            Ok(false) => {}
            Ok(true) => {
                pass.repaired = true;
                return Some(true);
            }
            Err(err) => {
                log::debug!("[drive] {} is marked synced later: {err}", path.display());
                return Some(false);
            }
        }
        // Renamed or deleted while it is sent, it is found again by this.
        self.see(path);
        let target = self.target(step, path, &pass.server);
        if !self.may_open(number, path) {
            return Some(false);
        }
        match self.save(pass.node, target, &server_name, path, number) {
            Ok(Saved::There(stamp)) => {
                pass.moved |= matches!(step, Upload::Changed { id, .. } if !pass.server.iter().any(|e| e.id == *id));
                self.note_went_up(number, &stamp);
                pass.uploaded.push((path.to_path_buf(), stamp, before, number));
                None
            }
            Ok(Saved::Beside(original)) => {
                lock(&self.kept).insert(key, (before, original));
                pass.conflicted.push(path.to_path_buf());
                Some(true)
            }
            Err(err) => failed(err),
        }
    }

    /// Mark what went up as synced, and put back what went up as a conflicted copy.
    fn finish_pass(&self, mut pass: Pass<'_>) -> bool {
        if !pass.uploaded.is_empty() || !pass.conflicted.is_empty() {
            self.core.invalidate(&pass.node.path);
        }
        if !pass.conflicted.is_empty() {
            let server = self.server(pass.node);
            for path in std::mem::take(&mut pass.conflicted) {
                match server.as_ref().and_then(|server| self.go_back(&path, server)) {
                    Some(elsewhere) => pass.repaired |= elsewhere,
                    None => pass.held.push(path),
                }
            }
        }
        let mut astray = false;
        for (path, stamp, before, number) in std::mem::take(&mut pass.uploaded) {
            // Where it is now shows once that is over, and Windows may refuse the move.
            while self.is_renaming(&path) {
                std::thread::sleep(Duration::from_millis(5));
            }
            // The version this upload made: a listing could already show someone's later one.
            let now = self.note_sent(number, Some(&stamp));
            if now.is_none() && self.trash_replaced(&path, &stamp, &before) {
                continue;
            }
            let now = now.unwrap_or_else(|| path.clone());
            let here = saves::key(&path) == saves::key(&now);
            // By the name it has here; the noted one is in lower case.
            let path = if here { path } else { now };
            if local::snapshot(&path) == before {
                match local::adopt(&path, &stamp, &before) {
                    Ok(()) => self.forget_seen(&path),
                    Err(err) => {
                        log::debug!("[drive] {} stays unmarked while an app holds it: {err}", path.display());
                        lock(&self.sent).insert(saves::key(&path), before);
                        pass.held.push(path);
                    }
                }
                continue;
            }
            // Edited again while uploading: left unsynced, so the next pass sends it. Renamed
            // unchanged, it is not sent twice.
            lock(&self.sent).insert(saves::key(&path), before);
            astray = true;
            pass.done = false;
        }
        if astray {
            self.follow_files(pass.dir);
        }
        if pass.repaired {
            // Bring the repaired copies up to the server's version now.
            self.core.invalidate(&pass.node.path);
            self.resync_folder(pass.dir);
        }
        if pass.moved {
            // It is shown there, and its copy here goes.
            self.relist(pass.dir);
        }
        // Waiting only for apps to let go: later passes check that here, not on the server.
        if pass.done && !pass.held.is_empty() {
            lock(&self.waiting).insert(pass.dir.to_path_buf(), pass.held);
            return false;
        }
        lock(&self.waiting).remove(pass.dir);
        pass.done && pass.held.is_empty()
    }

    /// A program moved another file into the place of the one that went up as `stamp`, which was
    /// `before` then. It goes to the trash on the server: it is gone here, or has another name and
    /// is sent by that. False if it is still here.
    fn trash_replaced(&self, path: &Path, stamp: &Stamp, before: &local::Snapshot) -> bool {
        let Some((_, _, file)) = before else { return false };
        match cfapi::find_file(&self.root, *file) {
            Ok(Some(now)) if saves::key(&now) == saves::key(path) => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
        let backend = self.core.backend();
        let trashed = match backend.current_version(&stamp.id) {
            // Someone saved over it, or it went with the move.
            Ok(now) if now != Some(stamp.version) => Ok(()),
            Ok(_) => backend.delete(&stamp.id),
            Err(err) => Err(err),
        };
        if let Err(err) = trashed {
            log::warn!("[drive] what was at {} before stays on the server: {err}", path.display());
        }
        true
    }

    /// Bring the file at `path`, kept as a conflicted copy, back to the server's version. `None`
    /// while a program has it open; true if the server has it elsewhere, or by another name, now.
    fn go_back(&self, path: &Path, server: &[Entry]) -> Option<bool> {
        let key = saves::key(path);
        let Some((before, id)) = lock(&self.kept).get(&key).cloned() else { return Some(false) };
        if local::snapshot(path) != before {
            return None;
        }
        let current = server.iter().find(|e| e.id == id);
        let back =
            current.map_or_else(|| local::give_up(path, &id, &before), |current| local::revert(path, current, &before));
        if let Err(err) = back {
            log::debug!("[drive] {} goes back to the server's version later: {err}", path.display());
            // If it was cut off after the file was marked, that is refreshed like any other.
            self.relist(path.parent().unwrap_or(&self.root));
            return None;
        }
        lock(&self.kept).remove(&key);
        self.forget_seen(path);
        if let Some(current) = current {
            self.note_synced(path, &Stamp::of(current));
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        Some(current.is_none_or(|current| current.name != name))
    }

    /// The server file that a new or changed local file is a save of; `None` for a new one.
    fn target(&self, step: &Upload, path: &Path, server: &[Entry]) -> Option<Target> {
        match step {
            // A new file over a same-named server one replaces it as asked; a rewrite keeps its version check.
            Upload::File { replace, .. } => {
                let deleted = self.take_delete(path).map(|(id, v)| (id, Ok(sync_plan::base(v))));
                // Over a server file of the same name: checked if it replaced that file's synced copy.
                deleted
                    .or_else(|| {
                        let there = replace.as_ref().and_then(|id| server.iter().find(|e| e.id == *id))?;
                        let base = sync_plan::rewrite_base(there, self.synced_version(path, &there.id));
                        Some((there.id.clone(), base))
                    })
                    // A save under the name the server renamed away is still that file, not a new one.
                    .or_else(|| self.renamed_away(path, server).map(|(id, base)| (id, Ok(base))))
            }
            // An earlier upload of this file that could not restamp it moved the version on.
            Upload::Changed { id, base, .. } => {
                let synced = self.synced_version(path, id).unwrap_or(*base);
                Some((id.clone(), Ok(sync_plan::base(synced.max(*base)))))
            }
            Upload::Folder { .. } => None,
        }
    }

    /// Have the server get `dir`, and the folders around it, if they were made here a moment ago:
    /// Windows moves nothing from the cloud into a folder that is not. None is started after `until`.
    pub(super) fn send_made_folders(&self, dir: &Path, until: Instant) {
        let inside = dir.ancestors().take_while(|dir| *dir != self.root && self.rel(dir).is_some());
        let mut made: Vec<&Path> = inside.filter(|dir| local::stamp(dir).is_none()).collect();
        while let Some(path) = made.pop().filter(|_| Instant::now() < until) {
            // The worker may be sending it too: then it is there at the second look.
            if let Err(err) = self.send_made_folder(path).or_else(|_| self.send_made_folder(path)) {
                log::warn!("[drive] {} could not be sent for what is moved into it: {err}", path.display());
                return;
            }
        }
    }

    fn send_made_folder(&self, path: &Path) -> Result<(), String> {
        let around = path.parent().unwrap_or(&self.root);
        self.forget_listing(around);
        let parent = self.folder(around).ok().flatten().ok_or("the folder around it is not there")?;
        let server = self.server(&parent).ok_or("no answer about the folder around it")?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let existing = server.into_iter().find(|e| e.is_folder && paths::same_name(&e.name, &name)).map(|e| e.id);
        self.upload_made_folder(&parent, path, &self.core.to_server_name(&name), existing)
    }

    /// Make a folder that was made here on the server too, or adopt the one that is there.
    fn upload_made_folder(
        &self,
        parent: &Node,
        path: &Path,
        server_name: &str,
        mut existing: Option<String>,
    ) -> Result<(), String> {
        if self.has_deletes_at(path) {
            if !self.finish_deletes_at(path) {
                return Err("the one deleted before it is still on the server".into());
            }
            self.core.invalidate(&parent.path);
            let server = self.server(parent).ok_or("no answer about its folder")?;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            existing = server.into_iter().find(|e| e.is_folder && paths::same_name(&e.name, &name)).map(|e| e.id);
        }
        if let Some(id) = &existing {
            // Deleted here under another name and in use again: what goes into it is not to go to the trash.
            self.forget_delete(id);
        }
        let folder = cfapi::file_id(path).map_err(|_| "it is not here any more")?;
        let is_new = existing.is_none();
        let id = existing.map_or_else(|| self.core.backend().mkdir(parent.id.as_deref(), server_name), Ok)?;
        if let Err(err) = local::adopt_folder(path, &Stamp { id: id.clone(), version: 0 }) {
            // Another one may have that name by now.
            if is_new && cfapi::file_id(path).ok() != Some(folder) {
                self.trash_made(&id, path);
            }
            return Err(err.to_string());
        }
        // A resync must not see the old listing and remove the new folder.
        self.core.invalidate(&parent.path);
        // Nor see what was in one that had this name before, and take that for what is here.
        self.forget_listing(path);
        // Only now may it hold placeholders: bring in what the server has there.
        self.resync_folder(path);
        self.look_into(path.to_path_buf());
        Ok(())
    }

    /// The folder at `path` was renamed or deleted here while the server was making it as `id`:
    /// that goes again, unless someone has put something in it.
    fn trash_made(&self, id: &str, path: &Path) {
        let backend = self.core.backend();
        let trashed =
            backend.list(Some(id)).and_then(|inside| if inside.is_empty() { backend.delete(id) } else { Ok(()) });
        if let Err(err) = trashed {
            log::warn!("[drive] an empty {} stays on the server: {err}", path.display());
        }
        self.forget_listing(path.parent().unwrap_or(&self.root));
    }

    /// Whether `dir` still waits only for apps to let go of files it sent. Those let go
    /// are marked synced without listing the folder; one changed since needs a full pass.
    pub(super) fn still_held(&self, dir: &Path) -> bool {
        let Some(mut held) = lock(&self.waiting).remove(dir) else { return false };
        for path in &held {
            let (key, now) = (saves::key(path), local::snapshot(path));
            let kept = lock(&self.kept).get(&key).is_some_and(|(kept, _)| *kept == now);
            // One kept as a conflicted copy goes back to the server's version, which that has to tell.
            if kept && local::replaceable(path) || !kept && lock(&self.sent).get(&key) != Some(&now) {
                return false;
            }
        }
        let is_kept = |path: &Path| lock(&self.kept).contains_key(&saves::key(path));
        held.retain(|path| {
            let key = saves::key(path);
            let sent = lock(&self.sent).get(&key).cloned();
            is_kept(path) || !sent.is_none_or(|sent| self.mark_sent(path, &key, &sent))
        });
        if held.is_empty() {
            return false;
        }
        lock(&self.waiting).insert(dir.to_path_buf(), held);
        true
    }
}
