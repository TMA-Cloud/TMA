//! The sync loop: uploads what changed in the folder (seen by a watcher) and
//! brings populated folders in line with the server when it reports changes.
//! One thread does both, so an upload and its restamp never race a resync.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::backend::Entry;
use crate::cloud_files::deletes::Pending;
use crate::cloud_files::feed::{Feed, Stale};
use crate::cloud_files::local;
use crate::cloud_files::pins::Pins;
use crate::cloud_files::seen::SeenFiles;
use crate::cloud_files::turns::{Rename, Renames, Sending};
use crate::core::{Core, FsResult, Node};
use crate::paths;
use crate::sync_plan::{self, Fix, Stamp};

/// A folder uploads once nothing in it has changed for this long.
pub(super) const QUIET: Duration = Duration::from_millis(1500);
/// Without an event, the change feed is still asked this often (an event can be lost).
const CHECK_EVERY: Duration = Duration::from_secs(60);
/// Every open folder is re-listed this often anyway, for anything the feed cannot see.
const RESYNC_EVERY: Duration = Duration::from_secs(30 * 60);
/// Events arriving together are answered with one question to the change feed.
const GATHER: Duration = Duration::from_secs(1);
/// Documents locked from here are checked this often for having closed (see `recheck_edits`).
const RECHECK_EDITS: Duration = Duration::from_secs(10);
/// Without a change feed, every open folder is re-listed on events, and at least this often.
const FALLBACK_EVERY: Duration = Duration::from_secs(120);
/// The longest wait before looking again at a folder that cannot finish (see `retry`).
const RETRY_MAX: Duration = Duration::from_secs(30);
/// The last saves are sent until this long after the drive was told to stop, then the last
/// deletes (see `LAST_DELETES`); the app waits 15 seconds for all of it.
const LAST_SAVES: Duration = Duration::from_secs(9);
const _: () = assert!(LAST_SAVES.as_millis() > QUIET.as_millis(), "a folder is sent once it is quiet");
/// What the watcher still has to say about the last save comes within this.
const LAST_EVENTS: Duration = Duration::from_millis(300);

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// When to try something again: later after each failure in a row.
#[derive(Debug, Clone, Copy)]
pub(super) struct Again {
    failures: u32,
    due: Instant,
}

impl Again {
    pub fn after(wait: Duration) -> Self {
        Self { failures: 0, due: Instant::now() + wait }
    }

    pub fn later(self) -> Self {
        let failures = self.failures.saturating_add(1);
        Self { failures, due: Instant::now() + sync_plan::retry_after(failures, QUIET, RETRY_MAX) }
    }

    pub fn is_due(self) -> bool {
        Instant::now() >= self.due
    }

    pub fn hurry(&mut self) {
        self.due = Instant::now();
    }
}

