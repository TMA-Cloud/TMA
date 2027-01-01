//! Files that are no placeholders, or not yet: new ones, and documents that a program saved by
//! writing a new file. Windows does not ask the drive before those are renamed or deleted, so
//! what became of one is found out afterwards, by the number Windows knows the file by.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::cfapi;
use super::local;
use super::saves::key;
use super::seen::{Seen, Spot};
use super::turns::is_renamed;
use super::worker::{QUIET, Shared, lock};
use crate::core::Node;
use crate::paths;
use crate::sync_plan::{self, Place, Trail};

/// How long a new file under the old name of a document waits with it for the document's folder.
const WAITS_AT_MOST: Duration = Duration::from_secs(10);

/// The documents followed for one, each `behind` the next as that has yet to leave the name.
struct Round {
    own: usize,
    behind: Vec<String>,
}

/// How following one document went.
enum Followed {
    Done,
    /// The folder it is in now is not on the server yet. Nothing in that is sent before it is.
    Waits,
    /// The server did not answer, or it is being renamed again right now.
    Unanswered,
    /// They swapped names. Each name keeps its document on the server, with the text it has now.
    Ring,
}

/// How the server took the rename of a document.
enum Move {
    /// It has it there, or someone else renamed it too.
    Made,
    Waits,
    /// It cannot be: the file is sent as another one.
    Refused,
}

impl Shared {
    /// The watcher saw something at `path` go. Windows asks about placeholders, but not about a
    /// new file moved over a document and gone again before it was seen there.
    pub(super) fn note_missing(&self, path: &Path) {
        if self.synced_at(path).is_some() {
            lock(&self.missing).insert(path.to_path_buf(), Instant::now());
        }
    }

    /// The drive itself removed `top`, or what was synced in it: nobody deleted that here, and on
    /// the server it may only have moved.
    pub(super) fn forget_removed(&self, top: &Path) {
        let top = key(top);
        lock(&self.synced).retain(|path, _| !paths::is_at_or_under(path, &top) || Path::new(path).exists());
        self.synced_changed.store(true, Ordering::Relaxed);
    }

    /// Delete the documents that are still gone after a moment, if nothing else tells why.
    fn delete_missing(&self) {
        let renames = self.renames_so_far();
        let is_due = |path: &Path, at: Instant| at.elapsed() >= QUIET && !self.is_renaming(path);
        let gone: Vec<PathBuf> =
            lock(&self.missing).extract_if(|path, at| is_due(path, *at)).map(|(path, _)| path).collect();
        for path in gone {
            let Some((id, version)) = self.synced_at(&path).filter(|_| matches!(path.try_exists(), Ok(false))) else {
                continue;
            };
            let known = {
                let key = key(&path);
                let deleted = lock(&self.deletes).keys().any(|at| paths::is_at_or_under(&key, at));
                deleted || !lock(&self.seen).at(&key).is_empty()
            };
            // A save that was cut off leaves the document under the name of its backup.
            let Some(here) = path.parent().and_then(|dir| local::read(dir).ok()) else { continue };
            let is_backup = here.items.iter().any(|i| i.stamp.as_ref().is_some_and(|s| s.id == id));
            if self.is_renaming(&path) || self.renamed_at_since(&path, renames) {
                // Just now: it is known here by its new name before Windows gives it that.
                lock(&self.missing).insert(path, Instant::now());
            } else if !known && !is_backup {
                log::debug!("[drive] {} is gone, and Windows did not ask about it", path.display());
                self.queue_delete(id, version, path, false);
            }
        }
    }

    /// Have the server follow the files seen here that were renamed, moved or deleted since.
    /// False when it did not answer about one that was in `dir` or is there now: what was
    /// renamed must not be sent as a new file.
    pub(super) fn follow_files(&self, dir: &Path) -> bool {
        self.delete_missing();
        let id = cfapi::file_id(dir).ok();
        let is_elsewhere = |path: &Path| {
            let spots: Vec<_> = self.seen_at(path).into_iter().map(|s| s.at).collect();
            path.parent() != Some(dir) && spots.iter().all(|at| at.as_ref().is_some_and(|at| Some(at.dir) != id))
        };
        let documents: Vec<PathBuf> = lock(&self.seen).paths().cloned().collect();
        let (mut done, mut waiting) = (true, HashSet::new());
        for path in &documents {
            if self.holds_up_a_rename() {
                return false;
            }
            let dir = || self.seen_at(path).iter().filter(|s| s.waits.is_some()).find_map(|s| Some(s.at.as_ref()?.dir));
            // One look at a folder that is not on the server yet does for all in it.
            if !waiting.is_empty() && !path.exists() && dir().is_some_and(|dir| waiting.contains(&dir)) {
                continue;
            }
            match self.follow(path, 0) {
                Followed::Unanswered => done &= is_elsewhere(path),
                Followed::Waits => waiting.extend(dir()),
                Followed::Done | Followed::Ring => {}
            }
        }
        done
    }

