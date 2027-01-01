//! Open files and folders: what is known of each, and how it is opened.

use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use super::on_the_way::Noted;
use super::seen::Unseen;
use super::{Core, FsError, FsResult, Node, lock, scratch, times};
use crate::paths;

/// How often a file is looked for that is on its way from here to the server.
pub(super) const LOOKS: usize = 10;

#[derive(Debug)]
pub struct State {
    pub node: Node,
    pub(super) local: Option<PathBuf>,
    pub(super) file: Option<File>,
    pub(super) dirty: bool,
    /// Created here and not yet on the server.
    pub(super) is_new: bool,
    /// So new that nothing but this open file has it.
    pub(super) made: bool,
    /// A program emptied it although it had contents, which the server may have got since.
    pub(super) emptied: bool,
    /// Received at least one write (a bare create is only a placeholder).
    pub(super) written: bool,
    /// Deleted while it was open: what is written to it goes nowhere.
    pub(super) deleted: bool,
    /// The drive was closed under it (see `Core::keep`).
    pub(super) shut: bool,
    /// Read from the server for a write only: a save-only drive does not hand it out.
    pub(super) sealed: bool,
    /// Holds all its app has to save: nothing was read from the server for it.
    pub(super) whole: bool,
    /// Read from the server while a save of it waited here: that is not in it.
    pub(super) behind: bool,
    /// Written without what the server has having been seen: both are to stay.
    pub(super) unseen: Option<Unseen>,
    /// The path of the conflicted copy that its save has gone to.
    pub(super) copy_at: Option<String>,
    /// It is that copy now (see `Handle::went_aside`).
    pub(super) aside: bool,
    pub(super) parent: Option<Node>,
    /// A scratch file (see `scratch.rs`): its contents stay here and never upload.
    pub(super) scratch: bool,
    /// What was kept of a new file, until its contents are staged.
    pub(super) kept: Option<File>,
    /// Says what the staged contents are for, should the app be killed. It goes before they change.
    pub(super) noted: Option<Noted>,
}

impl State {
    /// A bare create: apps create an empty file and then write the real one.
    pub(super) fn is_placeholder(&self) -> bool {
        let staged = self.local.as_ref().and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len());
        self.is_new && !self.written && staged == 0
    }

    /// Its scratch file got the real name `to` and is that file on the server now: what is
    /// written to it from then on is saved there. `None` for one that is only here.
    pub(super) fn leave_scratch(&mut self, to: &str, id: Option<String>, version: i64) {
        (self.node.path, self.node.name) = (to.to_string(), paths::leaf(to).to_string());
        (self.scratch, self.dirty, self.is_new, self.made) = (false, false, id.is_none(), false);
        (self.node.id, self.node.version) = (id, version);
    }

    /// Whether there is something to save, if only that a program emptied it.
    pub(super) fn has_changes(&self) -> bool {
        self.dirty && (self.emptied || !self.is_placeholder())
    }

    /// It was only here when it was opened, and is file `id` on the server by now. What it holds
    /// comes from this version of that.
    pub(super) fn has_arrived(&mut self, id: &str, version: i64) {
        if self.node.id.is_some() || self.made || self.scratch || self.deleted {
            return;
        }
        (self.dirty, self.is_new) = (self.has_changes(), false);
        (self.node.id, self.node.version) = (Some(id.to_string()), version);
        if self.file.is_none() {
            (self.whole, self.kept) = (false, None);
        }
    }

    /// The other way round: it is only here from now on, at `to`. The contents, once staged.
    pub(super) fn become_scratch(&mut self, to: &str) -> Option<PathBuf> {
        (self.node.path, self.node.name) = (to.to_string(), paths::leaf(to).to_string());
        (self.scratch, self.dirty, self.is_new) = (true, false, false);
        self.local.clone().filter(|_| self.file.is_some())
    }

    /// The file on the server that this is an open copy of, and nothing else yet.
    pub(super) fn on_server(&self) -> Option<&str> {
        self.node.id.as_deref().filter(|_| !(self.is_new || self.scratch || self.deleted || self.unseen.is_some()))
    }

    /// It was saved: it is the conflicted copy from now on, if it went there.
    pub(super) fn follow_copy(&mut self) {
        if let Some(at) = self.copy_at.take() {
            self.node.name = paths::leaf(&at).to_string();
            (self.node.path, self.aside) = (at, true);
        }
    }

    /// The size of the staged file, or what the listing says.
    pub(super) fn size(&self) -> u64 {
        self.file.as_ref().and_then(|f| f.metadata().ok()).map_or(self.node.size, |m| m.len())
    }

    /// Let go of the staged file. Whoever asks for the size until the file is closed gets this one.
    pub(super) fn let_go(&mut self) -> Option<File> {
        self.node.size = self.size();
        self.file.take()
    }

    pub(super) fn refuse_if_shut(&self) -> FsResult<()> {
        if self.shut { Err(FsError::Io("Cloud Drive was closed".into())) } else { Ok(()) }
    }
}