pub struct Shared {
    pub core: Arc<Core>,
    pub root: PathBuf,
    /// Folders with local changes, by when they last changed.
    pub(super) dirty: Mutex<HashMap<PathBuf, Instant>>,
    /// Folders whose upload could not finish, by how many passes in a row.
    retries: Mutex<HashMap<PathBuf, u32>>,
    /// Folders waiting only for apps to let go of files they saved: those files.
    pub(super) waiting: Mutex<HashMap<PathBuf, Vec<PathBuf>>>,
    /// The server file and version each synced path last held, by path key. Apps
    /// save by writing a new file over the placeholder, which loses its stamp; the
    /// new file still saves against the version it replaced.
    pub(super) synced: Mutex<HashMap<String, (String, i64)>>,
    /// Files being sent, by the path key they have now, each with the number it was sent
    /// under: a program may rename one meanwhile.
    pub(super) sending: Mutex<HashMap<String, Sending>>,
    /// Renames under way (see `turns.rs`).
    pub(super) renaming: Mutex<Vec<Rename>>,
    pub(super) sends: AtomicU64,
    /// The times names in `synced` moved; changes only while that is locked.
    pub(super) moves: Mutex<Renames>,
    /// Whether `synced` changed since it was last written down.
    pub(super) synced_changed: AtomicBool,
    /// Files already kept as a conflicted copy, by path key, as they were then:
    /// not sent again until they change, so a failed revert cannot repeat the copy. With the
    /// server file each goes back to.
    pub(super) kept: Mutex<HashMap<String, (local::Snapshot, String)>>,
    /// Files uploaded but not yet marked synced, because the app that saved them
    /// still holds them open (Excel does): by path key, as they were sent.
    pub(super) sent: Mutex<HashMap<String, local::Snapshot>>,
    /// Files that are no placeholders, by the document they were last seen as (see `follow.rs`).
    pub(super) seen: Mutex<SeenFiles>,
    /// Held while the server follows one of them.
    pub(super) following: Mutex<()>,
    /// Documents the watcher saw go, by when.
    pub(super) missing: Mutex<HashMap<PathBuf, Instant>>,
    /// The document that the file renamed to a path key was before its last renames, and when.
    pub(super) came: Mutex<HashMap<String, (PathBuf, Instant)>>,
    /// Server deletes not sent yet, by path key, or by id once their folder's name is another
    /// one's (see `take_name`).
    pub(super) deletes: Mutex<HashMap<String, Pending>>,
    /// What waits for such a delete and is in another folder on the server by now, by id.
    pub(super) hidden: Mutex<HashMap<String, PathBuf>>,
    /// Where the change feed left off.
    pub(super) cursor: Mutex<Option<String>>,
    /// Open (populated) folders by server id; the root is `None`.
    pub(super) open_folders: Mutex<HashMap<Option<String>, PathBuf>>,
    /// Counts the folders the server told of, open here or not: one may be about to be.
    pub(super) told: AtomicU64,
    /// Folders to bring in line with the server again: the last try got no answer.
    pub(super) stale: Mutex<HashMap<PathBuf, Stale>>,
    /// What could not follow the server, by when to try again (see `refusals.rs`).
    pub(super) refused: Mutex<HashMap<PathBuf, Again>>,
    /// Folders that had another name on the server when they were to be listed or sent.
    pub(super) away: Mutex<HashSet<PathBuf>>,
    pub(super) renames: Mutex<Renames>,
    /// The first and last time Windows said it lost changes, since the last look for them.
    pub(super) lost: Mutex<Option<(Instant, Instant)>>,
    /// Folders renamed a moment ago, to look through for what is still to be sent.
    pub(super) renamed: Mutex<HashMap<PathBuf, Instant>>,
    /// The old name, if the last thing the watcher reported was the first half of a rename or move.
    pub(super) renamed_from: Mutex<Option<PathBuf>>,
    pub(super) pins: Pins,
    wake: Condvar,
    /// When the drive was told to stop.
    stop: OnceLock<Instant>,
}

impl Shared {
    pub fn new(core: Arc<Core>, root: PathBuf) -> Self {
        Self {
            core,
            root,
            dirty: Mutex::new(HashMap::new()),
            retries: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
            synced: Mutex::new(HashMap::new()),
            sending: Mutex::new(HashMap::new()),
            renaming: Mutex::new(Vec::new()),
            seen: Mutex::default(),
            following: Mutex::new(()),
            missing: Mutex::new(HashMap::new()),
            came: Mutex::new(HashMap::new()),
            renamed: Mutex::new(HashMap::new()),
            renamed_from: Mutex::new(None),
            pins: Pins::default(),
            sends: AtomicU64::new(0),
            moves: Mutex::default(),
            synced_changed: AtomicBool::new(false),
            kept: Mutex::new(HashMap::new()),
            sent: Mutex::new(HashMap::new()),
            deletes: Mutex::new(HashMap::new()),
            hidden: Mutex::new(HashMap::new()),
            cursor: Mutex::new(None),
            open_folders: Mutex::new(HashMap::new()),
            told: AtomicU64::new(0),
            renames: Mutex::default(),
            stale: Mutex::new(HashMap::new()),
            refused: Mutex::new(HashMap::new()),
            away: Mutex::new(HashSet::new()),
            lost: Mutex::new(None),
            wake: Condvar::new(),
            stop: OnceLock::new(),
        }
    }

