//! The Linux adapter: FUSE requests translated to the core. FUSE
//! speaks in inode numbers, which the shared id table maps to paths.
//!
//! The kernel's requests arrive one after the other. Each is answered on a thread of its
//! own, as an answer may wait for a whole file to be sent; whoever asked waits for it. Only
//! that a file was closed nobody waits for, so that is noted before the next request is read.

mod drive;
mod files;
mod mount;
#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use fuser::{
    Errno, FileAttr, FileHandle, Filesystem, FopenFlags, Generation, INodeNo, InitFlags, KernelConfig, LockOwner, Mode,
    OpenFlags, Owner, RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry,
    ReplyOpen, ReplyStatfs, ReplyWrite, Request, SecurityContext, SetAttr, TimeOrNow, WriteFlags,
};

use drive::Drive;
pub use mount::{Mounted, default_mount_point, is_available, mount};

/// The kernel asks for a name and a size each time: after a conflict another file has the name,
/// and by an old size it would cut off what a program reads.
const TTL: Duration = Duration::ZERO;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The process that asks: the kernel names the thread.
fn process(req: &Request) -> u32 {
    let thread = req.pid();
    let status = std::fs::read_to_string(format!("/proc/{thread}/status")).unwrap_or_default();
    status.lines().find_map(|l| l.strip_prefix("Tgid:")?.trim().parse().ok()).unwrap_or(thread)
}

fn timestamp(at: TimeOrNow) -> Option<jiff::Timestamp> {
    match at {
        TimeOrNow::SpecificTime(at) => at.try_into().ok(),
        TimeOrNow::Now => Some(jiff::Timestamp::now()),
    }
}

fn attributes(reply: ReplyAttr, result: Result<FileAttr, Errno>) {
    match result {
        Ok(attr) => reply.attr(&TTL, &attr),
        Err(e) => reply.error(e),
    }
}

fn entry(reply: ReplyEntry, result: Result<FileAttr, Errno>) {
    match result {
        Ok(attr) => reply.entry(&TTL, &attr, Generation(0)),
        Err(e) => reply.error(e),
    }
}

fn done(reply: ReplyEmpty, result: Result<(), Errno>) {
    match result {
        Ok(()) => reply.ok(),
        Err(e) => reply.error(e),
    }
}

struct CloudFuse(Arc<Drive>);

impl CloudFuse {
    /// Answer on another thread. False if there is none; the kernel then hears of an error.
    fn answer(&self, answer: impl FnOnce(&Drive) + Send + 'static) -> bool {
        let drive = self.0.clone();
        let started = std::thread::Builder::new().name("cloud-drive-fuse".into()).spawn(move || answer(&drive));
        if let Err(err) = &started {
            log::warn!("[drive] a request was not answered: {err}");
        }
        started.is_ok()
    }

    /// Answer a request about item `name` in folder `parent`.
    fn answer_at(
        &self,
        parent: INodeNo,
        name: &OsStr,
        answer: impl FnOnce(&Drive, Result<String, Errno>) + Send + 'static,
    ) {
        let path = self.0.child(parent, name);
        self.answer(move |drive| answer(drive, path));
    }
}