/// What others are told of an open file while it waits for the network.
#[derive(Debug)]
struct Seen {
    node: Node,
    size: u64,
    unsaved: bool,
    scratch: bool,
    deleted: bool,
    /// Its new path, if it was renamed since its state was last looked at.
    moved: Option<String>,
    aside: bool,
}

/// One open file or folder.
#[derive(Debug)]
pub struct Handle {
    pub is_dir: bool,
    /// The program it was opened by, 0 when the system does not say.
    pub(super) by: u32,
    pub(super) state: Mutex<State>,
    seen: Mutex<Seen>,
}

/// An open file in use. The others see what became of it once this is dropped.
pub(super) struct Held<'a> {
    state: MutexGuard<'a, State>,
    seen: &'a Mutex<Seen>,
}

impl std::ops::Deref for Held<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl std::ops::DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.state
    }
}

impl Held<'_> {
    /// Go by its new path, if it was renamed since its state was last looked at.
    pub(super) fn follow_rename(&mut self) {
        if let Some(path) = lock(self.seen).moved.take() {
            self.state.node.name = paths::leaf(&path).to_string();
            self.state.node.path = path;
            // Another folder may have the name of the one it was in by now.
            self.state.parent = None;
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let state = &mut *self.state;
        let meta = state.file.as_ref().and_then(|f| f.metadata().ok());
        if let Some(at) = meta.as_ref().and_then(times::of) {
            state.node.modified = at;
        }
        let mut seen = lock(self.seen);
        if std::mem::take(&mut state.aside) {
            (seen.aside, seen.moved) = (true, None);
        }
        let mut node = state.node.clone();
        if let Some(path) = &seen.moved {
            node.name = paths::leaf(path).to_string();
            node.path.clone_from(path);
        }
        seen.size = meta.map_or(node.size, |m| m.len());
        seen.node = node;
        seen.unsaved = state.dirty && !state.deleted;
        (seen.scratch, seen.deleted) = (state.scratch, state.deleted);
    }
}

impl Handle {
    pub(super) fn new(node: Node, parent: Option<Node>, is_new: bool) -> Self {
        Self {
            is_dir: node.is_folder,
            by: 0,
            seen: Mutex::new(Seen {
                node: node.clone(),
                size: node.size,
                unsaved: is_new,
                scratch: false,
                deleted: false,
                moved: None,
                aside: false,
            }),
            state: Mutex::new(State {
                node,
                local: None,
                file: None,
                dirty: is_new,
                is_new,
                made: false,
                emptied: false,
                written: false,
                deleted: false,
                shut: false,
                sealed: false,
                whole: is_new,
                behind: false,
                unseen: None,
                copy_at: None,
                aside: false,
                parent,
                scratch: false,
                kept: None,
                noted: None,
            }),
        }
    }

    /// Note the program that created it.
    pub fn opened_by(mut self, by: u32) -> Self {
        self.by = by;
        self
    }

