//! A two-way table between the numeric file ids FUSE and NFS speak and the
//! drive's paths. Ids stay stable for the life of a mount and follow renames.

use std::collections::HashMap;

use crate::paths::{self, ROOT};

/// The root folder's id in both FUSE and NFS.
pub const ROOT_ID: u64 = 1;

#[derive(Default)]
pub struct IdTable {
    by_path: HashMap<String, u64>,
    paths: HashMap<u64, String>,
    next: u64,
}

impl IdTable {
    /// The id for `path`, handing out a new one the first time a path is seen.
    pub fn id(&mut self, path: &str) -> u64 {
        if path == ROOT {
            return ROOT_ID;
        }
        let key = paths::key(path);
        if let Some(id) = self.by_path.get(&key) {
            self.paths.insert(*id, path.to_string());
            return *id;
        }
        self.next = self.next.max(ROOT_ID) + 1;
        self.by_path.insert(key, self.next);
        self.paths.insert(self.next, path.to_string());
        self.next
    }

    pub fn path(&self, id: u64) -> Option<String> {
        if id == ROOT_ID { Some(ROOT.to_string()) } else { self.paths.get(&id).cloned() }
    }

    /// What is at or under `path` is deleted or replaced: its ids stand for nothing any more,
    /// and what gets the name next has another one.
    pub fn forget(&mut self, path: &str) {
        self.by_path.retain(|_, id| self.paths.get(id).is_none_or(|p| !paths::is_at_or_under(p, path)));
        self.paths.retain(|_, p| !paths::is_at_or_under(p, path));
    }

    /// Item `id` is at `path` from now on, and what is left under its old path is another one.
    pub fn set_aside(&mut self, id: u64, path: &str) {
        self.by_path.retain(|_, of| *of != id);
        self.by_path.insert(paths::key(path), id);
        self.paths.insert(id, path.to_string());
    }

    /// Point everything under `from` at `to` after a rename, which replaced what was there.
    pub fn rename(&mut self, from: &str, to: &str) {
        if !paths::same_name(from, to) {
            self.forget(to);
        }
        let moved: Vec<(u64, String)> = self
            .paths
            .iter()
            .filter(|(_, p)| paths::is_at_or_under(p, from))
            .map(|(i, p)| (*i, paths::moved(p, from, to)))
            .collect();
        for (id, path) in moved {
            self.by_path.retain(|_, v| *v != id);
            self.by_path.insert(paths::key(&path), id);
            self.paths.insert(id, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_and_follow_renames() {
        let mut t = IdTable::default();
        assert_eq!(t.id(ROOT), ROOT_ID);
        let docs = t.id("\\Docs");
        let note = t.id("\\Docs\\note.txt");
        assert_ne!(docs, note);
        // Case-insensitive, like the server's names.
        assert_eq!(t.id("\\docs"), docs);
        t.rename("\\Docs", "\\Papers");
        assert_eq!(t.path(note).as_deref(), Some("\\Papers\\note.txt"));
        assert_eq!(t.id("\\Papers\\note.txt"), note);
        assert_eq!(t.path(999), None);
    }

    /// A program may still have the old one open.
    #[test]
    fn an_id_does_not_pass_to_another_file() {
        let mut t = IdTable::default();
        let (old, new, other) = (t.id("\\a.txt"), t.id("\\b.txt"), t.id("\\a.txt.old"));
        t.rename("\\b.txt", "\\a.txt");
        assert_eq!((t.path(old), t.id("\\a.txt")), (None, new));
        t.forget("\\a.txt");
        assert_ne!(t.id("\\a.txt"), new);
        assert_eq!(t.path(new), None);
        assert_eq!(t.id("\\a.txt.old"), other);
        t.rename("\\a.txt.old", "\\A.txt.old");
        assert_eq!(t.path(other).as_deref(), Some("\\A.txt.old"));
    }
}
