//! Saves the server did not take: out of reach, out of space, or refused. Their
//! contents stay on this computer, with a note of where they belong, and are sent
//! again until they arrive, also after the app was closed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use super::handle::State;
use super::new_files::NewFile;
use super::notes::{
    ASIDE, NOTE, Note, UNSURE, UNWANTED, create_private, is_kind, move_file, new_name, remove, sync_names, write_synced,
};
use super::save::Saved;
use super::{Core, lock};
use crate::backend::{CONFLICT, GONE};
use crate::{paths, sync_plan};

const RETRY: Duration = Duration::from_secs(30);
/// Between two looks for new files that stayed empty.
const TICK: Duration = Duration::from_secs(5);
/// A save that was refused, not just undelivered, waits twice as long each time, up to this.
const LONGEST_WAIT: Duration = Duration::from_secs(3600);

/// The saves the server did not take.
pub(super) struct Unsaved {
    pub dir: PathBuf,
    /// The last one of each file, until that is read from the server again. By path and id: one
    /// that was deleted elsewhere may be open still, and a new one be where it was.
    pub latest: Mutex<HashMap<(String, Option<String>), PathBuf>>,
    /// Those that were refused: how often, and when they may go again.
    pub refused: Mutex<HashMap<PathBuf, (u32, Instant)>>,
    /// The path of the one that is going up as a new file right now.
    pub arriving: Mutex<Option<String>>,
    /// The new files that have arrived, for those who still have them open (see `arrived.rs`).
    pub arrived: Mutex<HashMap<String, (String, i64)>>,
    /// Held while notes are dropped, moved, or done with after an upload: one or the other.
    pub settling: Mutex<()>,
    /// Held while a closed file is noted by its path, and while all that goes by path moves.
    pub noting: Mutex<()>,
    /// Read from before a rename on the server until the notes have moved as well.
    pub renames: RwLock<()>,
    /// The new files among them, once looked up (see `new_files.rs`).
    pub new_files: Mutex<Option<Arc<Vec<NewFile>>>>,
}

impl Unsaved {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            latest: Mutex::default(),
            refused: Mutex::default(),
            arriving: Mutex::default(),
            arrived: Mutex::default(),
            settling: Mutex::default(),
            noting: Mutex::default(),
            renames: RwLock::default(),
            new_files: Mutex::default(),
        }
    }
}

/// Where the kept save in `data` belongs: its folder may have been renamed since `note` was read.
pub(super) fn path_now(note: &Note, data: &Path) -> String {
    Note::read(&data.with_extension(NOTE)).map_or_else(|| note.path.clone(), |now| now.path)
}

/// One at a time, also while a drive that was just turned off still sends its last ones.
static SENDING: Mutex<()> = Mutex::new(());

impl Core {
    /// Keep failed saves in `dir` instead of beside the open files: they may be the only copy.
    pub fn keep_in(mut self, dir: PathBuf) -> Self {
        self.unsaved.dir = dir;
        self
    }

    /// Who the kept saves belong to. Until the server has said so once, they are marked
    /// as this run's, which no other account can then send as its own.
    pub(super) fn account(&self) -> String {
        if let Some(account) = self.account.get() {
            return account.clone();
        }
        match self.backend.account() {
            Ok(account) => self.account.get_or_init(|| account).clone(),
            Err(_) => self.run.clone(),
        }
    }

    /// Every note of a save of this account's.
    pub(super) fn notes(&self) -> Vec<(PathBuf, Note)> {
        [NOTE, UNSURE].into_iter().flat_map(|kind| self.notes_of(kind)).collect()
    }

    /// This account's notes of one kind, oldest first.
    fn notes_of(&self, kind: &str) -> Vec<(PathBuf, Note)> {
        let Ok(files) = std::fs::read_dir(&self.unsaved.dir) else { return Vec::new() };
        let mut files: Vec<PathBuf> = files.flatten().map(|f| f.path()).filter(|p| is_kind(p, kind)).collect();
        if files.is_empty() {
            return Vec::new();
        }
        files.sort();
        let account = self.account();
        let ours = |note: &Note| note.account == account || note.account == self.run;
        files.into_iter().filter_map(|f| Note::read(&f).filter(ours).map(|n| (f, n))).collect()
    }

    /// Those of one kind that are not waiting after a refusal.
    pub(super) fn due_notes(&self, kind: &str) -> Vec<(PathBuf, Note)> {
        let due = |file: &Path| lock(&self.unsaved.refused).get(file).is_none_or(|(_, next)| *next <= Instant::now());
        self.notes_of(kind).into_iter().filter(|(file, _)| due(file)).collect()
    }