    /// The drive path ("\Folder\file") for a local path, if it is in the sync root.
    pub fn rel(&self, path: &Path) -> Option<String> {
        let full = path.to_string_lossy().replace('/', "\\");
        let root = self.root.to_string_lossy().replace('/', "\\");
        let root = root.trim_end_matches('\\');
        if full.len() < root.len() || !full[..root.len()].eq_ignore_ascii_case(root) {
            return None;
        }
        let rest = &full[root.len()..];
        if !rest.is_empty() && !rest.starts_with('\\') {
            return None;
        }
        Some(paths::normalize(if rest.is_empty() { paths::ROOT } else { rest }))
    }

    pub(super) fn is_dirty(&self, dir: &Path) -> bool {
        lock(&self.dirty).contains_key(dir)
    }

    /// Stop, with this much added to `LAST_SAVES`.
    #[cfg(test)]
    pub(super) fn stop_with(&self, more: Duration) {
        let _ = self.stop.set(Instant::now() + more);
    }

    #[cfg(test)]
    pub(super) fn forget_dirty(&self) {
        lock(&self.dirty).clear();
    }

    pub fn changed(&self, dir: PathBuf) {
        if self.rel(&dir).is_none() {
            return;
        }
        lock(&self.retries).remove(&dir);
        lock(&self.waiting).remove(&dir);
        lock(&self.dirty).insert(dir, Instant::now());
        self.wake.notify_one();
    }

    /// Look into a folder on the next pass, unless something in it changed a moment ago.
    pub(super) fn look_into(&self, dir: PathBuf) {
        let past = Instant::now().checked_sub(QUIET).unwrap_or_else(Instant::now);
        lock(&self.dirty).entry(dir).or_insert(past);
    }

    /// Look at a folder again later, waiting longer each pass in a row it cannot finish
    /// (an app still holds a file, or the server failed): every pass lists the folder,
    /// and Excel holds a saved workbook for as long as it shows it.
    fn retry(&self, dir: PathBuf) {
        let attempts = {
            let mut retries = lock(&self.retries);
            let n = retries.entry(dir.clone()).or_insert(0);
            *n = n.saturating_add(1);
            *n
        };
        let wait = sync_plan::retry_after(attempts, QUIET, RETRY_MAX);
        // `take_quiet` waits QUIET after the stored time, so the rest is stored ahead.
        lock(&self.dirty).insert(dir, Instant::now() + wait.saturating_sub(QUIET));
    }

    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    pub(super) fn stopping(&self) -> bool {
        self.stop.get().is_some()
    }

    pub(super) fn stopped_at(&self) -> Option<Instant> {
        self.stop.get().copied()
    }

    /// Whether the drive stops and can send no more saves.
    pub(super) fn out_of_time(&self) -> bool {
        self.stop.get().is_some_and(|at| at.elapsed() >= LAST_SAVES)
    }

    pub fn stop(&self) {
        self.stop.get_or_init(Instant::now);
        self.wake.notify_one();
        self.pins.wake();
    }

    /// The server's folder for `dir`; `Ok(None)` only when the server says it has none, or has
    /// that one under another name now and perhaps another one under this.
    pub(super) fn folder(&self, dir: &Path) -> FsResult<Option<Node>> {
        let Some(rel) = self.rel(dir) else { return Ok(None) };
        let node = self.core.resolve(&rel)?.filter(|n| n.is_folder);
        if rel == paths::ROOT {
            return Ok(node);
        }
        let Some(stamp) = local::stamp(dir) else {
            // Made here, it is the one of its name in the folder that it is in.
            let around = dir.parent().map_or(Ok(None), |parent| self.folder(parent))?;
            return Ok(node.filter(|_| around.is_some()));
        };
        let is_it = |n: &Node| n.id.as_ref() == Some(&stamp.id);
        if node.as_ref().is_none_or(is_it) {
            return Ok(node);
        }
        // Not by a listing from before it was made.
        self.forget_listing(dir.parent().unwrap_or(&self.root));
        Ok(self.core.resolve(&rel)?.filter(|n| n.is_folder && is_it(n)))
    }

