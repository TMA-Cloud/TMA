//! What could not follow the server because a program here has it open: tried again once that
//! may work, and with growing pauses, as such a program may run for hours.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use super::saves::key;
use super::turns::concerns;
use super::worker::{Again, Shared, lock};
use super::{cfapi, local};
use crate::backend::Entry;
use crate::paths;
use crate::sync_plan::{Fix, Local};

/// Folders in `dir` that got other names by `fix` are listed under those.
pub(super) fn rename_in(folders: &mut [PathBuf], dir: &Path, fix: &Fix) {
    let is_now = |path: &Path| match fix {
        Fix::Rename { from, entry } => (path == dir.join(from)).then(|| dir.join(&entry.name)),
        Fix::Swap(ring) => ring.iter().find(|(from, _)| path == dir.join(from)).map(|(_, entry)| dir.join(&entry.name)),
        _ => None,
    };
    for path in folders {
        if let Some(now) = is_now(path) {
            *path = now;
        }
    }
}

/// What is `noted` by paths at or under `from` is found under `to` from now on.
pub(super) fn carry<V>(noted: &Mutex<HashMap<PathBuf, V>>, from: &Path, to: &Path, each: impl Fn(&mut V)) {
    let mut noted = lock(noted);
    let old = from.to_string_lossy();
    let moved: Vec<_> = noted.extract_if(|path, _| paths::is_at_or_under(&path.to_string_lossy(), &old)).collect();
    for (path, mut value) in moved {
        each(&mut value);
        noted.insert(paths::moved_path(&path, from, to), value);
    }
}

impl Shared {
    /// Windows let nothing be done with this file or folder. A file is free as soon as it can be
    /// opened alone. Of a folder nothing tells when the programs are done in it.
    pub(super) fn note_refused(&self, path: PathBuf) {
        let is_open = !path.is_dir() && !local::replaceable(&path);
        let mut refused = lock(&self.refused);
        let again = refused.entry(path).or_insert(Again::after(Duration::ZERO));
        *again = if is_open { Again::after(Duration::ZERO) } else { again.later() };
    }

    /// Whether it is too early to try again. Each try to rename a folder has Windows report a change.
    pub(super) fn is_refused(&self, path: &Path) -> bool {
        let again = lock(&self.refused).get(path).copied();
        again.is_some_and(|again| !again.is_due() || !path.is_dir() && !local::replaceable(path))
    }

    /// They are found under their new names from now on, as is what waits to be listed.
    pub(super) fn move_refused(&self, from: &Path, to: &Path) {
        carry(&self.refused, from, to, |_| ());
        carry(&self.stale, from, to, |stale| stale.hurry());
        // What is renamed is not missing, and is about to be where it goes.
        lock(&self.missing).retain(|path, _| key(path) != key(from) && !concerns(path, to));
        carry(&self.missing, from, to, |_| ());
        self.pins.renamed(from, to);
        let is_in = |path: &Path| paths::is_at_or_under(&path.to_string_lossy(), &from.to_string_lossy());
        let away: Vec<PathBuf> = lock(&self.away).extract_if(|path| is_in(path)).collect();
        for path in away {
            self.relist_tree(&paths::moved_path(&path, from, to));
        }
    }

    /// Have those follow the server that can by now, listing only the folders they are in.
    pub(super) fn retry_refused(&self) {
        let all: Vec<PathBuf> = lock(&self.refused).keys().cloned().collect();
        let due: Vec<PathBuf> = all.into_iter().filter(|path| !self.is_refused(path)).collect();
        for dir in due.iter().filter_map(|path| path.parent()).collect::<HashSet<_>>() {
            self.rel(dir).iter().for_each(|rel| self.core.invalidate(rel));
            self.resync_folder(dir);
        }
        for path in due.iter().filter(|path| !self.is_refused(path)) {
            lock(&self.refused).remove(path);
            if cfapi::is_populated(path) {
                // The server went back to this name: what changed in it meanwhile was not looked at.
                self.relist_tree(path);
                self.look_through(path);
            }
        }
    }

