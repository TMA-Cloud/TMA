//! Before the system's client has a file renamed over one that is open, it renames the open one
//! away, and deletes that once it is closed, whatever came of the other rename. If that was
//! refused, the open one gets its name back instead.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nfsserve::nfs::nfsstat3;

use super::{Inner, lock};
use crate::paths;

/// The other rename comes right after.
const SOON: Duration = Duration::from_secs(1);

struct Away {
    before: String,
    at: Instant,
    refused: bool,
}

/// The files renamed away, by the path they have now.
#[derive(Default)]
pub(super) struct Aside(Mutex<HashMap<String, Away>>);

impl Aside {
    pub fn note(&self, from: &str, to: &str) {
        if paths::leaf(to).starts_with(".nfs") {
            let mut files = lock(&self.0);
            files.retain(|_, file| file.refused || file.at.elapsed() < SOON);
            files.insert(to.to_string(), Away { before: from.to_string(), at: Instant::now(), refused: false });
        }
    }

    /// Where the file is that was at `path` until just now.
    pub fn of(&self, path: &str) -> Option<String> {
        let files = lock(&self.0);
        let mut just = files.iter().filter(|(_, file)| file.before == path && file.at.elapsed() < SOON);
        just.next().map(|(away, _)| away.clone())
    }

    pub fn refused(&self, away: &str) {
        if let Some(file) = lock(&self.0).get_mut(away) {
            file.refused = true;
        }
    }
}

impl Inner {
    /// Whether the file at `away` was to be replaced, was not, and has its name back now.
    pub(super) fn put_back(&self, away: &str) -> Result<bool, nfsstat3> {
        let before = lock(&self.aside.0).get(away).filter(|file| file.refused).map(|file| file.before.clone());
        let Some(before) = before else { return Ok(false) };
        // It may have been replaced later on.
        let replaced = self.core.resolve(&before)?.is_some();
        if !replaced {
            self.rename_path(away, &before)?;
        }
        lock(&self.aside.0).remove(away);
        Ok(!replaced)
    }
}