    /// Whether a program waits for its rename, to the name of one of the documents.
    fn holds_up_a_rename(&self) -> bool {
        let renames = self.renames_under_way();
        !renames.is_empty() && {
            let seen = lock(&self.seen);
            renames.iter().any(|(_, to)| !seen.at(&key(to)).is_empty())
        }
    }

    /// Where the `files` seen at `path` are; `None` when one cannot be told now, as it is being
    /// deleted or in a program's hands.
    fn whereabouts(&self, path: &Path, files: &[Seen]) -> Option<Vec<Place<PathBuf>>> {
        let now = cfapi::file_id(path).ok();
        let sort = |to: PathBuf| if key(&to) == key(path) { Place::Here } else { Place::At(to) };
        let place = |seen: &Seen| {
            if now == Some(seen.id) {
                return Some(Place::Here);
            }
            let last = seen.at.as_ref().and_then(|spot| spot.path(&self.root));
            let saved_anew =
                || last.clone().filter(|last| self.is_plain(last) && self.is_of(last, &seen.key)).map(sort);
            Some(match cfapi::find_file(&self.root, seen.id).ok()? {
                Some(to) if self.is_backup(path, &to) => Place::Backup,
                // Saved anew where it was moved to.
                Some(to) if last.as_ref().is_some_and(|last| self.is_backup(last, &to)) => {
                    saved_anew().unwrap_or(Place::Backup)
                }
                // Another document that was moved here, over this one, and on.
                Some(_) if self.owner(seen.id).is_some_and(|owner| key(&owner) != seen.key) => Place::Gone,
                Some(to) => sort(to),
                None => saved_anew().unwrap_or(Place::Gone),
            })
        };
        files.iter().map(place).collect()
    }

    /// Whether the file at `path` can be a later save of the document with this `key`, and is no
    /// other one that took its place.
    fn is_of(&self, path: &Path, document: &str) -> bool {
        let owner = cfapi::file_id(path).ok().and_then(|id| self.owner(id)).map(|owner| key(&owner));
        owner.is_none_or(|owner| owner == document || owner == key(path))
    }

    /// Whether the file at `path` is a document from elsewhere that the server is still to follow
    /// there: it must not be saved into the one that had the name.
    pub(super) fn is_from_elsewhere(&self, path: &Path) -> bool {
        let owner = cfapi::file_id(path).ok().and_then(|id| self.owner(id));
        let Some(owner) = owner.filter(|owner| key(owner) != key(path)) else { return false };
        let places = self.whereabouts(&owner, &self.seen_at(&owner));
        places.is_none_or(|places| places.iter().any(|at| matches!(at, Place::At(to) if key(to) == key(path))))
    }

    /// Have the server follow the document that left `path`, as another one is about to come there.
    /// False if it still has it under that name.
    pub(super) fn let_go(&self, path: &Path, until: Instant) -> bool {
        for place in self.whereabouts(path, &self.seen_at(path)).into_iter().flatten() {
            if let Place::At(to) = place {
                self.send_made_folders(to.parent().unwrap_or(&self.root), until);
            }
        }
        if self.went_elsewhere(path) {
            // The rename that asks for it is under way itself.
            self.follow(path, 1);
        }
        !self.went_elsewhere(path)
    }

    /// Whether documents in `dir` are still to be followed there: they are no new files.
    pub(super) fn waits_in(&self, dir: &Path) -> bool {
        let Ok(id) = cfapi::file_id(dir) else { return false };
        let is_there = |s: &&Seen| s.at.as_ref().is_some_and(|at| at.dir == id);
        let there: Vec<Seen> = lock(&self.seen).values().filter(is_there).cloned().collect();
        there.iter().any(|s| {
            let now = dir.join(s.at.as_ref().map_or("", |at| &at.name));
            key(&now) != s.key && self.is_plain(&now) && self.synced_at(&s.path).is_some()
        })
    }