    /// The server has the folder `dir` under another name, so what changed in it was not looked at.
    pub(super) fn note_away(&self, dir: &Path) {
        let mut away = lock(&self.away);
        away.retain(|path| path.is_dir());
        if local::stamp(dir).is_some() {
            away.insert(dir.to_path_buf());
        }
    }

    /// Look at the folders at or below those in `dir` that have their names on the server again. One
    /// that was renamed here is looked through by `moved_here`.
    pub(super) fn welcome_back(&self, dir: &Path, here: &[Local], server: &[Entry]) {
        let is_back = |path: &Path| {
            let item = here.iter().find(|item| dir.join(&item.name) == path);
            let id = item.and_then(|item| item.stamp.as_ref()).map(|stamp| &stamp.id);
            server.iter().any(|e| Some(&e.id) == id && Some(e.name.as_str()) == item.map(|item| item.name.as_str()))
        };
        let child = |path: &Path| Some(dir.join(path.strip_prefix(dir).ok()?.components().next()?));
        let back: Vec<PathBuf> =
            lock(&self.away).extract_if(|path| child(path).is_some_and(|top| is_back(&top))).collect();
        for path in back {
            self.relist_tree(&path);
            self.look_through(&path);
        }
    }

    /// Give an item in `dir` the name that `entry` has on the server.
    pub(super) fn rename_here(&self, dir: &Path, from: &str, entry: &Entry) -> std::io::Result<()> {
        let (from, to) = (dir.join(from), dir.join(&entry.name));
        let is_taken = |to: &Path| !paths::same_name(&from.to_string_lossy(), &to.to_string_lossy()) && to.exists();
        self.move_here(&from, &to).inspect_err(|_| {
            // What has the name has to go first.
            self.note_refused(if is_taken(&to) { to.clone() } else { from.clone() });
        })
    }

    fn move_here(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        local::rename(from, to)?;
        if to.is_dir() && !paths::same_name(&from.to_string_lossy(), &to.to_string_lossy()) {
            self.take_name(to);
        }
        self.moved_here(from, to);
        Ok(())
    }

    /// Give each item in `dir` the name of the next one, and the last one that of the first: all
    /// or none, as the first has to make room under a name that nobody gave it.
    pub(super) fn swap_here(&self, dir: &Path, ring: &[(String, Entry)]) -> std::io::Result<()> {
        let Some((first, entry)) = ring.first() else { return Ok(()) };
        let free = |n: &u32| !dir.join(format!("{first}.moving{n}")).exists();
        let aside = dir.join(format!("{first}.moving{}", (1..).find(free).unwrap_or(1)));
        let mut steps = vec![(dir.join(first), aside.clone())];
        steps.extend(ring[1..].iter().rev().map(|(from, entry)| (dir.join(from), dir.join(&entry.name))));
        steps.push((aside, dir.join(&entry.name)));
        for (done, (from, to)) in steps.iter().enumerate() {
            let Err(err) = self.move_here(from, to) else { continue };
            for (from, to) in steps[..done].iter().rev() {
                if let Err(err) = self.move_here(to, from) {
                    // Known by its id, it gets its name at the next look.
                    log::warn!("[drive] {} is not back at {} yet: {err}", to.display(), from.display());
                }
            }
            // Windows tells of every folder that it changed.
            let folders = ring.iter().map(|(name, _)| dir.join(name)).filter(|path| path.is_dir());
            folders.chain((!from.is_dir()).then(|| from.clone())).for_each(|path| self.note_refused(path));
            return Err(err);
        }
        // A listing by one of these names was one of the other folder.
        ring.iter()
            .map(|(_, entry)| dir.join(&entry.name))
            .filter(|p| cfapi::is_populated(p))
            .for_each(|p| self.relist_tree(&p));
        Ok(())
    }
}
