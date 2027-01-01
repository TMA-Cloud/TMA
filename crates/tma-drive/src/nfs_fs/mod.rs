//! The macOS adapter: a local NFSv3 server the system's own NFS client mounts,
//! so Cloud Drive needs no kernel extension (no macFUSE). NFS has no open or
//! close, so files keep a staged handle while in use and upload once idle.

mod aside;
mod files;
mod gate;
mod mount;
mod names;
mod service;
#[cfg(test)]
mod tests;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use nfsserve::nfs::{fattr3, filename3, ftype3, nfsstat3, nfstime3, sattr3, set_mtime, set_size3, specdata3};
use nfsserve::vfs::{DirEntry, ReadDirResult};

use crate::core::{Core, FsError, Handle, Node};
use crate::ids::IdTable;
use crate::paths;
use files::{Files, Taken, Using};
pub use mount::{Mounted, default_mount_point, is_available, mount};

impl From<FsError> for nfsstat3 {
    fn from(err: FsError) -> Self {
        match err {
            FsError::NotFound | FsError::PathNotFound => nfsstat3::NFS3ERR_NOENT,
            FsError::AccessDenied => nfsstat3::NFS3ERR_ACCES,
            FsError::NotEmpty => nfsstat3::NFS3ERR_NOTEMPTY,
            FsError::Exists => nfsstat3::NFS3ERR_EXIST,
            FsError::InvalidName => nfsstat3::NFS3ERR_INVAL,
            FsError::NameTooLong => nfsstat3::NFS3ERR_NAMETOOLONG,
            FsError::EndOfFile => nfsstat3::NFS3ERR_IO,
            FsError::Io(msg) => {
                log::warn!("[drive] {msg}");
                nfsstat3::NFS3ERR_IO
            }
        }
    }
}

/// In bytes. The system's client lists nothing of a folder in which one name is longer.
const MAX_NAME: usize = 255;

/// What creating a file does with one that is there.
enum How {
    /// Use it, at this size if one is given.
    Unchecked(set_size3),
    /// Refuse. A client that repeats its own request, as it may after losing the connection,
    /// is refused as well: the library does not say which request made the file, and one of
    /// two programs that both think they made it would write over the other.
    Exclusive,
}

struct Inner {
    core: Arc<Core>,
    ids: Mutex<IdTable>,
    files: Files,
    uid: u32,
    gid: u32,
    /// Part of every file handle. Any account on this computer can reach the server's port and
    /// say it is another one: only the system's own mount learns this.
    secret: [u8; 32],
    /// The name the drive is mounted by, which nobody can guess.
    export: String,
    /// Set once the root handle was given out. While mounting, other accounts can read the name
    /// in the mount command: if one is first, our own mount fails and the server stops.
    taken: AtomicBool,
    aside: aside::Aside,
    /// Read while a file is deleted: the system unmounts without waiting for that.
    deleting: RwLock<()>,
    /// Set while our own mount is in place: until then the root handle opens nothing, as a
    /// connection made by someone else outlives the server.
    mounted: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn time(at: jiff::Timestamp) -> nfstime3 {
    nfstime3 { seconds: at.as_second().max(0) as u32, nseconds: at.subsec_nanosecond().max(0) as u32 }
}

/// As the answer to a request that names a file by its number: "no such file" is none there,
/// and the system's client repeats the request for ever.
fn by_number(err: FsError) -> nfsstat3 {
    if err == FsError::NotFound { nfsstat3::NFS3ERR_STALE } else { err.into() }
}

fn handle_of(open: Option<&Taken>) -> Vec<Arc<Handle>> {
    open.map(|open| open.handle.clone()).into_iter().collect()
}

impl Inner {
    fn new(core: Arc<Core>, uid: u32, gid: u32) -> Self {
        let mut secret = [0; 32];
        for half in secret.as_chunks_mut::<16>().0 {
            *half = uuid::Uuid::new_v4().into_bytes();
        }
        Self {
            core,
            ids: Mutex::new(IdTable::default()),
            files: Files::default(),
            uid,
            gid,
            secret,
            export: format!("/tma-cloud-{}", uuid::Uuid::new_v4().simple()),
            taken: AtomicBool::new(false),
            aside: aside::Aside::default(),
            deleting: RwLock::new(()),
            mounted: AtomicBool::new(false),
        }
    }