    /// Set a closed file's contents aside after its upload failed. `synced` says that they
    /// are known to be on the disk, and `was` is the id it had before that. Program `by` wrote them.
    pub(super) fn keep_unsaved(&self, state: &mut State, by: u32, was: Option<String>, synced: bool) {
        let Some(staged) = state.local.take() else { return };
        let mut note = self.note_of(state);
        if note.id.is_none() {
            self.is_only_here(&note.path);
            // What others see there until it is sent says nothing of what this program has seen.
            let hidden = lock(&self.hidden).get(&paths::key(&note.path)).cloned().filter(|_| state.unseen.is_none());
            note.version = hidden.and_then(|h| self.rewritten_version(&note.path, by, &h)).unwrap_or(0);
        }
        let kept = self.keep_file(&staged, &note);
        let noted = state.noted.take();
        let file = match kept {
            Ok(file) => file,
            Err(err) => {
                log::error!("[drive] could not keep {} from {}: {err}", note.path, staged.display());
                return noted.into_iter().for_each(|noted| noted.leave());
            }
        };
        if synced {
            log::warn!("[drive] {} is kept on this computer and will be sent again", note.path);
        } else {
            log::error!("[drive] {} will be sent again, but this computer's disk may not hold it", note.path);
        }
        // An app that saves again without reading again saves all it had: the earlier one is in it.
        // It goes once the new one can't be lost any more.
        let earlier = {
            let mut latest = lock(&self.unsaved.latest);
            let before = latest.remove(&(note.path.clone(), was));
            [before, latest.insert((note.path, state.node.id.clone()), file)]
        };
        if state.whole && synced {
            earlier.iter().flatten().for_each(|earlier| remove(earlier));
        }
        self.kept_changed();
    }

    /// Move staged contents to the kept saves; returns their note.
    pub(super) fn keep_file(&self, staged: &Path, note: &Note) -> std::io::Result<PathBuf> {
        let file = self.unsaved.dir.join(new_name()).with_extension(NOTE);
        let draft = file.with_extension("tmp");
        // The note is complete before the contents move, and counts once they are there.
        create_private(&self.unsaved.dir)?;
        write_synced(&draft, &note.text())?;
        move_file(staged, &file.with_extension("data"))?;
        std::fs::rename(&draft, &file)?;
        sync_names(&self.unsaved.dir)?;
        Ok(file)
    }

    /// The kept save that one made of all of the open file ends. A new one may just have got the
    /// id of what it goes over.
    pub(super) fn kept_before(&self, state: &State) -> Option<PathBuf> {
        let latest = lock(&self.unsaved.latest);
        let of = |id: Option<String>| latest.get(&(state.node.path.clone(), id)).cloned();
        of(state.node.id.clone()).or_else(|| of(None).filter(|_| state.is_new))
    }

    /// A new file is opened with what was kept of it in `file`: that is in its next save.
    pub(super) fn opened_kept(&self, path: &str, file: PathBuf) {
        lock(&self.unsaved.latest).insert((path.to_string(), None), file);
    }

    /// All of the file, whose id `was` this, was replaced: what was kept of it before is in no
    /// use any more.
    pub(super) fn end_kept(&self, state: &mut State, was: Option<String>) {
        if std::mem::take(&mut state.whole) {
            let earlier = {
                let mut latest = lock(&self.unsaved.latest);
                [was, state.node.id.clone()].map(|id| latest.remove(&(state.node.path.clone(), id)))
            };
            if earlier.iter().flatten().map(|earlier| remove(earlier)).count() > 0 {
                self.kept_changed();
            }
        }
    }

    /// A save of the file whose id `was` this arrived. If it was all the app has, it holds what
    /// was kept of the file before.
    pub(super) fn saved(&self, state: &mut State, was: Option<String>) {
        let path = &state.node.path;
        self.untrack_empty(path);
        // An empty new file is not sent over one that has contents, so it ends nothing.
        // It stays a new one then.
        if !state.is_new {
            self.end_kept(state, was);
        }
        (state.whole, state.behind) = (false, false);
        state.follow_copy();
    }

    /// Whether a save of file `id` waits here to be sent.
    pub(super) fn waits(&self, id: &str) -> bool {
        self.notes().iter().any(|(_, note)| note.id.as_deref() == Some(id))
    }

    /// The file's contents were read from the server, so its next save will not hold what is kept here.
    pub(super) fn read_again(&self, state: &State) {
        lock(&self.unsaved.latest).remove(&(state.node.path.clone(), state.node.id.clone()));
    }

    /// Finish what a crash or a full disk cut off: before anything is kept in this run.
    pub(super) fn recover_unsaved(&self) {
        self.recover_kept();
        self.recover_noted();
    }

