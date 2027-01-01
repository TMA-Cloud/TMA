//! The drive's logic, shared by the FUSE and NFS adapters: resolving paths
//! against short-lived folder listings, staging file contents in local temp
//! files, and the bookkeeping that keeps editors' save patterns working
//! (create-empty-then-write, write-temp-then-rename).

mod arrived;
mod closing;
mod contents;
mod dropped;
mod empties;
mod handle;
mod leases;
mod listing;
mod making;
mod new_files;
mod notes;
mod on_the_way;
mod put_back;
mod rename;
mod save;
mod scratch;
mod seen;
pub(crate) mod times;
mod unsaved;

pub use handle::Handle;
pub use leases::Leases;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::backend::Backend;
use crate::paths::{self, ROOT};

/// Free space reported when the account has no limit (1 PiB), never below 1 GiB.
const SYNTHETIC_CAPACITY: u64 = 1 << 50;
const MIN_FREE: u64 = 1 << 30;
/// The volume size follows the account's quota, asked for at most this often.
const SPACE_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum FsError {
    #[error("not found")]
    NotFound,
    #[error("path not found")]
    PathNotFound,
    #[error("access denied")]
    AccessDenied,
    #[error("directory not empty")]
    NotEmpty,
    #[error("already exists")]
    Exists,
    #[error("the server takes no such name")]
    InvalidName,
    #[error("name too long")]
    NameTooLong,
    #[error("end of file")]
    EndOfFile,
    #[error("{0}")]
    Io(String),
}

pub type FsResult<T> = Result<T, FsError>;

/// A file or folder at a path; `id` is `None` for the root and for files not yet uploaded.
#[derive(Debug, Clone)]
pub struct Node {
    pub id: Option<String>,
    pub name: String,
    pub is_folder: bool,
    pub size: u64,
    pub modified: Timestamp,
    pub accessed: Option<Timestamp>,
    pub path: String,
    /// The server's content version (0 for something only local).
    pub version: i64,
    /// Who else has it open for editing; it is read-only here meanwhile.
    pub editor: Option<String>,
}

/// An adapter that puts a folder's items on disk when asked (see `Core::populate`).
pub trait Populate: Send + Sync {
    /// Make sure the folders down to `dir` (a drive path) hold their items.
    fn populate(&self, dir: &str);
}

pub struct Core {
    backend: Arc<dyn Backend>,
    staging: PathBuf,
    /// Map server names to names Windows accepts (reserved characters to private-use ones).
    windows_names: bool,
    dirs: Mutex<listing::Listings>,
    /// Empty files an app created and has not written yet, by path (see `empties.rs`).
    local_empty: Mutex<HashMap<String, empties::Empty>>,
    /// Scratch files apps keep while saving, by path; never uploaded.
    scratch: Mutex<HashMap<String, scratch::Scratch>>,
    /// What each program has seen of each file here, by path key.
    opened: Mutex<HashMap<String, Vec<seen::Opened>>>,
    /// Each file renamed here, by id.
    renamed: Mutex<HashMap<String, rename::Renamed>>,
    /// The file that was last renamed away from a path here, by id and version.
    away: Mutex<HashMap<String, (String, i64)>>,
    /// The time each file saved, renamed or dated here shows, at which version, by id.
    times: Mutex<HashMap<String, (i64, Timestamp)>>,
    /// Server files an app renamed to a backup name, by path.
    hidden: Mutex<HashMap<String, scratch::Hidden>>,
    path_locks: Vec<Mutex<()>>,
    id_locks: Vec<Mutex<()>>,
    leases: Arc<Leases>,
    pub deny_read: AtomicBool,
    /// Paths TMA Cloud itself opened or copied, readable in save-only mode until they expire.
    readable: Mutex<Vec<(String, Instant)>>,
    /// Bumped whenever every listing is dropped, so adapters can resync.
    generation: AtomicU64,
    /// Set by an adapter that asks the server what changed: a change elsewhere then
    /// only wakes it, instead of dropping every cached listing.
    follows_changes: AtomicBool,
    total: AtomicU64,
    free: AtomicU64,
    space_checked: Mutex<Option<Instant>>,
    populate: Mutex<Option<Weak<dyn Populate>>>,
    /// Who is signed in, once known, and a name for this run until then (see `unsaved.rs`).
    account: OnceLock<String>,
    run: String,
    unsaved: unsaved::Unsaved,
    making: Mutex<making::Making>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_of<'a>(locks: &'a [Mutex<()>], key: &str) -> MutexGuard<'a, ()> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    lock(&locks[(h.finish() as usize) % locks.len()])
}

