//! When a file was changed. Programs compare it with what they saw after their own save, and
//! take any difference for someone else's. So a save goes up with the time it was written
//! here, and the file shows that until it has another version, whatever the server makes of it.

use std::path::Path;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;

use super::handle::{Handle, LOOKS, io};
use super::{Core, FsResult, lock};

/// As precise as the server keeps it: what a program sees first is what it sees later.
pub(super) fn to_millisecond(at: Timestamp) -> Timestamp {
    Timestamp::from_millisecond(at.as_millisecond()).unwrap_or(at)
}

pub(super) fn now() -> Timestamp {
    to_millisecond(Timestamp::now())
}

pub(crate) fn to_system(at: Timestamp) -> SystemTime {
    let since = Duration::from_millis(at.as_millisecond().unsigned_abs());
    if at < Timestamp::UNIX_EPOCH { SystemTime::UNIX_EPOCH - since } else { SystemTime::UNIX_EPOCH + since }
}

/// When a local file was changed.
pub(super) fn of(meta: &std::fs::Metadata) -> Option<Timestamp> {
    meta.modified().ok().and_then(|at| Timestamp::try_from(at).ok()).map(to_millisecond)
}

/// Date a local file, which has to be open or opened for writing.
pub(super) fn date(file: &Path, at: Timestamp) -> std::io::Result<()> {
    std::fs::File::options().write(true).open(file)?.set_modified(to_system(at))
}

impl Core {
    /// File `id` shows this time for as long as it has this version.
    pub(super) fn keep_time(&self, id: &str, version: i64, at: Timestamp) {
        if version > 0 && !self.is_synced() {
            lock(&self.times).insert(id.to_string(), (version, at));
        }
    }

    /// The time file `id` shows, which the server gives as `at`.
    pub(super) fn shown_time(&self, id: &str, version: i64, at: Timestamp) -> Timestamp {
        let kept = lock(&self.times).get(id).filter(|(of, _)| *of == version).map(|(_, at)| *at);
        kept.unwrap_or_else(|| to_millisecond(at))
    }

    /// Upload `src` as a new file.
    pub(super) fn send_new(&self, parent: Option<&str>, name: &str, src: &Path) -> Result<(String, i64), String> {
        let (id, version) = self.backend.upload(parent, name, src)?;
        self.keep_time_of(&id, version, src);
        Ok((id, version))
    }

    /// Send `src` as the contents of file `id`, checked against `base`.
    pub(super) fn send_over(&self, id: &str, name: &str, src: &Path, base: Option<i64>) -> Result<i64, String> {
        let version = self.backend.replace(id, name, src, base)?;
        self.keep_time_of(id, version, src);
        Ok(version)
    }

    pub(super) fn keep_time_of(&self, id: &str, version: i64, src: &Path) {
        if let Some(at) = src.metadata().ok().as_ref().and_then(of) {
            self.keep_time(id, version, at);
        }
    }

    /// A program dates an open file. What it has not saved yet goes up with that time; the
    /// time of what the server has already is only kept here.
    pub fn set_time(&self, handle: &Handle, at: Timestamp) -> FsResult<()> {
        let at = to_millisecond(at);
        let mut state = handle.hold();
        if let Some(file) = &state.file {
            file.set_modified(to_system(at)).map_err(io)?;
        }
        state.node.modified = at;
        if let Some(id) = &state.node.id {
            self.keep_time(id, state.node.version, at);
        }
        Ok(())
    }

    /// A program dates a file that is not open.
    pub fn set_time_at(&self, path: &str, at: Timestamp) -> FsResult<()> {
        let at = to_millisecond(at);
        for _ in 0..LOOKS {
            let Some(node) = self.resolve(path)?.filter(|node| !node.is_folder) else { return Ok(()) };
            if let Some(id) = &node.id {
                self.keep_time(id, node.version, at);
            } else if self.date_scratch(&node.path, at)? || self.date_empty(&node.path, at) {
                return Ok(());
            } else if let Some(kept) = self.new_file_at(&node.path) {
                let dated = date(&kept.with_extension("data"), at);
                self.kept_changed();
                match dated {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    dated => return dated.map_err(io),
                }
            }
            // Dated on the server, or it has just got there.
            self.invalidate(&crate::paths::parent(path).unwrap_or_else(|| crate::paths::ROOT.into()));
            if node.id.is_some() {
                break;
            }
        }
        Ok(())
    }
}
