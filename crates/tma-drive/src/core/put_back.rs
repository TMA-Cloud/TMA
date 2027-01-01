//! A rename moves what it replaces to the trash first. When it then fails, that item
//! comes back, if need be later: a note beside the kept saves says so until it has.

use super::notes::{Note, create_private, new_name, write_synced};
use super::{Core, lock};
use crate::backend::{BackendResult, GONE};
use crate::paths;

/// The note of an item that is to come back out of the trash.
const PUT_BACK: &str = "back";

impl Core {
    /// Take item `id` back out of the trash to `path`, now or as soon as the server answers.
    pub(super) fn put_back(&self, id: &str, path: &str) {
        let Err(err) = self.restore(id, path) else { return };
        log::warn!("[drive] {path} is still in the trash and will be put back: {err}");
        let note = Note { account: self.account(), id: Some(id.to_string()), version: 0, path: path.to_string() };
        let file = self.unsaved.dir.join(new_name()).with_extension(PUT_BACK);
        let noted = create_private(&self.unsaved.dir).and_then(|()| write_synced(&file, &note.text()));
        if let Err(err) = noted {
            log::error!("[drive] {path} has to be restored from the trash by hand: {err}");
        }
    }

    fn restore(&self, id: &str, path: &str) -> BackendResult<()> {
        let parent = paths::parent(path).unwrap_or_else(|| paths::ROOT.into());
        self.invalidate(&parent);
        if self.resolve(path).map_err(|e| e.to_string())?.is_some() {
            // Something has its name by now, perhaps the same rename done again: it stays in the trash.
            return Ok(());
        }
        let restored = self.backend.restore(id);
        self.invalidate(&parent);
        // Not in the trash: it was never moved there, or someone was faster.
        restored.or_else(|err| if err == GONE { Ok(()) } else { Err(err) })
    }

    /// Put back what a failed rename left in the trash.
    pub fn retry_put_back(&self) {
        let due = self.due_notes(PUT_BACK);
        if due.is_empty() || self.backend.space().is_err() {
            return;
        }
        for (file, note) in due {
            match note.id.as_deref().map_or(Ok(()), |id| self.restore(id, &note.path)) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&file);
                    lock(&self.unsaved.refused).remove(&file);
                }
                Err(err) => {
                    log::warn!("[drive] {} is still in the trash: {err}", note.path);
                    self.wait_longer(file);
                }
            }
        }
    }
}