    pub(super) fn server(&self, node: &Node) -> Option<Vec<Entry>> {
        match self.core.children(node) {
            Ok(children) => Some(children.iter().filter_map(local::entry).collect()),
            Err(err) => {
                log::warn!("[drive] listing {} failed: {err:?}", node.path);
                None
            }
        }
    }

    /// Bring one populated folder in line with the server; returns its populated subfolders,
    /// or `None` when it could not. Called by `resync_folder`, which has it tried again.
    pub(super) fn bring_in_line(&self, dir: &Path) -> Option<Vec<PathBuf>> {
        if self.is_renaming_in(dir) {
            return None;
        }
        // A folder made here (or left by an earlier sign-in) uploads and is adopted first:
        // a placeholder created inside an ordinary folder can never be downloaded.
        if dir != self.root && !local::is_placeholder(dir) {
            return Some(Vec::new());
        }
        let Some(node) = self.folder(dir).ok()? else {
            self.note_away(dir);
            return Some(Vec::new());
        };
        self.note_folder(node.id.clone(), dir);
        let renames = self.renames_so_far();
        let server = self.server(&node)?;
        let moves = lock(&self.moves).count;
        let Ok(folder) = local::read(dir) else { return (!dir.exists()).then(Vec::new) };
        let absent = self.absent();
        self.note_hidden(dir, &server, &absent);
        let deleted = absent.into_keys().collect();
        let synced = folder.items.iter().filter(|i| !i.is_dir && i.in_sync);
        self.note_unless_moved(dir, synced.filter_map(|i| Some((i.name.as_str(), i.stamp.as_ref()?))), moves)?;
        let mut populated = folder.populated;
        let fixes = sync_plan::resync(&folder.items, &server, &folder.busy, &deleted);
        for fix in &fixes {
            let changed = if let Fix::Remove(name) = fix { vec![name.as_str()] } else { fix.renamed() };
            if self.renamed_in_since(dir, renames)
                || self.is_renaming_in(dir)
                || changed.iter().any(|name| self.is_renaming_under(&dir.join(name)))
            {
                // The listing may be from before the rename, which would be undone here.
                return None;
            }
            // With its old contents under the new name, a file could pass for an edited one.
            if fix.renamed().iter().any(|name| self.is_refused(&dir.join(name))) {
                continue;
            }
            log::debug!("[drive] resync {}: {fix:?}", dir.display());
            let outcome = match fix {
                // Marked like the folder it is in, and the watcher does not hear of it.
                Fix::Create(entry) => {
                    let path = dir.join(&entry.name);
                    if entry.is_folder {
                        self.take_name(&path);
                    }
                    local::create(dir, entry).inspect(|()| self.note_pin(&path))
                }
                Fix::Update { name, entry } => local::refresh(&dir.join(name), entry),
                Fix::Rename { from, entry } => self.rename_here(dir, from, entry),
                Fix::Swap(ring) => self.swap_here(dir, ring),
                Fix::Remove(name) => {
                    let path = dir.join(name);
                    let all = local::remove_synced(&path);
                    self.forget_removed(&path);
                    if !all && path.is_dir() {
                        // Something made here is inside: keep the folder and upload it afresh.
                        let _ = local::unstamp(&path);
                        self.changed(path);
                    } else if !all {
                        self.note_refused(path);
                    }
                    Ok(())
                }
            };
            match (&outcome, fix) {
                (Err(err), _) => {
                    log::debug!("[drive] {fix:?} in {}: {err}", dir.display());
                    if let Fix::Update { name, .. } = fix {
                        self.note_refused(dir.join(name));
                    }
                }
                (Ok(()), Fix::Create(entry)) if !entry.is_folder => {
                    self.note_synced(&dir.join(&entry.name), &Stamp::of(entry));
                }
                (Ok(()), Fix::Update { name, entry }) => self.note_synced(&dir.join(name), &Stamp::of(entry)),
                (Ok(()), _) => super::refusals::rename_in(&mut populated, dir, fix),
            }
        }
        for name in sync_plan::in_the_way(&folder.items, &server, &fixes) {
            self.note_refused(dir.join(name));
        }
        self.welcome_back(dir, &folder.items, &server);
        self.mark_editors(dir, &folder.items, &server);
        Some(populated)
    }