impl Core {
    pub fn new(backend: Arc<dyn Backend>, staging: PathBuf, windows_names: bool) -> std::io::Result<Self> {
        std::fs::create_dir_all(&staging)?;
        let leases = Leases::new(Arc::clone(&backend));
        let core = Self {
            backend,
            unsaved: unsaved::Unsaved::new(staging.join("unsaved")),
            staging,
            windows_names,
            dirs: Mutex::default(),
            local_empty: Mutex::new(HashMap::new()),
            scratch: Mutex::new(HashMap::new()),
            opened: Mutex::new(HashMap::new()),
            renamed: Mutex::new(HashMap::new()),
            away: Mutex::new(HashMap::new()),
            times: Mutex::new(HashMap::new()),
            hidden: Mutex::new(HashMap::new()),
            path_locks: (0..64).map(|_| Mutex::new(())).collect(),
            id_locks: (0..64).map(|_| Mutex::new(())).collect(),
            leases,
            deny_read: AtomicBool::new(false),
            readable: Mutex::new(Vec::new()),
            generation: AtomicU64::new(0),
            follows_changes: AtomicBool::new(false),
            total: AtomicU64::new(SYNTHETIC_CAPACITY),
            free: AtomicU64::new(SYNTHETIC_CAPACITY),
            space_checked: Mutex::new(None),
            populate: Mutex::new(None),
            making: Mutex::default(),
            account: OnceLock::new(),
            run: format!("run {}", uuid::Uuid::new_v4().simple()),
        };
        core.clean_staging(false);
        Ok(core)
    }

    pub fn backend(&self) -> &dyn Backend {
        self.backend.as_ref()
    }

    pub fn leases(&self) -> &Leases {
        &self.leases
    }