    fn recover_kept(&self) {
        let Ok(files) = std::fs::read_dir(&self.unsaved.dir) else { return };
        for file in files.flatten().map(|f| f.path()) {
            let has_data = file.with_extension("data").exists();
            let unfinished = file.extension().is_some_and(|e| e == "part");
            if unfinished || is_kind(&file, NOTE) && !has_data {
                let _ = std::fs::remove_file(&file);
            } else if is_kind(&file, "tmp") || is_kind(&file, ASIDE) {
                let _ = if has_data {
                    std::fs::rename(&file, file.with_extension(if is_kind(&file, ASIDE) { UNSURE } else { NOTE }))
                } else {
                    std::fs::remove_file(&file)
                };
            }
        }
    }

    /// Send every kept save again that is not waiting after a refusal.
    pub fn retry_unsaved(&self) {
        let _one = lock(&SENDING);
        // A drive that was turned off just now may have kept some more.
        self.kept_changed();
        let (unsure, unwanted) = (self.due_notes(UNSURE), self.due_notes(UNWANTED));
        // Out of reach is no refusal: they go up as soon as the server answers.
        if self.due_notes(NOTE).is_empty() && unsure.is_empty() && unwanted.is_empty() || self.backend.space().is_err()
        {
            return;
        }
        for (file, note) in unsure {
            self.look_again(file, &note);
        }
        for (file, note) in unwanted {
            self.delete_unwanted(file, &note);
        }
        for (file, _) in self.due_notes(NOTE) {
            // As it is by now: it may have been renamed or deleted while the ones before it were sent.
            let Some(note) = Note::read(&file) else { continue };
            match self.send_unsaved(&note, &file.with_extension("data")) {
                Ok(made) => {
                    let wanted = match self.end_sent(&file, &note, made.as_ref()) {
                        Some(wanted) => wanted,
                        None => {
                            log::info!("[drive] {} was renamed meanwhile and is sent again", note.path);
                            if let Some((id, version)) = made {
                                self.trash_upload(&file, note, id, version);
                            }
                            continue;
                        }
                    };
                    // Deleted here, or saved anew, while it was on its way.
                    if let Some((id, version)) = made.filter(|_| !wanted) {
                        log::info!("[drive] {} is no longer wanted", note.path);
                        self.trash_upload(&file, note, id, version);
                    } else {
                        log::info!("[drive] {} is saved now", note.path);
                    }
                    lock(&self.unsaved.latest).retain(|_, kept| *kept != file);
                    lock(&self.unsaved.refused).remove(&file);
                }
                Err(err) => {
                    log::warn!("[drive] {} still cannot be saved: {err}", note.path);
                    self.wait_longer(file);
                }
            }
        }
    }

    pub(super) fn wait_longer(&self, file: PathBuf) {
        let mut refused = lock(&self.unsaved.refused);
        let times = refused.get(&file).map_or(1, |(times, _)| times + 1);
        let wait = (RETRY * 2u32.saturating_pow(times)).min(LONGEST_WAIT);
        refused.insert(file, (times, Instant::now() + wait));
    }

    /// Whether the file now at `path` is a kept save whose upload has not been answered yet.
    pub(super) fn is_arriving(&self, path: &str) -> bool {
        lock(&self.unsaved.arriving).as_deref().is_some_and(|arriving| paths::same_name(arriving, path))
    }

    pub(super) fn is_at(&self, id: &str, path: &str) -> bool {
        self.invalidate_all();
        self.resolve(path).ok().flatten().is_some_and(|node| node.id.as_deref() == Some(id))
    }

    /// Move the upload `id` of the save kept in `file` to the trash. That is noted first, until
    /// it worked: the app may be closed at any moment.
    fn trash_upload(&self, file: &Path, note: Note, id: String, version: i64) {
        let file = file.with_extension(format!("{}.{UNWANTED}", uuid::Uuid::new_v4().simple()));
        let note = Note { account: self.account(), id: Some(id), version, ..note };
        if let Err(err) = write_synced(&file, &note.text()) {
            log::warn!("[drive] could not note that {} is not wanted: {err}", note.path);
        }
        self.delete_unwanted(file, &note);
    }

    fn delete_unwanted(&self, file: PathBuf, note: &Note) {
        let delete = |id: &str| {
            let _one = self.id_lock(id);
            match self.backend.current_version(id)? {
                Some(version) if version == note.version => self.backend.delete(id),
                // Saved over since, so it holds what someone wants.
                _ => Ok(()),
            }
        };
        if let Some(Err(err)) = note.id.as_deref().map(delete) {
            log::warn!("[drive] {} is not wanted any more but still on the server: {err}", note.path);
            return self.wait_longer(file);
        }
        let _ = std::fs::remove_file(&file);
        lock(&self.unsaved.refused).remove(&file);
        self.invalidate_all();
    }