    fn attr(&self, id: u64, node: &Node, size: u64) -> fattr3 {
        let modified = time(node.modified);
        let size = if node.is_folder { 0 } else { size };
        fattr3 {
            ftype: if node.is_folder { ftype3::NF3DIR } else { ftype3::NF3REG },
            // For their owner alone: the folder itself can be opened by other accounts too.
            mode: if node.is_folder {
                0o700
            } else if node.editor.is_some() {
                0o400
            } else {
                0o600
            },
            nlink: 1,
            uid: self.uid,
            gid: self.gid,
            size,
            used: size,
            rdev: specdata3::default(),
            fsid: 0,
            fileid: id,
            atime: node.accessed.map(time).unwrap_or(modified),
            mtime: modified,
            ctime: modified,
        }
    }

    fn path(&self, id: u64) -> Result<String, nfsstat3> {
        lock(&self.ids).path(id).ok_or(nfsstat3::NFS3ERR_STALE)
    }

    /// The path of `name` in a folder, spelled as the drive has it.
    fn child(&self, dir: u64, name: &filename3) -> Result<String, nfsstat3> {
        let name = std::str::from_utf8(&name.0).map_err(|_| nfsstat3::NFS3ERR_INVAL)?;
        self.core.check_name(name)?;
        let dir = self.path(dir)?;
        if name.is_ascii() {
            return Ok(paths::join(&dir, name));
        }
        let folder = self.core.resolve(&dir)?.ok_or(nfsstat3::NFS3ERR_NOENT)?;
        let there = self.core.children(&folder)?;
        Ok(paths::join(&dir, &names::spelled_as(name, there.iter().map(|c| c.name.as_str()))))
    }

    /// A file in use: the open handle, else the folder listing.
    fn getattr(&self, id: u64) -> Result<fattr3, nfsstat3> {
        if let Some(open) = self.files.get(id) {
            return Ok(self.attr(id, &open.node(), open.size()));
        }
        let path = self.path(id)?;
        let node = self.core.resolve(&path)?.ok_or(nfsstat3::NFS3ERR_NOENT)?;
        Ok(self.attr(id, &node, node.size))
    }

    /// Use a file, opened (and remembered) on first use.
    fn open(&self, id: u64, written: bool) -> Result<Using<'_>, nfsstat3> {
        if let Some(open) = self.files.use_open(id, written) {
            return Ok(open);
        }
        let handle = Arc::new(self.core.open(&self.path(id)?).map_err(by_number)?);
        if handle.is_dir {
            return Err(nfsstat3::NFS3ERR_ISDIR);
        }
        self.files.use_new(id, handle, written).ok_or(nfsstat3::NFS3ERR_SERVERFAULT)
    }

    /// Save a file that is not in use, and close it.
    fn finish(&self, open: Taken) {
        self.core.cleanup(&open.handle);
        self.follow(open.id, &open.handle);
        self.core.close(&open.handle);
        open.gone();
    }

    /// An open file that has become a conflicted copy keeps its number, by which its program
    /// goes on using it. What is at its old path gets another one.
    fn follow(&self, id: u64, handle: &Handle) {
        if let Some(path) = handle.went_aside() {
            lock(&self.ids).set_aside(id, &path);
        }
    }

    /// Save and close files that have gone quiet.
    fn flush_idle(&self) {
        let due = self.files.due();
        // Their programs have closed them long ago, and the last one may have to wait for a while.
        due.iter().for_each(|due| self.core.note(&due.handle));
        for due in due.into_iter().filter(|due| self.files.saving(due)) {
            let saved = self.core.save(&due.handle);
            self.follow(due.id, &due.handle);
            let Some(open) = self.files.take_saved(&due) else { continue };
            if let Err(err) = saved {
                log::warn!("[drive] {err}");
                self.core.keep(&open.handle);
            }
            self.finish(open);
        }
    }

    /// Files with contents the server does not have yet, which its listing does not show.
    fn unsaved_in(&self, dir: &str) -> Vec<(u64, Node, u64)> {
        let open = self.files.all().into_iter().filter(|h| h.is_unsaved()).map(|h| (h.node(), h.size()));
        open.filter(|(n, _)| paths::parent(&n.path).is_some_and(|p| paths::same_name(&p, dir)))
            .map(|(n, size)| (lock(&self.ids).id(&n.path), n, size))
            .collect()
    }

