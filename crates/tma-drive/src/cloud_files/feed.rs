//! Following the server's change feed: after an event, or a minute without one,
//! ask which folders changed and re-list only those this computer has open,
//! instead of every open folder. Re-listing all of them after each event made
//! a busy account's desktop apps send thousands of listings a minute.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::cfapi::{self, Refusal};
use super::local;
use super::worker::{Again, Shared};
use crate::backend::{Entry, NO_FEED};
use crate::core::{FsError, Populate};

/// How soon a listing is looked at again that ended without a word, as its folder was renamed.
const LISTED_WITHIN: Duration = Duration::from_secs(30);

/// A folder to be brought in line with the server.
#[derive(Debug, Clone, Copy)]
pub(super) struct Stale {
    again: Again,
    /// Also the open folders in it: a pass that failed here did not get to them.
    below: bool,
}

impl Stale {
    fn now(below: bool) -> Self {
        Self { again: Again::after(Duration::ZERO), below }
    }

    pub fn hurry(&mut self) {
        self.again.hurry();
    }
}

/// What catching up found.
pub(super) enum Feed {
    /// Done: the changed folders open here were re-listed.
    Done,
    /// The server wants a full resync (no cursor yet, or too much changed).
    Full,
    /// The server keeps no feed; resync everything, as before it did.
    Unavailable,
    /// The server could not be asked; try again at the next check.
    Failed,
}

impl Shared {
    /// The server's id of the folder at drive path `rel`, and what is in it. If that is not the
    /// folder `id` it was, this one waits for its new name.
    pub(super) fn listing(&self, rel: &str, id: Option<&str>) -> Result<(Option<String>, Vec<Entry>), Refusal> {
        let failed = |what: &str, err: FsError| {
            log::warn!("[drive] {what} {rel}: {err}");
            Refusal::Unsuccessful
        };
        let folder = self.core.resolve(rel).map_err(|e| failed("resolve", e))?;
        let folder =
            folder.filter(|n| n.is_folder && (id.is_none() || n.id.as_deref() == id)).ok_or(Refusal::InvalidRequest)?;
        let children = self.core.children(&folder).map_err(|e| failed("listing", e))?;
        Ok((folder.id, children.iter().filter_map(local::entry).collect()))
    }

    /// Remember which open folder has which server id, so a change names it.
    pub(super) fn note_folder(&self, id: Option<String>, dir: &Path) {
        super::worker::lock(&self.open_folders).insert(id, dir.to_path_buf());
    }

    /// Folder `dir` was listed for the first time, asked for when `told` was this. A change the
    /// server told of since then may be in it, and passed for one of a folder not open here.
    pub(super) fn note_first_listing(&self, id: Option<String>, dir: &Path, told: u64) {
        self.note_folder(id, dir);
        if self.told.load(Ordering::Relaxed) != told {
            self.relist(dir);
        }
    }

    /// The open folders in `dir` if that was brought in line with the server; if not, it is
    /// tried again.
    pub(super) fn note_resync(&self, dir: &Path, populated: Option<&[PathBuf]>) {
        let mut stale = super::worker::lock(&self.stale);
        if let Some(populated) = populated {
            // Renamed meanwhile, it waits under its new name.
            if stale.remove(dir).is_some_and(|stale| stale.below) {
                for path in populated {
                    stale.entry(path.clone()).or_insert(Stale::now(true)).below = true;
                }
            }
        } else if stale.contains_key(dir) || dir.exists() {
            // Also one that is gone by now: until it is known to be, it must not be next each time.
            let stale = stale.entry(dir.to_path_buf()).or_insert(Stale::now(true));
            stale.again = stale.again.later();
        }
    }

    /// Bring the populated folder `dir` in line with the server. False when it could not, which is
    /// tried again (see `relist_stale`).
    pub fn resync_folder(&self, dir: &Path) -> bool {
        let renames = self.renames_so_far();
        let waits = Stale { again: Again::after(LISTED_WITHIN), below: false };
        super::worker::lock(&self.stale).entry(dir.to_path_buf()).or_insert(waits);
        let populated = self.bring_in_line(dir);
        // After a rename here, the folders in it may have other names than it found.
        let populated = populated.filter(|below| below.is_empty() || !self.renamed_in_since(dir, renames));
        if populated.is_none() {
            log::debug!("[drive] {} is not up to date; trying again later", dir.display());
        }
        self.note_resync(dir, populated.as_deref());
        populated.is_some()
    }

    /// Bring `dir` in line with the server on the next pass.
    pub(super) fn relist(&self, dir: &Path) {
        super::worker::lock(&self.stale).entry(dir.to_path_buf()).or_insert(Stale::now(false));
        self.wake();
    }