impl Filesystem for CloudFuse {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        // Otherwise a file opened to be replaced is emptied by a request of its own, which
        // saves it empty and makes what the program then writes a conflicted copy.
        if config.add_capabilities(InitFlags::FUSE_ATOMIC_O_TRUNC).is_err() {
            log::warn!("[drive] this system cannot empty files as it opens them");
        }
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        self.answer_at(parent, name, |drive, path| entry(reply, path.and_then(|p| drive.entry_for(&p))));
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, fh: Option<FileHandle>, reply: ReplyAttr) {
        if let Some(handle) = fh.and_then(|fh| self.0.files.get(fh.0).ok()) {
            return reply.attr(&TTL, &self.0.open_attr(ino, &handle));
        }
        self.answer(move |drive| attributes(reply, drive.attr_of(ino)));
    }

    fn setattr(
        &self,
        req: &Request,
        ino: INodeNo,
        attr: SetAttr,
        fh: Option<FileHandle>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        let open = fh.and_then(|fh| self.0.files.get(fh.0).ok());
        let by = process(req);
        self.answer(move |drive| {
            let result = || {
                let resized = attr.size.map(|size| drive.resize(ino, size, open.clone(), by)).transpose()?;
                if let Some(at) = attr.mtime.and_then(timestamp) {
                    drive.date(ino, at, open.clone())?;
                } else if let Some(resized) = resized {
                    return Ok(resized);
                }
                // Permissions are the drive's own.
                open.map_or_else(|| drive.attr_of(ino), |open| Ok(drive.open_attr(ino, &open)))
            };
            attributes(reply, result());
        });
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyEntry,
    ) {
        self.answer_at(parent, name, |drive, path| entry(reply, path.and_then(|p| drive.mkdir(&p))));
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        self.answer_at(parent, name, |drive, path| done(reply, path.and_then(|p| drive.remove(&p, false))));
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        self.answer_at(parent, name, |drive, path| done(reply, path.and_then(|p| drive.remove(&p, true))));
    }

    fn rename(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        let (by, to) = (process(req), self.0.child(newparent, newname));
        self.answer_at(parent, name, move |drive, from| {
            done(reply, from.and_then(|from| drive.rename(&from, &to?, flags, by)));
        });
    }

    fn open(&self, req: &Request, ino: INodeNo, flags: OpenFlags, _kill_suid_gid: bool, reply: ReplyOpen) {
        let opener = process(req);
        self.answer(move |drive| {
            match drive.path(ino).and_then(|p| drive.open(&p, opener, flags.0 & libc::O_TRUNC != 0)) {
                Ok(fh) => reply.opened(FileHandle(fh), FopenFlags::empty()),
                Err(e) => reply.error(e),
            }
        });
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock: Option<LockOwner>,
        reply: ReplyData,
    ) {
        self.answer(move |drive| match drive.read(fh.0, offset, size) {
            Ok(data) => reply.data(&data),
            Err(e) => reply.error(e),
        });
    }

    fn write(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _wf: WriteFlags,
        flags: OpenFlags,
        _lock: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let offset = (flags.0 & libc::O_APPEND == 0).then_some(offset);
        let data = data.to_vec();
        self.answer(move |drive| match drive.write(fh.0, offset, &data) {
            Ok(n) => reply.written(n as u32),
            Err(e) => reply.error(e),
        });
    }

    fn flush(&self, req: &Request, ino: INodeNo, fh: FileHandle, _lock: LockOwner, reply: ReplyEmpty) {
        // Every program started with this file as its output closes it too, the opener for good.
        if !self.0.files.is_opener(fh.0, process(req)) {
            return reply.ok();
        }
        // What this returns is what close() returns; nobody hears about a failure in release.
        self.answer(move |drive| done(reply, drive.flush(ino, fh.0)));
    }

    fn release(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        reply.ok();
        let Some(handle) = self.0.files.closing(fh.0) else { return };
        let closing = handle.clone();
        if !self.answer(move |drive| drive.close(ino, fh.0, &closing)) {
            self.0.close(ino, fh.0, &handle);
        }
    }

    fn opendir(&self, _req: &Request, _ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        reply.opened(FileHandle(0), FopenFlags::empty());
    }

    fn readdir(&self, _req: &Request, ino: INodeNo, _fh: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        self.answer(move |drive| match drive.list(ino) {
            Ok(entries) => {
                for entry in entries.into_iter().filter(|entry| entry.place > offset) {
                    if reply.add(INodeNo(entry.ino), entry.place, entry.kind, entry.name) {
                        break;
                    }
                }
                reply.ok();
            }
            Err(e) => reply.error(e),
        });
    }

    fn create(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _flags: OpenFlags,
        _kill_suid_gid: bool,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyCreate,
    ) {
        let opener = process(req);
        self.answer_at(parent, name, move |drive, path| match path.and_then(|p| drive.create(&p, opener)) {
            Ok((fh, attr)) => {
                let flags = FopenFlags::empty();
                reply.created(&TTL, &attr, Generation(0), FileHandle(fh), flags);
            }
            Err(e) => reply.error(e),
        });
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        self.answer(move |drive| {
            let (total, free) = drive.core.space();
            reply.statfs(total / 4096, free / 4096, free / 4096, 0, 0, 4096, 255, 4096);
        });
    }
}