    fn lookup(&self, dir: u64, name: &filename3) -> Result<u64, nfsstat3> {
        match name.0.as_slice() {
            b"." => return Ok(dir),
            b".." => {
                let parent = paths::parent(&self.path(dir)?).unwrap_or_else(|| paths::ROOT.into());
                return Ok(lock(&self.ids).id(&parent));
            }
            _ => {}
        }
        let path = self.child(dir, name)?;
        let id = lock(&self.ids).id(&path);
        if self.is_there(id, &path)? { Ok(id) } else { Err(nfsstat3::NFS3ERR_NOENT) }
    }

    /// Whether the file is new and still being written, or listed. One that is only open may be
    /// gone from the server.
    fn is_there(&self, id: u64, path: &str) -> Result<bool, nfsstat3> {
        Ok(self.files.get(id).is_some_and(|open| open.is_unsaved()) || self.core.resolve(path)?.is_some())
    }

    fn setattr(&self, id: u64, attr: sattr3) -> Result<fattr3, nfsstat3> {
        if let set_size3::size(size) = attr.size {
            self.core.set_size(&*self.open(id, true)?, size).map_err(by_number)?;
        }
        match attr.mtime {
            set_mtime::DONT_CHANGE => {}
            set_mtime::SET_TO_SERVER_TIME => self.date(id, jiff::Timestamp::now())?,
            set_mtime::SET_TO_CLIENT_TIME(at) => {
                let at = jiff::Timestamp::new(at.seconds.into(), at.nseconds as i32);
                self.date(id, at.map_err(|_| nfsstat3::NFS3ERR_INVAL)?)?;
            }
        }
        self.getattr(id)
    }

    /// Date a file, as `touch` and `cp -p` do. Folders keep the server's time.
    fn date(&self, id: u64, at: jiff::Timestamp) -> Result<(), nfsstat3> {
        let open = self.files.get(id);
        if let Some(open) = &open {
            self.core.set_time(open, at)?;
        }
        match self.core.set_time_at(&self.path(id)?, at) {
            Err(err) if open.is_none() => Err(err.into()),
            _ => Ok(()),
        }
    }

    fn read(&self, id: u64, offset: u64, count: u32) -> Result<(Vec<u8>, bool), nfsstat3> {
        let handle = self.open(id, false)?;
        let mut buf = vec![0u8; count as usize];
        match self.core.read(&handle, offset, &mut buf) {
            Ok(n) => {
                buf.truncate(n);
                Ok((buf, offset + n as u64 >= handle.size()))
            }
            Err(FsError::EndOfFile) => Ok((Vec::new(), true)),
            Err(e) => Err(by_number(e)),
        }
    }

    fn write(&self, id: u64, offset: u64, data: &[u8]) -> Result<fattr3, nfsstat3> {
        let handle = self.open(id, true)?;
        self.core.write(&handle, offset, data, false, false).map_err(by_number)?;
        Ok(self.attr(id, &handle.node(), handle.size()))
    }

    fn create(&self, dir: u64, name: &filename3, how: How) -> Result<(u64, fattr3), nfsstat3> {
        let path = self.child(dir, name)?;
        let id = lock(&self.ids).id(&path);
        if self.is_there(id, &path)? {
            let How::Unchecked(size) = how else { return Err(nfsstat3::NFS3ERR_EXIST) };
            return Ok((id, self.setattr(id, sattr3 { size, ..sattr3::default() })?));
        }
        self.files.take(id).into_iter().for_each(|gone| self.finish(gone));
        let handle = Arc::new(self.core.create(&path, false)?);
        let open = self.files.use_new(id, handle, true).ok_or(nfsstat3::NFS3ERR_SERVERFAULT)?;
        Ok((id, self.attr(id, &open.node(), open.size())))
    }

    fn mkdir(&self, dir: u64, name: &filename3) -> Result<(u64, fattr3), nfsstat3> {
        let path = self.child(dir, name)?;
        let handle = self.core.create(&path, true)?;
        let node = handle.node();
        let id = lock(&self.ids).id(&node.path);
        Ok((id, self.attr(id, &node, 0)))
    }

