//! The files programs have open, by the number the kernel knows each by.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use fuser::Errno;

use crate::core::{Handle, Node};
use crate::paths;

struct Open {
    handle: Arc<Handle>,
    ino: u64,
    /// The process that opened it.
    opener: u32,
    /// Closed by its programs, and still being saved.
    closing: bool,
}

#[derive(Default)]
struct Table {
    open: HashMap<u64, Open>,
    last: u64,
    /// The drive is closing: nothing more is opened.
    shut: bool,
}

/// One that was deleted or replaced has no path any more.
fn is_under(handle: &Handle, path: &str) -> bool {
    !handle.is_deleted() && paths::is_at_or_under(&handle.node().path, path)
}

#[derive(Default)]
pub(super) struct Files {
    table: Mutex<Table>,
    /// Notified whenever a file has finished closing.
    closed: Condvar,
}

impl Files {
    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn add(&self, handle: Arc<Handle>, ino: u64, opener: u32) -> Result<u64, Errno> {
        let mut table = self.table();
        if table.shut {
            return Err(Errno::EIO);
        }
        table.last += 1;
        let fh = table.last;
        table.open.insert(fh, Open { handle, ino, opener, closing: false });
        Ok(fh)
    }

    pub fn get(&self, fh: u64) -> Result<Arc<Handle>, Errno> {
        self.table().open.get(&fh).map(|o| o.handle.clone()).ok_or(Errno::EBADF)
    }

    /// An open file, and the program that opened it.
    pub fn used(&self, fh: u64) -> Result<(Arc<Handle>, u32), Errno> {
        self.table().open.get(&fh).map(|o| (o.handle.clone(), o.opener)).ok_or(Errno::EBADF)
    }

    /// An open file by the number of its file: all there is of one that was deleted or replaced.
    pub fn by_ino(&self, ino: u64) -> Option<Arc<Handle>> {
        self.table().open.values().find(|o| o.ino == ino).map(|o| o.handle.clone())
    }

    pub fn is_opener(&self, fh: u64, process: u32) -> bool {
        self.table().open.get(&fh).is_none_or(|o| o.opener == process)
    }

    /// Note that programs are done with `fh`. The file to save now, unless another number
    /// still stands for the same one; `closed` is to follow.
    pub fn closing(&self, fh: u64) -> Option<Arc<Handle>> {
        let mut table = self.table();
        let handle = table.open.get(&fh)?.handle.clone();
        if table.open.iter().any(|(other, o)| *other != fh && Arc::ptr_eq(&o.handle, &handle)) {
            table.open.remove(&fh);
            return None;
        }
        table.open.get_mut(&fh)?.closing = true;
        Some(handle)
    }

    pub fn closed(&self, fh: u64) {
        self.table().open.remove(&fh);
        self.closed.notify_all();
    }

    /// Wait for what programs closed at or under `path` before: they expect to find it saved.
    pub fn settled(&self, path: &str) {
        let mut table = self.table();
        while table.open.values().any(|o| o.closing && is_under(&o.handle, path)) {
            table = self.closed.wait(table).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The open files at or under `path`, each once, the one opened last first.
    pub fn under(&self, path: &str) -> Vec<Arc<Handle>> {
        let table = self.table();
        let mut found: Vec<_> = table.open.iter().filter(|(_, o)| is_under(&o.handle, path)).collect();
        found.sort_by_key(|(fh, _)| std::cmp::Reverse(**fh));
        let mut handles: Vec<Arc<Handle>> = Vec::new();
        for (_, open) in found {
            if !handles.iter().any(|h| Arc::ptr_eq(h, &open.handle)) {
                handles.push(open.handle.clone());
            }
        }
        handles
    }

    /// The open files at `path` itself.
    pub fn at(&self, path: &str) -> impl Iterator<Item = Arc<Handle>> {
        self.under(path).into_iter().filter(move |h| paths::same_name(&h.node().path, path))
    }

    /// The open file at `path` that holds what the server does not have yet: a new one, or
    /// one with unsaved changes. It answers for itself, as the listing does not know it.
    pub fn unsaved_at(&self, path: &str) -> Option<Arc<Handle>> {
        self.at(path).find(|h| h.is_unsaved())
    }

    /// The unsaved files in folder `dir`.
    pub fn unsaved_in(&self, dir: &str) -> Vec<Node> {
        let in_dir = |node: &Node| paths::parent(&node.path).is_some_and(|p| paths::same_name(&p, dir));
        self.under(dir).iter().filter(|h| h.is_unsaved()).map(|h| h.node()).filter(in_dir).collect()
    }

    /// Open nothing more; all that is still open.
    pub fn shut(&self) -> Vec<Arc<Handle>> {
        let mut table = self.table();
        table.shut = true;
        table.open.values().map(|o| o.handle.clone()).collect()
    }
}