    fn take_quiet(&self) -> Vec<PathBuf> {
        let mut dirty = lock(&self.dirty);
        let ready: Vec<PathBuf> =
            dirty.iter().filter(|(_, at)| at.elapsed() >= QUIET).map(|(p, _)| p.clone()).collect();
        for dir in &ready {
            dirty.remove(dir);
        }
        ready
    }

    pub fn run(self: Arc<Self>) {
        self.scan_all();
        let mut generation = self.core.generation();
        let mut last_full: Option<Instant> = None;
        let mut last_check = Instant::now();
        let mut pending = false;
        let mut has_feed = true;
        let mut last_recheck = Instant::now();
        while !self.stopping() {
            {
                let dirty = lock(&self.dirty);
                let _ = self.wake.wait_timeout(dirty, Duration::from_millis(500));
            }
            if self.stopping() {
                break;
            }
            self.store_synced();
            self.run_deletes();
            self.find_lost();
            self.find_renamed(QUIET);
            for dir in self.take_quiet() {
                if self.stopping() {
                    self.look_into(dir);
                } else if !self.send_folder(&dir) {
                    self.retry(dir);
                }
            }
            if last_recheck.elapsed() >= RECHECK_EDITS {
                last_recheck = Instant::now();
                self.recheck_edits();
                self.retry_refused();
            }
            self.show_hidden();
            self.relist_stale();
            let now = self.core.generation();
            pending |= now != generation;
            generation = now;
            if last_full.is_none_or(|t| t.elapsed() >= RESYNC_EVERY) {
                (last_full, last_check, pending) = (Some(Instant::now()), Instant::now(), false);
                self.full_resync();
            } else if !has_feed {
                if pending || last_check.elapsed() >= FALLBACK_EVERY {
                    (last_check, pending) = (Instant::now(), false);
                    self.resync_all();
                }
            } else if (pending && last_check.elapsed() >= GATHER) || last_check.elapsed() >= CHECK_EVERY {
                (last_check, pending) = (Instant::now(), false);
                match self.catch_up() {
                    Feed::Done | Feed::Failed => {}
                    Feed::Full => {
                        last_full = Some(Instant::now());
                        self.full_resync();
                    }
                    Feed::Unavailable => {
                        has_feed = false;
                        self.resync_all();
                    }
                }
            }
        }
        self.finish_saves();
        // Now, as the app may not wait for the rest.
        self.store_synced();
        self.finish_deletes();
        self.store_synced();
    }

    /// Upload what changed in a folder. Returns false to look at it again later.
    fn send_folder(&self, dir: &Path) -> bool {
        if self.still_held(dir) {
            return false;
        }
        let done = self.upload_folder(dir);
        // A document closed with its last save not yet up keeps its lock until it is.
        self.settle_edits(dir, done);
        if done {
            lock(&self.retries).remove(dir);
        }
        done
    }

    /// Send the saves still waiting as the drive stops, each folder once it is quiet. What
    /// does not make it stays unsynced here and is sent at the next start.
    pub(super) fn finish_saves(&self) {
        let started = Instant::now();
        // One more try for what failed before, without the longer wait.
        let past = started.checked_sub(QUIET).unwrap_or(started);
        lock(&self.dirty).values_mut().filter(|at| **at > started).for_each(|at| *at = past);
        while !self.out_of_time() {
            self.find_renamed(Duration::ZERO);
            for dir in self.take_quiet() {
                if self.out_of_time() {
                    return;
                }
                self.send_folder(&dir);
            }
            if lock(&self.dirty).is_empty() && started.elapsed() >= LAST_EVENTS {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