    /// Serializes creates and uploads per path, so two handles cannot both create one file.
    fn path_lock(&self, path: &str) -> MutexGuard<'_, ()> {
        lock_of(&self.path_locks, &paths::key(path))
    }

    /// Serializes saves over a server file with the check that it may go to the trash.
    /// Taken after a path's lock, never before.
    fn id_lock(&self, id: &str) -> MutexGuard<'_, ()> {
        lock_of(&self.id_locks, id)
    }

    /// Let other apps read `path` and what is under it for `time`, even in save-only
    /// mode: the user opened or copied it from TMA Cloud on purpose.
    pub fn allow_read(&self, path: &str, time: Duration) {
        let now = Instant::now();
        let mut readable = lock(&self.readable);
        readable.retain(|(_, until)| *until > now);
        readable.push((paths::normalize(path), now + time));
    }

    /// Whether another app may read `path`: save-only is off, or TMA Cloud opened it.
    pub fn may_read(&self, path: &str) -> bool {
        if !self.deny_read.load(Ordering::Relaxed) {
            return true;
        }
        let now = Instant::now();
        lock(&self.readable).iter().any(|(root, until)| *until > now && paths::is_at_or_under(path, root))
    }

    /// The drive path of an item from its server folder names and name. None if the drive
    /// shows no such name: "..\\.." from a server would lead out of the drive's folder.
    pub fn local_path(&self, folders: &[String], name: &str) -> Option<String> {
        let mut path = ROOT.to_string();
        for part in folders.iter().map(String::as_str).chain(std::iter::once(name)) {
            let part = self.to_local_name(part);
            path = self.check_name(&part).is_ok().then(|| paths::join(&path, &part))?;
        }
        Some(path)
    }

    /// Whether an item here can have this name: anything Windows can hold there, and elsewhere
    /// anything the server takes.
    pub fn check_name(&self, name: &str) -> FsResult<()> {
        if name.encode_utf16().count() > tma_core::names::MAX_ITEM_NAME_LENGTH {
            return Err(FsError::NameTooLong);
        }
        let valid =
            if self.windows_names { paths::is_safe_name(name) } else { tma_core::names::is_valid_item_name(name) };
        if valid { Ok(()) } else { Err(FsError::InvalidName) }
    }

    fn to_local_name(&self, server: &str) -> String {
        if self.windows_names { tma_core::names::server_to_windows(server) } else { server.to_string() }
    }

    pub(crate) fn to_server_name(&self, local: &str) -> String {
        if self.windows_names { tma_core::names::windows_to_server(local) } else { local.to_string() }
    }

    /// Cloud Files never asks the drive to list a folder for the drive's own process,
    /// so the app has the folders it opens or copies from listed this way first.
    /// FUSE and NFS list on demand for every process, so they set nothing.
    pub fn populate(&self, dir: &str) {
        let adapter = lock(&self.populate).as_ref().and_then(Weak::upgrade);
        if let Some(adapter) = adapter {
            adapter.populate(dir);
        }
    }

    pub fn set_populate(&self, adapter: Weak<dyn Populate>) {
        *lock(&self.populate) = Some(adapter);
    }

    pub fn follow_changes(&self) {
        self.follows_changes.store(true, Ordering::Relaxed);
    }

    /// Whether this is Cloud Files, which keeps the time and version of each file itself.
    fn is_synced(&self) -> bool {
        self.follows_changes.load(Ordering::Relaxed)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn forget_subtree(&self, root: &str) {
        // What was renamed away from `root` itself has nothing to do with what was there since.
        let away = lock(&self.hidden).get(&paths::key(root)).map(|hidden| hidden.id.clone());
        lock(&self.opened).retain(|k, openers| {
            openers.retain(|o| {
                !paths::is_at_or_under(k, root) || (paths::same_name(k, root) && Some(&o.id) == away.as_ref())
            });
            !openers.is_empty()
        });
        lock(&self.hidden).retain(|k, _| paths::same_name(k, root) || !paths::is_at_or_under(k, root));
        lock(&self.away).retain(|k, _| !paths::is_at_or_under(k, root));
        lock(&self.scratch).retain(|k, _| !paths::is_at_or_under(k, root));
        lock(&self.local_empty).retain(|k, _| !paths::is_at_or_under(k, root));
        lock(&self.dirs).forget(root);
    }

    /// Only Cloud Files keeps more there, and the FUSE tests look into it.
    #[cfg(all(feature = "mount", any(windows, all(test, target_os = "linux"))))]
    pub(crate) fn staging(&self) -> &std::path::Path {
        &self.staging
    }

    pub(crate) fn new_staging_file(&self) -> PathBuf {
        self.staging.join(format!("{}.tmp", uuid::Uuid::new_v4().simple()))
    }

    /// Remove staging files left by a crash (older than an hour), or all of them, but not
    /// those that were being saved.
    pub fn clean_staging(&self, all: bool) {
        let Ok(entries) = std::fs::read_dir(&self.staging) else { return };
        let cutoff = std::time::SystemTime::now() - Duration::from_secs(3600);
        for entry in entries.flatten() {
            let old = entry.metadata().and_then(|m| m.modified()).map(|m| m < cutoff).unwrap_or(true);
            if (all || old) && !on_the_way::is_noted(&entry.path()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Refresh the volume size from the account's quota.
    fn refresh_space(&self) {
        let Ok(space) = self.backend.space() else { return };
        match space.total {
            Some(total) => {
                self.total.store(total, Ordering::Relaxed);
                self.free.store(total.saturating_sub(space.used), Ordering::Relaxed);
            }
            None => {
                self.total.store(SYNTHETIC_CAPACITY, Ordering::Relaxed);
                self.free.store(SYNTHETIC_CAPACITY.saturating_sub(space.used).max(MIN_FREE), Ordering::Relaxed);
            }
        }
    }

    /// The volume's (total, free) bytes, refreshed when the last check is older than `SPACE_TTL`.
    pub fn space(&self) -> (u64, u64) {
        let due = {
            let mut checked = lock(&self.space_checked);
            let due = checked.is_none_or(|at| at.elapsed() >= SPACE_TTL);
            if due {
                *checked = Some(Instant::now());
            }
            due
        };
        if due {
            self.refresh_space();
        }
        (self.total.load(Ordering::Relaxed), self.free.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
pub(crate) mod tests;