    /// Over the file it was opened from while that is unchanged, wherever that is by now,
    /// else beside what is there. The id and version of the item it had to make, if any.
    fn send_unsaved(&self, note: &Note, data: &Path) -> Result<Option<(String, i64)>, String> {
        let name = self.to_server_name(paths::leaf(&note.path));
        let parent_path = paths::parent(&note.path).unwrap_or_else(|| paths::ROOT.into());
        let mut newer = None;
        if let Some(id) = &note.id {
            self.keep_backup(id)?;
            match self.send_over(id, &name, data, sync_plan::base(note.version)) {
                Err(err) if err == CONFLICT => newer = Some(id.clone()),
                Err(err) if err == GONE => {}
                replaced => {
                    self.note_sent(&path_now(note, data), id, note.version, replaced?);
                    self.invalidate(&parent_path);
                    return Ok(None);
                }
            }
        }
        let look = || self.resolve(&parent_path).map(|p| p.filter(|p| p.is_folder)).map_err(|e| e.to_string());
        let mut parent = look()?;
        if parent.is_none() {
            // Its folder may be in the middle of a rename here: after that the note says where it
            // is, and a new listing has it.
            let still = self.unsaved.renames.write();
            self.invalidate_all();
            parent = look()?;
            let now = Note::read(&data.with_extension(NOTE)).filter(|now| now.path != note.path);
            drop(still);
            if parent.is_none()
                && let Some(now) = now
            {
                return self.send_unsaved(&now, data);
            }
        }
        if parent.is_none() {
            log::warn!("[drive] the folder of {} is gone; it goes to the top folder", note.path);
        }
        let folder = if parent.is_some() { parent_path } else { paths::ROOT.into() };
        let parent = parent.and_then(|p| p.id);
        let _turn = self.send_kept_at(&note.path).ok_or("it is being saved anew")?;
        let there = match newer {
            None => {
                let found = self.find_child(parent.as_deref(), paths::leaf(&note.path), false);
                found.map_err(|e| e.to_string())?.map(|found| found.id)
            }
            newer => newer,
        };
        let from = (note.id.as_deref().unwrap_or_default(), note.version);
        let is_empty = || data.metadata().is_ok_and(|m| m.len() == 0);
        let made = if let Some(there) = there {
            if note.id.is_none() && is_empty() {
                // A new file that was never written holds nothing worth a conflicted copy.
                self.invalidate(&folder);
                return Ok(None);
            }
            if let Some(now) = Note::read(&data.with_extension(NOTE)).filter(|now| now.path != note.path) {
                // Renamed here while the folder was listed: that is another file then.
                drop(_turn);
                return self.send_unsaved(&now, data);
            }
            // Renamed away here before this was written, it is what this is a save of.
            let is_it = lock(&self.hidden).get(&paths::key(&note.path)).is_some_and(|hidden| hidden.id == there);
            let base = (is_it && note.id.is_none() && note.version != 0).then_some(note.version);
            if let Some(base) = base {
                self.note_kept_of(&data.with_extension(NOTE), &there, base)?;
            }
            self.unhide(&note.path);
            let over = there.clone();
            let from = base.map_or(from, |base| (over.as_str(), base));
            let saved = match base {
                Some(base) => self.save_over(&there, parent.as_deref(), &name, data, sync_plan::base(base))?,
                None => self.save_apart(&there, None, parent.as_deref(), &name, data)?,
            };
            match saved {
                Saved::There(id, version) => {
                    self.note_saved(&note.path, 0, from, (&id, version), true);
                    self.note_arrived(note, data, &id, version);
                    None
                }
                Saved::Copy(id, version) => Some((id, version)),
            }
        } else {
            *lock(&self.unsaved.arriving) = Some(note.path.clone());
            let made = self.send_new(parent.as_deref(), &name, data);
            if let Ok((id, version)) = &made {
                // Saved again here, it is no one else's file.
                self.note_saved(&path_now(note, data), 0, from, (id, *version), true);
                self.note_arrived(note, data, id, *version);
            }
            *lock(&self.unsaved.arriving) = None;
            Some(made?)
        };
        self.invalidate(&folder);
        Ok(made)
    }

    /// Keep sending what could not be saved, for as long as the drive is mounted.
    pub fn keep_retrying(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.recover_unsaved();
        let spawned = std::thread::Builder::new().name("cloud-drive-retry".into()).spawn(move || {
            let mut retried: Option<Instant> = None;
            while let Some(core) = core.upgrade() {
                if retried.is_none_or(|at| at.elapsed() >= RETRY) {
                    core.account();
                    core.retry_put_back();
                    core.retry_unsaved();
                    retried = Some(Instant::now());
                }
                core.send_empties();
                drop(core);
                std::thread::sleep(TICK);
            }
        });
        if let Err(err) = spawned {
            log::warn!("[drive] failed saves will not be sent again: {err}");
        }
    }
}
