//! What each request comes to, by path and open file.

use std::ffi::OsStr;
use std::sync::{Arc, Mutex};

use fuser::{Errno, FileAttr, FileType, INodeNo, RenameFlags};

use super::files::Files;
use crate::core::times::to_system;
use crate::core::{Core, FsError, Handle, Node};
use crate::ids::IdTable;
use crate::paths;

impl From<FsError> for Errno {
    fn from(err: FsError) -> Self {
        match err {
            FsError::NotFound | FsError::PathNotFound => Errno::ENOENT,
            FsError::AccessDenied => Errno::EACCES,
            FsError::NotEmpty => Errno::ENOTEMPTY,
            FsError::Exists => Errno::EEXIST,
            FsError::InvalidName => Errno::EINVAL,
            FsError::NameTooLong => Errno::ENAMETOOLONG,
            FsError::EndOfFile => Errno::EIO,
            FsError::Io(msg) => {
                log::warn!("[drive] {msg}");
                Errno::EIO
            }
        }
    }
}

pub(super) struct Drive {
    pub core: Arc<Core>,
    pub inodes: Mutex<IdTable>,
    pub files: Files,
    pub uid: u32,
    pub gid: u32,
}

/// An item in the listing of a folder.
pub(super) struct Listed {
    pub ino: u64,
    pub kind: FileType,
    pub name: String,
    pub place: u64,
}

fn kind(node: &Node) -> FileType {
    if node.is_folder { FileType::Directory } else { FileType::RegularFile }
}

