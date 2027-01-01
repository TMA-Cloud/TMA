//! Saves on their way to the server. Until it has answered, a note beside the staged contents
//! says where they belong. If the app is killed or the power fails meanwhile, the next start
//! finds them and sends them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use super::handle::{Handle, State};
use super::notes::{Note, remove, sync_file, write_synced};
use super::{Core, lock};

const NOTED: &str = "note";

/// The notes of this process. A drive that was just turned off may still send its last saves
/// when the next one looks for what a crash left.
static LIVE: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// A note of staged contents, gone once this is dropped.
#[derive(Debug)]
pub(super) struct Noted {
    file: PathBuf,
    text: String,
}

impl Noted {
    /// Leave the note for the next start: its contents could not be kept elsewhere.
    pub fn leave(mut self) {
        lock(&LIVE).remove(&std::mem::take(&mut self.file));
    }
}

impl Drop for Noted {
    fn drop(&mut self) {
        if !self.file.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.file);
            lock(&LIVE).remove(&self.file);
        }
    }
}

/// Whether a staging file is a note, or the contents a note speaks of.
pub(super) fn is_noted(file: &Path) -> bool {
    file.with_extension(NOTED).exists()
}

impl Core {
    /// Note what an open file holds that the server does not have, before it is its turn to be sent.
    pub fn note(&self, handle: &Handle) {
        let mut state = handle.hold();
        self.notice_arrival(&mut state);
        if state.dirty && !(state.scratch || state.deleted || state.is_placeholder()) {
            match state.file.as_ref().map_or(Ok(()), std::fs::File::sync_all) {
                Ok(()) => self.note_save(&mut state),
                Err(err) => _ = warn(err),
            }
        }
    }

    /// Where the contents of an open file belong. What is saved without the server's having been
    /// seen goes beside that, or to the conflicted copy there is.
    pub(super) fn note_of(&self, state: &State) -> Note {
        let node = &state.node;
        let (id, version) = match &state.unseen {
            Some(unseen) => unseen.copy.clone().unzip(),
            None => (node.id.clone(), Some(node.version)),
        };
        Note { account: self.account(), id, version: version.unwrap_or(0), path: node.path.clone() }
    }

    /// Note a changed file, of which the contents are on the disk, before it is sent. That is
    /// one small write for each save, and without it the save goes on all the same.
    pub(super) fn note_save(&self, state: &mut State) {
        let (Some(staged), false) = (state.local.clone(), state.shut) else { return };
        let note = self.note_of(state);
        if state.noted.as_ref().is_some_and(|noted| noted.text.ends_with(&note.text())) {
            return;
        }
        // The kept save that ends with this one, as `keep_unsaved` has it.
        let earlier = state.whole.then(|| self.kept_before(state)).flatten();
        if let Some(noted) = state.noted.take() {
            noted.leave();
        }
        state.noted = write_note(&staged, earlier.as_deref(), &note).map_or_else(warn, Some);
    }

    /// As `note_save`, for contents that are to be saved at a path without being open there.
    pub(super) fn note_staged(&self, staged: &Path, id: Option<String>, version: i64, path: &str) -> Option<Noted> {
        let note = Note { account: self.account(), id, version, path: path.to_string() };
        sync_file(staged).and_then(|()| write_note(staged, None, &note)).map_or_else(warn, Some)
    }

    /// Keep what was on its way when the app was killed, to be sent like any save that failed.
    pub(super) fn recover_noted(&self) {
        let Ok(files) = std::fs::read_dir(&self.staging) else { return };
        let mut notes: Vec<PathBuf> =
            files.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == NOTED)).collect();
        notes.retain(|note| !lock(&LIVE).contains(note));
        notes.sort_by_cached_key(|note| note.metadata().and_then(|m| m.modified()).ok());
        for file in notes {
            let staged = file.with_extension("tmp");
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let read = text.split_once('\n').and_then(|(earlier, note)| Some((earlier, Note::parse(note)?)));
            if let Some((earlier, note)) = read
                && staged.exists()
            {
                if let Err(err) = self.keep_file(&staged, &note) {
                    log::error!("[drive] could not keep {} from {}: {err}", note.path, staged.display());
                    continue;
                }
                log::warn!("[drive] {} was on its way when the app ended and will be sent again", note.path);
                if !earlier.is_empty() {
                    remove(&self.unsaved.dir.join(earlier));
                }
            }
            let _ = std::fs::remove_file(&file);
        }
        self.kept_changed();
    }
}

fn warn(err: std::io::Error) -> Option<Noted> {
    log::warn!("[drive] a save is not safe from a crash while it is sent: {err}");
    None
}

/// The first line names the kept save this one ends, the rest is as beside a kept save.
fn write_note(staged: &Path, earlier: Option<&Path>, note: &Note) -> std::io::Result<Noted> {
    let earlier = earlier.and_then(Path::file_name).unwrap_or_default().to_string_lossy();
    let noted = Noted { file: staged.with_extension(NOTED), text: format!("{earlier}\n{}", note.text()) };
    lock(&LIVE).insert(noted.file.clone());
    if noted.file.exists() {
        // Never without one, not even while it changes.
        let draft = noted.file.with_extension("part");
        write_synced(&draft, &noted.text).and_then(|()| std::fs::rename(&draft, &noted.file))?;
    } else {
        write_synced(&noted.file, &noted.text)?;
    }
    Ok(noted)
}
