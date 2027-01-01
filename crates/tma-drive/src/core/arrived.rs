//! New files that got to the server while a program had them open. What it saves then goes into
//! that file, also if the server is out of reach at that moment or the app has to close.

use std::path::Path;

use super::handle::State;
use super::notes::Note;
use super::unsaved::path_now;
use super::{Core, lock};
use crate::paths;

/// More than this many are not remembered.
const MAX_ARRIVED: usize = 4096;

impl Core {
    /// The kept save of `note` is file `id` on the server now.
    pub(super) fn note_arrived(&self, note: &Note, data: &Path, id: &str, version: i64) {
        if note.id.is_some() || self.is_synced() {
            return;
        }
        let _one = lock(&self.unsaved.noting);
        let mut arrived = lock(&self.unsaved.arrived);
        if arrived.len() >= MAX_ARRIVED {
            arrived.clear();
        }
        arrived.insert(paths::key(&path_now(note, data)), (id.to_string(), version));
    }

    /// The file at `path` is a new one, whatever was there before.
    pub(super) fn is_only_here(&self, path: &str) {
        lock(&self.unsaved.arrived).remove(&paths::key(path));
    }

    /// Those at `from` or in it are at `to`, or only the one `of` that id.
    pub(super) fn move_arrived(&self, from: &str, to: &str, of: Option<&str>) {
        let mut arrived = lock(&self.unsaved.arrived);
        let goes = |path: &str, id: &str| paths::is_at_or_under(path, from) && of.is_none_or(|of| of == id);
        let moved: Vec<_> = arrived.extract_if(|path, (id, _)| goes(path, id)).collect();
        arrived.retain(|path, _| !paths::is_at_or_under(path, to));
        arrived.extend(moved.into_iter().map(|(path, file)| (paths::key(&paths::moved(&path, from, to)), file)));
    }

    /// What an open file has of a new one goes over what has arrived of that since.
    pub(super) fn notice_arrival(&self, state: &mut State) {
        if state.node.id.is_none()
            && let Some((id, version)) = self.arrived_at(&state.node.path)
        {
            state.has_arrived(&id, version);
        }
    }

    /// The id and version of the new file that was at `path` when it arrived.
    pub(super) fn arrived_at(&self, path: &str) -> Option<(String, i64)> {
        lock(&self.unsaved.arrived).get(&paths::key(path)).cloned()
    }
}
