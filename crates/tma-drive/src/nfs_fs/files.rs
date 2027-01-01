//! The files in use. NFS has no open or close: a file is opened by the first request that
//! needs it, stays open while requests keep coming, and is saved and closed once they stop.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::core::Handle;

/// A written file uploads once no write has arrived for this long.
const WRITE_IDLE: Duration = Duration::from_secs(2);
/// A file only read keeps its downloaded copy this long after the last read.
const READ_IDLE: Duration = Duration::from_secs(30);

struct Open {
    handle: Arc<Handle>,
    last: Instant,
    written: bool,
    /// Requests that are using it now.
    users: usize,
    /// It is being saved. Requests may use it, and what they write is for the next time.
    saving: bool,
    /// It is being closed, deleted or replaced: new requests wait for what comes of that.
    taken: bool,
}

impl Open {
    fn is_free(&self) -> bool {
        self.users == 0 && !self.saving && !self.taken
    }
}

type Table = HashMap<u64, Open>;

#[derive(Default)]
pub(super) struct Files {
    open: Mutex<Table>,
    /// Notified whenever one is no longer used, saved or taken.
    free: Condvar,
}

/// A file a request uses, which nothing closes meanwhile.
pub(super) struct Using<'a> {
    files: &'a Files,
    id: u64,
    handle: Arc<Handle>,
}

impl std::ops::Deref for Using<'_> {
    type Target = Handle;
    fn deref(&self) -> &Handle {
        &self.handle
    }
}

impl Drop for Using<'_> {
    fn drop(&mut self) {
        self.files.change(self.id, |open| {
            open.users -= 1;
            open.last = Instant::now();
        });
    }
}

/// A file no request uses, and none can until this is dropped: then it is open as before,
/// unless it is `gone`.
pub(super) struct Taken<'a> {
    files: &'a Files,
    pub id: u64,
    pub handle: Arc<Handle>,
}

impl Taken<'_> {
    pub fn gone(self) {
        self.files.table().remove(&self.id);
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        self.files.change(self.id, |open| open.taken = false);
    }
}

/// A file that has gone quiet and is to be saved and closed.
pub(super) struct Due {
    pub id: u64,
    pub handle: Arc<Handle>,
    last: Instant,
}

impl Files {
    fn table(&self) -> MutexGuard<'_, Table> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change(&self, id: u64, change: impl FnOnce(&mut Open)) {
        if let Some(open) = self.table().get_mut(&id) {
            change(open);
        }
        self.free.notify_all();
    }

    /// The table, once file `id` is not `busy`, if it is open at all.
    fn when_not(&self, id: u64, busy: impl Fn(&Open) -> bool) -> MutexGuard<'_, Table> {
        let mut table = self.table();
        while table.get(&id).is_some_and(&busy) {
            table = self.free.wait(table).unwrap_or_else(|e| e.into_inner());
        }
        table
    }

    /// An open file, to look at.
    pub fn get(&self, id: u64) -> Option<Arc<Handle>> {
        self.table().get(&id).map(|open| open.handle.clone())
    }

    pub fn all(&self) -> Vec<Arc<Handle>> {
        self.table().values().map(|open| open.handle.clone()).collect()
    }

    fn using(&self, table: &mut Table, id: u64, written: bool) -> Option<Using<'_>> {
        let open = table.get_mut(&id)?;
        open.users += 1;
        open.written |= written;
        Some(Using { files: self, id, handle: open.handle.clone() })
    }

    /// Use a file that is open.
    pub fn use_open(&self, id: u64, written: bool) -> Option<Using<'_>> {
        self.using(&mut self.when_not(id, |open| open.taken), id, written)
    }

    /// Use a file, which `handle` is opened for unless another request was faster.
    pub fn use_new(&self, id: u64, handle: Arc<Handle>, written: bool) -> Option<Using<'_>> {
        let mut table = self.when_not(id, |open| open.taken);
        table.entry(id).or_insert(Open {
            handle,
            last: Instant::now(),
            written,
            users: 0,
            saving: false,
            taken: false,
        });
        self.using(&mut table, id, written)
    }

    fn take_from(&self, table: &mut Table, id: u64) -> Option<Taken<'_>> {
        let open = table.get_mut(&id)?;
        open.taken = true;
        Some(Taken { files: self, id, handle: open.handle.clone() })
    }

    /// Take a file that is open, once no request uses it and it is not being saved.
    pub fn take(&self, id: u64) -> Option<Taken<'_>> {
        self.take_from(&mut self.when_not(id, |open| !open.is_free()), id)
    }

    /// The files no request has used for a while. Each is to be passed to `saving` in its turn.
    pub fn due(&self) -> Vec<Due> {
        let quiet = |open: &Open| {
            let idle = if open.written { WRITE_IDLE } else { READ_IDLE };
            open.is_free() && open.last.elapsed() >= idle
        };
        let table = self.table();
        let due = table.iter().filter(|(_, open)| quiet(open));
        due.map(|(id, open)| Due { id: *id, handle: open.handle.clone(), last: open.last }).collect()
    }

    /// Note that `due` is being saved, unless a request has come since. `take_saved` is to follow.
    pub fn saving(&self, due: &Due) -> bool {
        let mut table = self.table();
        let quiet = table.get_mut(&due.id).filter(|open| open.is_free() && open.last == due.last);
        quiet.map(|open| open.saving = true).is_some()
    }

    /// `due` has been saved, or that has failed. Take it, unless requests came meanwhile:
    /// then it stays open, with what they wrote.
    pub fn take_saved(&self, due: &Due) -> Option<Taken<'_>> {
        self.change(due.id, |open| open.saving = false);
        let mut table = self.table();
        table.get(&due.id).filter(|open| open.users == 0 && !open.taken && open.last == due.last)?;
        self.take_from(&mut table, due.id)
    }
}