    /// Whether the document at `path` went elsewhere, so what is there now is another one.
    pub(super) fn went_elsewhere(&self, path: &Path) -> bool {
        let places = self.whereabouts(path, &self.seen_at(path));
        places.is_none_or(|places| places.iter().any(|place| matches!(place, Place::At(_))))
    }

    /// Follow the document at `path`, unless another thread just did. The caller has `own`
    /// renames under way.
    fn follow(&self, path: &Path, own: usize) -> Followed {
        let _one = lock(&self.following);
        self.follow_after(&self.seen_at(path), &mut Round { own, behind: Vec::new() })
    }

    /// Follow the document that left `to`, whose name the last one of those `behind` has now.
    fn follow_ahead(&self, to: &Path, round: &mut Round) -> Followed {
        if !self.went_elsewhere(to) {
            return Followed::Done;
        }
        if round.behind.contains(&key(to)) {
            return Followed::Ring;
        }
        match self.follow_after(&self.seen_at(to), round) {
            Followed::Done if self.went_elsewhere(to) => Followed::Unanswered,
            followed => followed,
        }
    }

    /// Follow the document at one path, by the `files` seen there, oldest first.
    fn follow_after(&self, files: &[Seen], round: &mut Round) -> Followed {
        let Some(Seen { path, key, .. }) = files.first() else { return Followed::Done };
        let mut renames = self.renames_under_way();
        // What cannot be told is looked for again on the next pass.
        let Some(places) = self.whereabouts(path, files) else { return Followed::Done };
        renames.extend(self.renames_under_way());
        let forget = |which: &dyn Fn(&Seen, &Place<PathBuf>) -> bool| {
            let mut seen = lock(&self.seen);
            let gone = files.iter().zip(&places).filter(|(file, place)| which(file, place));
            gone.for_each(|(file, _)| seen.remove(file.id, key));
        };
        let was_backup = files.iter().any(|seen| seen.backup);
        match sync_plan::trail(path.exists(), places.clone()) {
            Trail::Stays => {
                forget(&|_, place| *place != Place::Here);
                lock(&self.seen).at_mut(key).iter_mut().for_each(|s| (s.at, s.waits) = (None, None));
            }
            Trail::Backup => {
                lock(&self.seen).at_mut(key).iter_mut().for_each(|s| s.backup = true);
            }
            Trail::Deleted => {
                forget(&|_, _| true);
                if was_backup {
                    // As with a placeholder: the server keeps the document of a backup.
                    self.relist_around(path);
                } else if let Some((id, version)) = self.synced_at(path) {
                    log::debug!("[drive] {} was deleted before it was synced", path.display());
                    self.queue_delete(id, version, path.clone(), false);
                }
            }
            Trail::Moved(to) => {
                // What is there now is another file, and so is what was there after it.
                let went = files.iter().zip(&places).find(|(_, place)| matches!(place, Place::At(_)));
                let since = went.map_or(u64::MAX, |(file, _)| file.since);
                let is_it = |file: &Seen, place: &Place<PathBuf>| *place != Place::Here && file.since <= since;
                forget(&|file, place| !is_it(file, place));
                let spot = Spot::of(&to);
                let moving = files.iter().zip(&places).filter(|(file, place)| is_it(file, place));
                let mut moving: Vec<Seen> = moving.map(|(file, _)| file.clone()).collect();
                let note = |moving: &mut Vec<Seen>, waits: Option<Instant>| {
                    let mut seen = lock(&self.seen);
                    for file in moving {
                        // Should it be saved anew there before the server has followed.
                        (file.at, file.waits) = (spot.clone(), waits);
                        seen.at_mut(key).iter_mut().filter(|s| s.id == file.id).for_each(|s| s.clone_from(file));
                    }
                };
                let waits = files.iter().find_map(|file| file.waits);
                let waited = waits.is_some_and(|at| at.elapsed() >= WAITS_AT_MOST);
                note(&mut moving, waits);
                if round.own == 0 && renames.iter().any(|(old, new)| is_renamed(&to, old, new)) {
                    // Where it goes is not settled before that is over.
                    return Followed::Unanswered;
                }
                if let Some((id, version)) = self.synced_at(path) {
                    // Not in the place of one that only has yet to leave it.
                    round.behind.push(key.clone());
                    let ahead = self.follow_ahead(&to, round);
                    round.behind.pop();
                    let moved = match ahead {
                        Followed::Done => self.move_on_server(path, &to, &id, &moving, round.own),
                        Followed::Waits => Some(Move::Waits),
                        Followed::Unanswered => None,
                        Followed::Ring => {
                            forget(&|_, _| true);
                            return Followed::Ring;
                        }
                    };
                    match moved {
                        None => return Followed::Unanswered,
                        Some(Move::Waits) if (round.own > 0 || path.exists()) && waited => {
                            // What has its name now, or is about to, would wait as long.
                            log::info!("[drive] {} is not on the server; {} stays", to.display(), path.display());
                        }
                        Some(Move::Waits) => {
                            note(&mut moving, waits.or_else(|| Some(Instant::now())));
                            return Followed::Waits;
                        }
                        Some(Move::Refused) => self.queue_delete(id, version, path.clone(), false),
                        // Renamed again, or back, in this moment.
                        Some(Move::Made) if self.went_elsewhere(&to) => return Followed::Unanswered,
                        Some(Move::Made) => {}
                    }
                }
                forget(&|_, _| true);
                // It may be renamed again before it is sent.
                self.see_document(&to);
            }
        }
        Followed::Done
    }