impl Drive {
    fn attr(&self, ino: u64, node: &Node, size: u64) -> FileAttr {
        let modified = to_system(node.modified);
        FileAttr {
            ino: INodeNo(ino),
            size: if node.is_folder { 0 } else { size },
            blocks: size.div_ceil(512),
            atime: node.accessed.map(to_system).unwrap_or(modified),
            mtime: modified,
            ctime: modified,
            crtime: modified,
            kind: kind(node),
            perm: if node.is_folder {
                0o755
            } else if node.editor.is_some() {
                0o444
            } else {
                0o644
            },
            nlink: 1,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn id(&self, path: &str) -> u64 {
        super::lock(&self.inodes).id(path)
    }

    pub fn path(&self, ino: INodeNo) -> Result<String, Errno> {
        super::lock(&self.inodes).path(ino.0).ok_or(Errno::ENOENT)
    }

    pub fn child(&self, parent: INodeNo, name: &OsStr) -> Result<String, Errno> {
        let name = name.to_str().ok_or(Errno::EINVAL)?;
        self.core.check_name(name)?;
        Ok(paths::join(&self.path(parent)?, name))
    }

    pub fn open_attr(&self, ino: INodeNo, handle: &Handle) -> FileAttr {
        self.attr(ino.0, &handle.node(), handle.size())
    }

    /// A file by its number alone, also one that a program has open and that was deleted since,
    /// or that is saved under another name than it has here.
    pub fn attr_of(&self, ino: INodeNo) -> Result<FileAttr, Errno> {
        let there = self.path(ino).and_then(|path| self.entry_for(&path));
        there.or_else(|gone| self.files.by_ino(ino.0).map(|open| self.open_attr(ino, &open)).ok_or(gone))
    }

    pub fn entry_for(&self, path: &str) -> Result<FileAttr, Errno> {
        if let Some(open) = self.files.unsaved_at(path) {
            return Ok(self.attr(self.id(path), &open.node(), open.size()));
        }
        let node = self.core.resolve(path)?.ok_or(Errno::ENOENT)?;
        Ok(self.attr(self.id(&node.path), &node, node.size))
    }

    /// Cut or extend a file for program `by`, through what a program has open if there is that.
    pub fn resize(&self, ino: INodeNo, size: u64, open: Option<Arc<Handle>>, by: u32) -> Result<FileAttr, Errno> {
        let open = match open {
            Some(open) => Some(open),
            None => {
                let path = self.path(ino)?;
                self.files.settled(&path);
                self.files.unsaved_at(&path)
            }
        };
        if let Some(open) = open {
            self.core.set_size_by(&open, by, size)?;
            return Ok(self.open_attr(ino, &open));
        }
        // A truncate without an open file (truncate(2)) opens, resizes and saves.
        let handle = self.core.open_by(&self.path(ino)?, by)?;
        self.core.set_size(&handle, size)?;
        let attr = self.open_attr(ino, &handle);
        self.core.cleanup(&handle);
        self.core.close(&handle);
        self.follow(ino, &handle);
        Ok(attr)
    }

    /// Date a file, as `touch` and `cp -p` do. Folders keep the server's time.
    pub fn date(&self, ino: INodeNo, at: jiff::Timestamp, open: Option<Arc<Handle>>) -> Result<(), Errno> {
        if let Some(open) = open {
            return Ok(self.core.set_time(&open, at)?);
        }
        let path = self.path(ino)?;
        self.files.settled(&path);
        for open in self.files.at(&path) {
            self.core.set_time(&open, at)?;
        }
        Ok(self.core.set_time_at(&path, at)?)
    }

    /// An open file that has become a conflicted copy keeps its number, and what is at its old
    /// path gets another one.
    fn follow(&self, ino: INodeNo, handle: &Handle) {
        if let Some(path) = handle.went_aside() {
            super::lock(&self.inodes).set_aside(ino.0, &path);
        }
    }

    /// A program closed the file: save what it wrote.
    pub fn flush(&self, ino: INodeNo, fh: u64) -> Result<(), Errno> {
        let handle = self.files.get(fh)?;
        let saved = self.core.flush(&handle);
        self.follow(ino, &handle);
        Ok(saved?)
    }

    pub fn mkdir(&self, path: &str) -> Result<FileAttr, Errno> {
        let node = self.core.create(path, true)?.node();
        Ok(self.attr(self.id(&node.path), &node, 0))
    }

    /// Delete the item at `path` (to the trash), refusing a non-empty folder for rmdir.
    pub fn remove(&self, path: &str, folder: bool) -> Result<(), Errno> {
        self.files.settled(path);
        if let Some(anew) = self.core.renamed_from(path).and_then(|from| self.files.unsaved_at(&from)) {
            self.core.save(&anew)?;
        }
        let mut open = self.files.under(path);
        if folder {
            if open.iter().any(|h| h.is_unsaved()) {
                return Err(Errno::ENOTEMPTY);
            }
            open.clear();
        }
        // One that is on its way to the server is deleted there once it has arrived.
        self.core.remove(path, &open)?;
        super::lock(&self.inodes).forget(path);
        Ok(())
    }

    pub fn rename(&self, from: &str, to: &str, flags: RenameFlags, by: u32) -> Result<(), Errno> {
        // Exchanging two files, or anything newer: replacing the target would be wrong.
        if !RenameFlags::RENAME_NOREPLACE.contains(flags) {
            return Err(Errno::EINVAL);
        }
        let replace = flags.is_empty();
        self.files.settled(from);
        self.files.settled(to);
        if !replace && self.files.unsaved_at(to).is_some() {
            return Err(Errno::EEXIST);
        }
        let open = self.files.unsaved_at(from).or_else(|| self.files.at(from).next());
        let replaced = if paths::same_name(from, to) { Vec::new() } else { self.files.under(to) };
        if replaced.iter().any(|h| h.is_unsaved() && !paths::same_name(&h.node().path, to)) {
            return Err(Errno::ENOTEMPTY);
        }
        let mut at = String::new();
        let renamed = |at: &str| self.files.under(from).iter().for_each(|open| open.renamed(from, at));
        self.core.orphan(&replaced, || {
            at = self.core.rename_open(from, to, by, replace, open.as_deref(), &renamed)?;
            Ok(paths::same_name(&at, to))
        })?;
        super::lock(&self.inodes).rename(from, &at);
        Ok(())
    }

    pub fn open(&self, path: &str, opener: u32, truncate: bool) -> Result<u64, Errno> {
        self.files.settled(path);
        // The one open already, or two programs would write over each other.
        let mut handle = None;
        for open in self.files.at(path) {
            if self.core.is_current(&open, path, opener)? {
                handle = Some(open);
                break;
            }
        }
        let handle = match handle {
            Some(open) => open,
            None => Arc::new(self.core.open_by(path, opener)?),
        };
        if truncate {
            self.core.overwrite_by(&handle, opener)?;
        }
        self.files.add(handle, self.id(path), opener)
    }

    pub fn create(&self, path: &str, opener: u32) -> Result<(u64, FileAttr), Errno> {
        self.files.settled(path);
        let handle = self.core.create(path, false)?.opened_by(opener);
        let ino = self.id(path);
        let attr = self.attr(ino, &handle.node(), 0);
        Ok((self.files.add(Arc::new(handle), ino, opener)?, attr))
    }

    pub fn read(&self, fh: u64, offset: u64, size: u32) -> Result<Vec<u8>, Errno> {
        let mut buf = vec![0u8; size as usize];
        let (handle, by) = self.files.used(fh)?;
        match self.core.read_by(&handle, by, offset, &mut buf) {
            Ok(n) => {
                buf.truncate(n);
                Ok(buf)
            }
            Err(FsError::EndOfFile) => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn write(&self, fh: u64, offset: Option<u64>, data: &[u8]) -> Result<usize, Errno> {
        let (handle, by) = self.files.used(fh)?;
        Ok(self.core.write_by(&handle, by, offset, data, false)?)
    }

    /// Save and close what programs are done with.
    pub fn close(&self, ino: INodeNo, fh: u64, handle: &Handle) {
        self.core.cleanup(handle);
        self.follow(ino, handle);
        self.core.close(handle);
        self.files.closed(fh);
    }

    /// What is in a folder, each with the place a listing goes on from after it. That goes by the
    /// number of the file: what comes and goes meanwhile must not have others left out.
    pub fn list(&self, ino: INodeNo) -> Result<Vec<Listed>, Errno> {
        let path = self.path(ino)?;
        // First: one that is saved meanwhile is in the listing then.
        let unsaved = self.files.unsaved_in(&path);
        let folder = self.core.resolve(&path)?.ok_or(Errno::ENOENT)?;
        let parent = paths::parent(&path).map_or(ino.0, |p| self.id(&p));
        let mut nodes = self.core.children(&folder)?;
        for new in unsaved {
            if !nodes.iter().any(|n| paths::same_name(&n.name, &new.name)) {
                nodes.push(new);
            }
        }
        let mut entries: Vec<Listed> = nodes
            .into_iter()
            .map(|node| {
                let ino = self.id(&node.path);
                Listed { ino, kind: kind(&node), name: node.name, place: ino + 2 }
            })
            .collect();
        entries.push(Listed { ino: ino.0, kind: FileType::Directory, name: ".".into(), place: 1 });
        entries.push(Listed { ino: parent, kind: FileType::Directory, name: "..".into(), place: 2 });
        entries.sort_by_key(|entry| entry.place);
        Ok(entries)
    }
}