    /// As `relist`, with the open folders below it.
    pub(super) fn relist_tree(&self, top: &Path) {
        let mut stale = super::worker::lock(&self.stale);
        let stale = stale.entry(top.to_path_buf()).or_insert(Stale::now(true));
        stale.below = true;
        stale.hurry();
        self.wake();
    }

    /// Folders the server gave no answer about are asked again one by one, waiting longer
    /// each time, so one that keeps failing neither goes stale nor holds up the others.
    pub(super) fn relist_stale(&self) {
        let next = || {
            let stale = super::worker::lock(&self.stale);
            // Those next to each other in turn, as the listing of the folder around them is kept for a moment.
            stale.iter().filter(|(_, stale)| stale.again.is_due()).map(|(dir, _)| dir).min().cloned()
        };
        while let Some(dir) = next().filter(|_| !self.stopping()) {
            // What changed before the change feed was asked must not be missed for a listing
            // from before that.
            self.forget_listing(&dir);
            self.resync_folder(&dir);
        }
    }

    /// Bring all open folders in line with the server. What is still to be listed is in `stale`,
    /// where a rename here finds it.
    pub(super) fn resync_all(&self) {
        self.told.fetch_add(1, Ordering::Relaxed);
        self.relist_tree(&self.root);
        self.relist_stale();
    }

    /// Re-list every open folder, taking a cursor first so a change made during
    /// the pass is still reported after it.
    pub(super) fn full_resync(&self) {
        let cursor = self.core.backend().changes(None).ok().map(|c| c.cursor);
        *super::worker::lock(&self.cursor) = cursor;
        self.resync_all();
    }

    pub(super) fn catch_up(&self) -> Feed {
        self.follow_feed().unwrap_or(Feed::Failed)
    }

    /// List folder `id` again if it is open here. False when the server has none of that name,
    /// and `None` when the drive stops.
    fn relist_changed(&self, id: &Option<String>, forget: bool) -> Option<bool> {
        if self.stopping() {
            return None;
        }
        // Counted first, for one that is listed for the first time now (see `note_first_listing`).
        self.told.fetch_add(1, Ordering::Relaxed);
        let Some(dir) = super::worker::lock(&self.open_folders).get(id).cloned() else { return Some(true) };
        if let Some(rel) = self.rel(&dir) {
            self.core.invalidate(&rel);
        }
        if matches!(self.folder(&dir), Ok(None)) {
            if forget {
                // Moved or deleted: its parent's resync takes care of it.
                super::worker::lock(&self.open_folders).retain(|_, d| d != &dir);
                self.note_away(&dir);
            }
            return Some(false);
        }
        self.resync_folder(&dir);
        Some(true)
    }

    /// `None` when the drive stops.
    fn follow_feed(&self) -> Option<Feed> {
        let cursor = super::worker::lock(&self.cursor).clone();
        let Some(cursor) = cursor else { return Some(Feed::Full) };
        let changes = match self.core.backend().changes(Some(&cursor)) {
            Ok(changes) => changes,
            Err(err) if err == NO_FEED => return Some(Feed::Unavailable),
            Err(err) => {
                log::debug!("[drive] could not ask what changed: {err}");
                return Some(Feed::Failed);
            }
        };
        if changes.reset {
            return Some(Feed::Full);
        }
        // One renamed too has its new name here only once the folder around it was listed.
        let mut gone = Vec::new();
        for id in &changes.folders {
            if !self.relist_changed(id, false)? {
                gone.push(id);
            }
        }
        for id in gone {
            self.relist_changed(id, true)?;
        }
        // Also when a folder failed: that one is remembered as stale.
        *super::worker::lock(&self.cursor) = Some(changes.cursor);
        Some(Feed::Done)
    }
}

impl Populate for Shared {
    fn populate(&self, dir: &str) {
        let mut path = self.root.clone();
        for part in dir.split('\\').filter(|p| !p.is_empty()) {
            path.push(part);
            // A folder not on disk yet is created by its parent's listing; one made here is plain.
            if !path.is_dir() || !local::is_placeholder(&path) || cfapi::is_populated(&path) {
                continue;
            }
            if !self.resync_folder(&path) {
                // Windows asks again when it is opened, instead of showing it empty.
                continue;
            }
            // Windows need not ask for it any more (it would not ask on our behalf anyway).
            if let Err(err) = local::mark_listed(&path) {
                log::debug!("[drive] {} stays unlisted: {err}", path.display());
            }
        }
    }
}