    fn is_backup(&self, from: &Path, to: &Path) -> bool {
        let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        from.parent() == to.parent() && sync_plan::is_save_backup(&name(from), &name(to))
    }

    fn relist_around(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            self.relist(dir);
        }
    }

    /// Rename server file `id` as its file here was. `None` without an answer, or when it has to
    /// be looked at again, as something is being renamed.
    fn move_on_server(&self, from: &Path, to: &Path, id: &str, files: &[Seen], own: usize) -> Option<Move> {
        let (Some(from_rel), Some(to_rel)) = (self.rel(from), self.rel(to)) else { return Some(Move::Refused) };
        let renames = self.renames_so_far();
        let settled = || {
            let is_either = |(old, new): &&(PathBuf, PathBuf)| [from, to].iter().any(|at| is_renamed(at, old, new));
            let under_way = self.renames_under_way().iter().filter(is_either).count();
            (under_way <= own && !self.renamed_otherwise_since(from, to, renames) && to.exists()).then_some(())
        };
        for rel in [&from_rel, &to_rel] {
            self.core.invalidate(&paths::parent(rel)?);
        }
        let (there, target) = (self.core.resolve(&from_rel).ok()?, self.core.resolve(&to_rel).ok()?);
        let is_it = |node: &Node| node.id.as_deref() == Some(id);
        if !there.as_ref().is_some_and(is_it) {
            settled()?;
            if target.as_ref().is_some_and(is_it) {
                // Its folder was renamed here, just after the server had followed it into that.
                self.moved_away(from, to, files);
                return Some(Move::Made);
            }
            // Someone renamed it too: the file here is one of its own.
            self.forget_synced(from, id);
            self.relist_around(from);
            return Some(Move::Made);
        }
        if self.folder(to.parent()?).ok()?.is_none() {
            return Some(Move::Waits);
        }
        // As with a rename that Windows asks about, what was there goes, unless someone changed it.
        let last = self.last_held(to);
        let may_go = |target: &Node| {
            last.as_ref().is_some_and(|(id, version)| {
                target.id.as_ref() == Some(id) && sync_plan::as_synced(target.is_folder, *version, target.version)
            })
        };
        if target.as_ref().is_some_and(|target| !is_it(target) && !may_go(target)) {
            return Some(Move::Refused);
        }
        let replaced = target.and_then(|target| target.id);
        self.note_rename(from, to);
        let renamed = self.core.rename(&from_rel, &to_rel);
        if renamed.is_ok() {
            log::debug!("[drive] {from_rel} was renamed to {to_rel} before it was synced");
            self.moved_away(from, to, files);
            // What was deleted under that name went to the trash for it.
            replaced.into_iter().for_each(|replaced| self.settle_delete(&key(to), &replaced));
        }
        self.note_rename(from, to);
        if renamed.is_err() {
            // Refused, or no answer?
            self.core.backend().current_version(id).ok()?;
            settled()?;
            return Some(Move::Refused);
        }
        if let Some(dir) = to.parent() {
            self.look_into(dir.to_path_buf());
        }
        Some(Move::Made)
    }

    /// As `moved_here`, for a document that new files may have taken the name of since.
    fn moved_away(&self, from: &Path, to: &Path, files: &[Seen]) {
        let last = files.iter().map(|file| file.since).max().unwrap_or(u64::MAX);
        let others: Vec<Seen> = self.seen_at(from).into_iter().filter(|file| file.since > last).collect();
        others.iter().for_each(|file| lock(&self.seen).remove(file.id, &file.key));
        self.moved_here(from, to);
    }
}
