//! New files the server has not taken yet. They are in their folder all the same, so that a
//! program that saved one finds it again, may add to it, and does not take the folder for empty.

use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;

use super::{Core, Node, lock, times};
use crate::paths;

/// One of them, by its note.
pub(super) struct NewFile {
    note: PathBuf,
    path: String,
    size: u64,
    modified: Timestamp,
}

impl Core {
    /// Look the kept saves up again: there is one more or less, or one has another name.
    pub(super) fn kept_changed(&self) {
        *lock(&self.unsaved.new_files) = None;
    }

    fn new_files(&self) -> Arc<Vec<NewFile>> {
        let look_up = || {
            let new = self.notes().into_iter().filter(|(_, note)| note.id.is_none());
            // The last one of a path is the newest.
            let mut found: Vec<_> = new
                .filter_map(|(file, note)| {
                    let data = file.with_extension("data").metadata().ok()?;
                    let modified = times::of(&data).unwrap_or_default();
                    Some(NewFile { path: note.path, size: data.len(), modified, note: file })
                })
                .collect();
            found.reverse();
            Arc::new(found)
        };
        lock(&self.unsaved.new_files).get_or_insert_with(look_up).clone()
    }

    /// Those in a folder, listed beside its server items.
    pub(super) fn new_file_nodes(&self, folder: &str) -> Vec<Node> {
        let new = self.new_files();
        let here = new.iter().filter(|f| paths::parent(&f.path).is_some_and(|p| paths::same_name(&p, folder)));
        here.map(|f| Node { size: f.size, modified: f.modified, ..Node::new(f.path.clone(), None, false) }).collect()
    }

    /// The note of the new file kept at `path`.
    pub(super) fn new_file_at(&self, path: &str) -> Option<PathBuf> {
        self.new_files().iter().find(|f| paths::same_name(&f.path, path)).map(|f| f.note.clone())
    }

    /// Whether anything is kept of a file in a folder.
    pub(super) fn keeps_in(&self, folder: &str) -> bool {
        self.notes().iter().any(|(_, note)| paths::is_at_or_under(&note.path, folder))
    }
}