    /// Use the file, once whoever is using it has finished, transfers and all.
    pub(super) fn hold(&self) -> Held<'_> {
        let mut held = Held { state: lock(&self.state), seen: &self.seen };
        held.follow_rename();
        held
    }

    pub(super) fn is_busy(&self) -> bool {
        matches!(self.state.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    pub fn node(&self) -> Node {
        lock(&self.seen).node.clone()
    }

    /// The current size: the staged file's while open, else the listing's.
    pub fn size(&self) -> u64 {
        lock(&self.seen).size
    }

    /// Whether it holds something the server does not have, like a file just created.
    pub fn is_unsaved(&self) -> bool {
        lock(&self.seen).unsaved
    }

    /// Whether it is a scratch file, which only exists here.
    pub fn is_scratch(&self) -> bool {
        lock(&self.seen).scratch
    }

    /// Whether its file is gone from the drive while programs still use it.
    pub fn is_deleted(&self) -> bool {
        lock(&self.seen).deleted
    }

    /// The path of the conflicted copy it has become, once after it did: someone else had saved
    /// the file first, and that is what its old path stands for.
    pub fn went_aside(&self) -> Option<String> {
        let mut seen = lock(&self.seen);
        std::mem::take(&mut seen.aside).then(|| seen.node.path.clone())
    }

    /// It, or a folder it is in, was renamed. Never waits: a transfer may be under way.
    pub fn renamed(&self, from: &str, to: &str) {
        let mut seen = lock(&self.seen);
        if paths::is_at_or_under(&seen.node.path, from) {
            let path = paths::moved(&seen.node.path, from, to);
            seen.node.name = paths::leaf(&path).to_string();
            seen.node.path.clone_from(&path);
            seen.moved = Some(path);
        }
    }
}

pub(super) fn io(err: std::io::Error) -> FsError {
    FsError::Io(err.to_string())
}

impl Core {
    pub fn open(&self, path: &str) -> FsResult<Handle> {
        self.open_by(path, 0)
    }

    /// Open a file for program `by`.
    pub fn open_by(&self, path: &str, by: u32) -> FsResult<Handle> {
        self.open_for(path, Some(by))
    }

    /// `None` for a file that no program gets to see.
    pub(super) fn open_for(&self, path: &str, by: Option<u32>) -> FsResult<Handle> {
        for _ in 0..LOOKS {
            if let Some(handle) = self.try_open(path, by)? {
                return Ok(handle);
            }
            self.invalidate(&paths::parent(&paths::normalize(path)).unwrap_or_else(|| paths::ROOT.into()));
        }
        Err(FsError::Io(format!("{path} could not be found where it was listed")))
    }

    /// `None` if it was listed as a file that is only here and has got to the server since.
    fn try_open(&self, path: &str, program: Option<u32>) -> FsResult<Option<Handle>> {
        let by = program.unwrap_or(0);
        if let Some(s) = self.scratch(&paths::normalize(path)) {
            let mut node = self.resolve(path)?.ok_or(FsError::NotFound)?;
            node.id = s.backup_of.clone();
            let handle = Handle::new(node, None, s.backup_of.is_none()).opened_by(by);
            {
                let mut state = handle.hold();
                state.local = s.staging;
                state.scratch = true;
                state.dirty = false;
            }
            return Ok(Some(handle));
        }
        let node = self.resolve(path)?.ok_or(FsError::NotFound)?;
        if !node.is_folder && node.id.is_none() {
            return self.open_here(node, program);
        }
        if let (false, Some(id), Some(by)) = (node.is_folder, &node.id, program) {
            // Nobody has to read an empty file to know it.
            let note = if node.size == 0 { Self::note_seen } else { Self::note_opened };
            note(self, &node.path, by, id, node.version);
        }
        Ok(Some(Handle::new(node, None, false).opened_by(by)))
    }

    /// A file that is only here opens as a new one: writing to it uploads it.
    fn open_here(&self, node: Node, program: Option<u32>) -> FsResult<Option<Handle>> {
        let parent = paths::parent(&node.path).and_then(|p| self.resolve(&p).ok().flatten());
        let kept = self.new_file_at(&node.path);
        if kept.is_none() && !self.open_empty(&node.path) {
            return Ok(None);
        }
        if let Some(by) = program {
            // Once it is sent, what someone else saves over it is news to this program.
            self.note_made(&node.path, by);
        }
        let handle = Handle::new(node, parent, true).opened_by(program.unwrap_or(0));
        if let Some(kept) = kept {
            let contents = match File::open(kept.with_extension("data")) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    self.kept_changed();
                    return Ok(None);
                }
                contents => contents.map_err(io)?,
            };
            let mut state = handle.hold();
            state.kept = Some(contents);
            state.dirty = false;
            self.opened_kept(&state.node.path, kept);
        }
        Ok(Some(handle))
    }

    pub fn create(&self, path: &str, is_dir: bool) -> FsResult<Handle> {
        let path = paths::normalize(path);
        let parent_path = paths::parent(&path).ok_or(FsError::AccessDenied)?;
        let name = paths::leaf(&path).to_string();
        let parent = self.resolve(&parent_path)?.filter(|p| p.is_folder).ok_or(FsError::PathNotFound)?;
        self.check_name(&name)?;
        if is_dir {
            let _guard = self.path_lock(&path);
            let id = self.folder_for(parent.id.as_deref(), &name)?;
            self.invalidate(&parent_path);
            let node = Node::new(path, Some(id), true);
            return Ok(Handle::new(node, None, false));
        }
        let local = self.new_staging_file();
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&local).map_err(io)?;
        let node = Node::new(path, None, false);
        let scratch = scratch::is_scratch_name(&node.path);
        if scratch {
            self.add_scratch(&node.path, local.clone());
        }
        let handle = Handle::new(node, Some(parent), true);
        {
            let mut state = handle.hold();
            state.local = Some(local);
            state.file = Some(file);
            (state.scratch, state.made) = (scratch, true);
        }
        Ok(handle)
    }
}
