//! The contents of open files. They live in a local staging file from the first read or
//! write; a changed file uploads when it is closed (see `closing.rs`).

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use jiff::Timestamp;

use super::handle::{Handle, State, io};
use super::{Core, FsError, FsResult, times};
use crate::backend::GONE;

impl Core {
    /// Download (or create) the staging file on first use.
    pub(super) fn ensure_file(&self, state: &mut State) -> FsResult<()> {
        if state.file.is_some() {
            return Ok(());
        }
        state.refuse_if_shut()?;
        if state.deleted {
            return Err(FsError::NotFound);
        }
        state.sealed = state.node.id.is_some() && !self.may_read(&state.node.path);
        if state.scratch {
            // Shared by every handle on the scratch file, and kept after they close.
            let entry = self.scratch(&state.node.path);
            let local = match state.local.clone().or_else(|| entry.as_ref()?.staging.clone()) {
                Some(local) => local,
                None if entry.is_some_and(|s| s.lost) => return Err(FsError::NotFound),
                None => {
                    let local = self.new_staging_file();
                    match &state.node.id {
                        Some(id) => self.fetch(id, &local, state.node.modified)?,
                        None => drop(File::create(&local).map_err(io)?),
                    }
                    self.keep_scratch(&state.node.path, local.clone());
                    local
                }
            };
            let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&local);
            state.file = Some(file.map_err(io)?);
            state.local = Some(local);
            return Ok(());
        }
        let local = state.local.clone().unwrap_or_else(|| self.new_staging_file());
        match &state.node.id {
            Some(id) => {
                let waited = self.waits(id);
                // A program that has a conflicted copy goes on with that.
                let copy = state.unseen.as_ref().and_then(|unseen| unseen.copy.as_ref());
                match copy.map(|(copy, _)| self.fetch(copy, &local, state.node.modified)) {
                    Some(Err(FsError::NotFound)) | None => self.fetch(id, &local, state.node.modified)?,
                    Some(fetched) => fetched?,
                }
                state.behind = waited || self.waits(id);
                self.read_again(state);
            }
            None => {
                let mut new = File::create(&local).map_err(io)?;
                if let Some(kept) = &mut state.kept {
                    kept.rewind().and_then(|()| std::io::copy(kept, &mut new)).map_err(io)?;
                    state.kept = None;
                }
                drop(new);
                // Reading it is no change.
                times::date(&local, state.node.modified).map_err(io)?;
            }
        }
        let file = OpenOptions::new().read(true).write(true).open(&local).map_err(io)?;
        state.local = Some(local);
        state.file = Some(file);
        Ok(())
    }

    /// Download file `id` to a staging file of the same date. Only one that the server says is
    /// gone is not found; any other failure may pass.
    fn fetch(&self, id: &str, local: &Path, modified: Timestamp) -> FsResult<()> {
        self.backend.download(id, local).map_err(|err| {
            log::warn!("download failed: {err}");
            if err != GONE {
                return FsError::Io(err);
            }
            // What was listed is out of date.
            self.invalidate_all();
            FsError::NotFound
        })?;
        times::date(local, modified).map_err(io)
    }

    /// Truncate for an app that replaces a file's contents.
    pub fn overwrite(&self, handle: &Handle) -> FsResult<()> {
        self.overwrite_by(handle, handle.by)
    }

    /// As `overwrite`, for program `by`, which may not be the one that opened the file first.
    pub fn overwrite_by(&self, handle: &Handle, by: u32) -> FsResult<()> {
        let mut state = handle.hold();
        state.refuse_if_shut()?;
        self.replaces(&mut state, by);
        state.emptied |= state.is_new && !state.made && state.size() > 0;
        (state.kept, state.noted) = (None, None);
        match &state.file {
            Some(file) => file.set_len(0).map_err(io)?,
            None => {
                let local = state.local.clone().unwrap_or_else(|| self.new_staging_file());
                let file =
                    OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&local).map_err(io)?;
                if state.scratch {
                    self.keep_scratch(&state.node.path, local.clone());
                }
                state.local = Some(local);
                state.file = Some(file);
                state.whole = true;
            }
        }
        state.sealed = false;
        state.dirty = true;
        state.node.accessed = None;
        Ok(())
    }

    pub fn read(&self, handle: &Handle, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        self.read_by(handle, handle.by, offset, buf)
    }

    /// Read for program `by`, whose later saves start from what it sees now.
    pub fn read_by(&self, handle: &Handle, by: u32, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let mut state = handle.hold();
        // Save-only drives refuse to open what is already in the cloud, except what TMA Cloud
        // opened or copied; new files stay readable.
        if !state.is_new && (state.file.is_none() || state.sealed) && !self.may_read(&state.node.path) {
            return Err(FsError::AccessDenied);
        }
        self.ensure_file(&mut state)?;
        self.reads(&state, by);
        let Some(file) = state.file.as_mut() else { return Err(FsError::Io("no staging file".into())) };
        let size = file.metadata().map_err(io)?.len();
        if offset >= size {
            return Err(FsError::EndOfFile);
        }
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        let want = buf.len().min((size - offset) as usize);
        let mut read = 0;
        while read < want {
            match file.read(&mut buf[read..want]).map_err(io)? {
                0 => break,
                n => read += n,
            }
        }
        Ok(read)
    }

    /// Write at `offset`, or at the end; `constrained` writes never grow the file.
    pub fn write(&self, handle: &Handle, offset: u64, data: &[u8], to_end: bool, constrained: bool) -> FsResult<usize> {
        self.write_by(handle, handle.by, (!to_end).then_some(offset), data, constrained)
    }

    /// Write for program `by`, at the end without an offset.
    pub fn write_by(
        &self,
        handle: &Handle,
        by: u32,
        offset: Option<u64>,
        data: &[u8],
        constrained: bool,
    ) -> FsResult<usize> {
        let mut state = handle.hold();
        // Someone else is editing it: read-only here until they close it.
        if state.node.editor.is_some() && !state.is_new {
            return Err(FsError::AccessDenied);
        }
        // What is only added replaces nothing.
        if offset.is_some_and(|offset| offset != state.size()) {
            self.replaces(&mut state, by);
        }
        self.ensure_file(&mut state)?;
        state.noted = None;
        let Some(file) = state.file.as_mut() else { return Err(FsError::Io("no staging file".into())) };
        let size = file.metadata().map_err(io)?.len();
        let offset = offset.unwrap_or(size);
        let mut len = data.len();
        if constrained {
            if offset >= size {
                return Ok(0);
            }
            len = len.min((size - offset) as usize);
        }
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        file.write_all(&data[..len]).map_err(io)?;
        state.dirty = true;
        state.written = true;
        Ok(len)
    }

    pub fn set_size(&self, handle: &Handle, size: u64) -> FsResult<()> {
        self.set_size_by(handle, handle.by, size)
    }

    pub fn set_size_by(&self, handle: &Handle, by: u32, size: u64) -> FsResult<()> {
        if size == 0 {
            // Nothing of the old contents is needed.
            return self.overwrite_by(handle, by);
        }
        let mut state = handle.hold();
        if size < state.size() {
            self.replaces(&mut state, by);
        }
        self.ensure_file(&mut state)?;
        state.noted = None;
        if let Some(file) = &state.file {
            file.set_len(size).map_err(io)?;
        }
        state.dirty = true;
        Ok(())
    }
}