    fn remove(&self, dir: u64, name: &filename3) -> Result<(), nfsstat3> {
        let _unfinished = self.deleting.read();
        let path = self.child(dir, name)?;
        if self.put_back(&path)? {
            return Ok(());
        }
        if let Some(from) = self.core.renamed_from(&path) {
            let anew = lock(&self.ids).id(&from);
            self.files.take(anew).into_iter().for_each(|open| self.finish(open));
        }
        let id = lock(&self.ids).id(&path);
        // Nothing of a deleted file is saved, but until it is deleted it stays open.
        let open = self.files.take(id);
        if !self.unsaved_in(&path).is_empty() {
            return Err(nfsstat3::NFS3ERR_NOTEMPTY);
        }
        self.core.remove(&path, &handle_of(open.as_ref()))?;
        self.drop_changes(open);
        lock(&self.ids).forget(&path);
        Ok(())
    }

    /// The file is deleted or replaced: what was not saved of it goes too, unless it is still
    /// there under another name (see `Core::orphan`).
    fn drop_changes(&self, open: Option<Taken>) {
        match open {
            Some(open) if !open.handle.is_deleted() => self.finish(open),
            Some(open) => {
                self.core.close(&open.handle);
                open.gone();
            }
            None => {}
        }
    }

    fn rename(&self, from_dir: u64, from: &filename3, to_dir: u64, to: &filename3) -> Result<(), nfsstat3> {
        let (from, to) = (self.child(from_dir, from)?, self.child(to_dir, to)?);
        let aside = self.aside.of(&to);
        let renamed = self.rename_path(&from, &to);
        match (&renamed, aside) {
            (Ok(()), _) => self.aside.note(&from, &to),
            (Err(_), Some(away)) => {
                self.aside.refused(&away);
                if let Err(err) = self.put_back(&away) {
                    log::warn!("[drive] {to} is still called {away}: {err:?}");
                }
            }
            (Err(_), None) => {}
        }
        renamed
    }

    fn rename_path(&self, from: &str, to: &str) -> Result<(), nfsstat3> {
        // Editors write a temporary file and rename it over the original: upload it first.
        let (id, replaced) = {
            let mut ids = lock(&self.ids);
            (ids.id(from), ids.id(to))
        };
        let from = match self.files.take(id) {
            Some(open) => {
                self.finish(open);
                // It may have become a conflicted copy by that.
                self.path(id)?
            }
            None => from.to_string(),
        };
        if !paths::same_name(&from, to) && !self.unsaved_in(to).is_empty() {
            return Err(nfsstat3::NFS3ERR_NOTEMPTY);
        }
        // The file being replaced must not upload its old contents afterwards.
        let stale = if replaced == id { None } else { self.files.take(replaced) };
        let mut at = String::new();
        let renamed = |at: &str| self.files.all().iter().for_each(|open| open.renamed(&from, at));
        self.core.orphan(&handle_of(stale.as_ref()), || {
            at = self.core.rename_open(&from, to, 0, true, None, &renamed)?;
            Ok(paths::same_name(&at, to))
        })?;
        // It stays where someone else had saved it.
        self.drop_changes(stale.filter(|_| paths::same_name(&at, to)));
        lock(&self.ids).rename(&from, &at);
        Ok(())
    }

    fn readdir(&self, dir: u64, start_after: u64, max: usize) -> Result<ReadDirResult, nfsstat3> {
        let path = self.path(dir)?;
        // First: one that is saved meanwhile is in the listing then.
        let unsaved = self.unsaved_in(&path);
        let folder = self.core.resolve(&path)?.ok_or(nfsstat3::NFS3ERR_NOENT)?;
        if !folder.is_folder {
            return Err(nfsstat3::NFS3ERR_NOTDIR);
        }
        let mut all: Vec<(u64, Node, u64)> = self
            .core
            .children(&folder)?
            .into_iter()
            .filter(|c| c.name.len() <= MAX_NAME)
            .map(|c| {
                let size = c.size;
                (lock(&self.ids).id(&c.path), c, size)
            })
            .collect();
        for new in unsaved {
            match all.iter_mut().find(|(id, _, _)| *id == new.0) {
                Some(listed) => *listed = new,
                None => all.push(new),
            }
        }
        // By number: the file listed last may be gone by now, and others come and go meanwhile.
        all.sort_by_key(|(id, _, _)| *id);
        let start = all.partition_point(|(id, _, _)| *id <= start_after);
        let entries: Vec<DirEntry> = all[start..]
            .iter()
            .take(max)
            .map(|(id, node, size)| DirEntry {
                fileid: *id,
                name: node.name.as_bytes().to_vec().into(),
                attr: self.attr(*id, node, *size),
            })
            .collect();
        Ok(ReadDirResult { end: start + entries.len() >= all.len(), entries })
    }
}
