//! Saves the server did not take: out of reach, out of space, or refused. Their
//! contents stay on this computer, with a note of where they belong, and are sent
//! again until they arrive, also after the app was closed.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::handle::State;
use super::{Core, Node, lock};
use crate::backend::{CONFLICT, GONE};
use crate::{paths, sync_plan};

const RETRY: Duration = Duration::from_secs(30);
/// A save that was refused, not just undelivered, waits twice as long each time, up to this.
const LONGEST_WAIT: Duration = Duration::from_secs(3600);

/// What is written beside a kept file: its account, server id, the content version it
/// started from and its drive path, a line each. The path is last, as it may hold anything.
struct Note {
    account: String,
    id: Option<String>,
    version: i64,
    path: String,
}

impl Note {
    fn text(&self) -> String {
        format!("{}\n{}\n{}\n{}", self.account, self.id.as_deref().unwrap_or_default(), self.version, self.path)
    }

    fn read(file: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(file).ok()?;
        let mut parts = text.splitn(4, '\n');
        let (account, id) = (parts.next()?.to_string(), parts.next()?);
        Some(Self {
            account,
            id: (!id.is_empty()).then(|| id.to_string()),
            version: parts.next()?.parse().ok()?,
            path: parts.next()?.to_string(),
        })
    }
}

/// The saves the server did not take.
pub(super) struct Unsaved {
    dir: PathBuf,
    /// The last one of each path, until the file is read from the server again.
    latest: Mutex<HashMap<String, PathBuf>>,
    /// Those that were refused: how often, and when they may go again.
    refused: Mutex<HashMap<PathBuf, (u32, Instant)>>,
    /// Held while notes are dropped, moved, or done with after an upload: one or the other.
    settling: Mutex<()>,
}

impl Unsaved {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, latest: Mutex::default(), refused: Mutex::default(), settling: Mutex::default() }
    }
}

/// One at a time, also while a drive that was just turned off still sends its last ones.
static SENDING: Mutex<()> = Mutex::new(());

/// Whether `path` is `root` or inside it. Names that differ only by case are different files here.
fn is_in(path: &str, root: &str) -> bool {
    path.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// A name for a kept save. They are sent in the order of their names, so each sorts after the
/// one before it, also within a millisecond or after the clock was set back.
pub(super) fn new_name() -> String {
    static LAST: Mutex<i64> = Mutex::new(0);
    let mut last = lock(&LAST);
    *last = jiff::Timestamp::now().as_millisecond().max(*last + 1);
    format!("{:013}-{}", *last, uuid::Uuid::new_v4().simple())
}

/// Make a folder only its owner may open.
fn create_private(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)
}

/// The note of a save that is to be sent.
const NOTE: &str = "txt";
/// The note of one that arrived after its file was deleted, and is to go to the trash.
const UNWANTED: &str = "del";
/// The note of one whose file is being deleted: neither sent nor dropped until that is done.
const ASIDE: &str = "aside";
/// The note of one whose file may be deleted: the server did not say so.
const UNSURE: &str = "unsure";

fn is_kind(file: &Path, kind: &str) -> bool {
    file.extension().is_some_and(|e| e == kind)
}

fn write_synced(file: &Path, text: &str) -> std::io::Result<()> {
    let mut out = std::fs::File::create(file)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()
}

/// Move a file, also to another disk; there it gets its name once it is whole.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to).or_else(|_| {
        let part = to.with_extension("part");
        std::fs::copy(from, &part)?;
        // Windows syncs only what is open for writing.
        std::fs::OpenOptions::new().write(true).open(&part)?.sync_all()?;
        std::fs::rename(&part, to)?;
        std::fs::remove_file(from)
    })
}

/// Files renamed in `dir` keep their new names through a power cut.
fn sync_names(dir: &Path) -> std::io::Result<()> {
    if cfg!(unix) { std::fs::File::open(dir)?.sync_all() } else { Ok(()) }
}

fn remove(note: &Path) {
    // The contents first: a note alone is dropped later, contents alone would stay for ever.
    for kind in ["data", NOTE, ASIDE, UNSURE] {
        let _ = std::fs::remove_file(note.with_extension(kind));
    }
}

impl Core {
    /// Keep failed saves in `dir` instead of beside the open files: they may be the only copy.
    pub fn keep_in(mut self, dir: PathBuf) -> Self {
        self.unsaved.dir = dir;
        self
    }

    /// Who the kept saves belong to. Until the server has said so once, they are marked
    /// as this run's, which no other account can then send as its own.
    fn account(&self) -> String {
        if let Some(account) = self.account.get() {
            return account.clone();
        }
        match self.backend.account() {
            Ok(account) => self.account.get_or_init(|| account).clone(),
            Err(_) => self.run.clone(),
        }
    }

    /// Every note of a save of this account's.
    fn notes(&self) -> Vec<(PathBuf, Note)> {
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

    /// Set a closed file's contents aside after its upload failed. `synced` says that they
    /// are known to be on the disk.
    pub(super) fn keep_unsaved(&self, state: &mut State, synced: bool) {
        let Some(staged) = state.local.take() else { return };
        let Node { id, version, path, .. } = state.node.clone();
        let note = Note { account: self.account(), id, version, path };
        let file = self.unsaved.dir.join(new_name()).with_extension(NOTE);
        let draft = file.with_extension("tmp");
        // The note is complete before the contents move, and counts once they are there.
        let kept = create_private(&self.unsaved.dir)
            .and_then(|()| write_synced(&draft, &note.text()))
            .and_then(|()| move_file(&staged, &file.with_extension("data")))
            .and_then(|()| std::fs::rename(&draft, &file))
            .and_then(|()| sync_names(&self.unsaved.dir));
        match kept {
            Ok(()) if synced => log::warn!("[drive] {} is kept on this computer and will be sent again", note.path),
            Ok(()) => log::error!("[drive] {} will be sent again, but this computer's disk may not hold it", note.path),
            Err(err) => {
                log::error!("[drive] could not keep {} from {}: {err}", note.path, staged.display());
                return;
            }
        }
        // An app that saves again without reading again saves all it had: the earlier one is in it.
        // It goes once the new one can't be lost any more.
        if let Some(earlier) = lock(&self.unsaved.latest).insert(note.path, file)
            && synced
        {
            remove(&earlier);
        }
    }

    /// A save arrived. If it was all the app has, it holds what was kept of the file before.
    pub(super) fn saved(&self, state: &mut State) {
        let path = &state.node.path;
        self.untrack_empty(path);
        // An empty new file is not sent over one that has contents, so it ends nothing.
        let sent = state.local.as_ref().and_then(|p| std::fs::metadata(p).ok()).is_some_and(|m| m.len() > 0);
        if std::mem::take(&mut state.whole)
            && sent
            && let Some(earlier) = lock(&self.unsaved.latest).remove(path)
        {
            remove(&earlier);
        }
    }

    /// The file's contents were read from the server, so its next save will not hold what is kept here.
    pub(super) fn read_again(&self, path: &str) {
        lock(&self.unsaved.latest).remove(path);
    }

    /// Finish what a crash or a full disk cut off: before anything is kept in this run.
    pub(super) fn recover_unsaved(&self) {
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

    /// Deleted here, with all it holds: its kept saves must not bring it back.
    /// Whether there were any.
    pub fn drop_unsaved(&self, root: &str) -> bool {
        let kept = self.set_aside(root);
        let any = !kept.is_empty();
        self.settle(kept, true);
        any
    }

    /// Stop sending the kept saves of `root` and all it holds, until `settle` is told what came of it.
    pub(super) fn set_aside(&self, root: &str) -> Vec<PathBuf> {
        let _one = lock(&self.unsaved.settling);
        let mut kept: Vec<PathBuf> =
            self.notes().into_iter().filter(|(_, note)| is_in(&note.path, root)).map(|(file, _)| file).collect();
        for file in &mut kept {
            let aside = file.with_extension(ASIDE);
            match std::fs::rename(&*file, &aside) {
                Ok(()) => *file = aside,
                Err(err) => log::warn!("[drive] could not set a kept save aside: {err}"),
            }
        }
        kept
    }

    /// Drop what was set aside once its file is `deleted`; else find out later what came of that.
    pub(super) fn settle(&self, kept: Vec<PathBuf>, deleted: bool) {
        if deleted {
            lock(&self.unsaved.latest).retain(|_, last| !kept.iter().any(|file| file.with_extension(NOTE) == *last));
        }
        let _one = lock(&self.unsaved.settling);
        for file in kept {
            if deleted {
                remove(&file);
            } else if file.exists()
                && let Err(err) = std::fs::rename(&file, file.with_extension(UNSURE))
            {
                log::warn!("[drive] a kept save is sent again only after a restart: {err}");
            }
        }
    }

    /// The server did not say whether it deleted the file of `note`: drop the save if that is
    /// gone, and send it if not.
    fn look_again(&self, file: PathBuf, note: &Note) {
        let there = match &note.id {
            Some(id) => self.backend.current_version(id).map(|version| version.is_some()),
            // The server never had it, so it can't tell, and this may be the only copy.
            None => Ok(true),
        };
        let _one = lock(&self.unsaved.settling);
        let done = match there {
            Ok(true) if file.exists() => std::fs::rename(&file, file.with_extension(NOTE)).map_err(|e| e.to_string()),
            Ok(true) => Ok(()),
            Ok(false) => {
                log::info!("[drive] {} was deleted, and its kept save with it", note.path);
                remove(&file);
                Ok(())
            }
            Err(err) => Err(err),
        };
        match done {
            Ok(()) => _ = lock(&self.unsaved.refused).remove(&file),
            Err(err) => {
                log::warn!("[drive] cannot tell whether {} is deleted: {err}", note.path);
                self.wait_longer(file);
            }
        }
    }

    /// Renamed or moved here: its kept saves go along, and those of what it replaced are dropped.
    pub(super) fn move_unsaved(&self, from: &str, to: &str) {
        self.drop_unsaved(to);
        lock(&self.unsaved.latest).retain(|path, _| !is_in(path, from));
        let _one = lock(&self.unsaved.settling);
        for (file, mut note) in self.notes().into_iter().filter(|(_, note)| is_in(&note.path, from)) {
            note.path.replace_range(..from.len(), to);
            let draft = file.with_extension("new");
            let moved = write_synced(&draft, &note.text()).and_then(|()| std::fs::rename(&draft, &file));
            if let Err(err) = moved {
                log::warn!("[drive] a kept save of {} still goes by its old name: {err}", note.path);
            }
        }
    }

    /// Send every kept save again that is not waiting after a refusal.
    pub fn retry_unsaved(&self) {
        let _one = lock(&SENDING);
        let due = |file: &Path| lock(&self.unsaved.refused).get(file).is_none_or(|(_, next)| *next <= Instant::now());
        let of = |kind| self.notes_of(kind).into_iter().filter(|(file, _)| due(file)).collect::<Vec<_>>();
        let (unsure, unwanted) = (of(UNSURE), of(UNWANTED));
        // Out of reach is no refusal: they go up as soon as the server answers.
        if of(NOTE).is_empty() && unsure.is_empty() && unwanted.is_empty() || self.backend.space().is_err() {
            return;
        }
        for (file, note) in unsure {
            self.look_again(file, &note);
        }
        for (file, note) in unwanted {
            self.delete_unwanted(file, &note);
        }
        for (file, _) in of(NOTE) {
            // As it is by now: it may have been renamed or deleted while the ones before it were sent.
            let Some(note) = Note::read(&file) else { continue };
            match self.send_unsaved(&note, &file.with_extension("data")) {
                Ok(made) => {
                    if let Some((id, version)) = &made
                        && let Some(now) = Note::read(&file).filter(|now| now.path != note.path)
                        && !self.is_at(id, &now.path)
                    {
                        log::info!("[drive] {} was renamed meanwhile and is sent again", note.path);
                        self.trash_upload(&file, note, id.clone(), *version);
                        continue;
                    }
                    let wanted = {
                        let _one = lock(&self.unsaved.settling);
                        let wanted = file.exists();
                        // Also when its file is being deleted: that has the contents now.
                        if wanted || made.is_none() {
                            remove(&file);
                        }
                        wanted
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

    fn wait_longer(&self, file: PathBuf) {
        let mut refused = lock(&self.unsaved.refused);
        let times = refused.get(&file).map_or(1, |(times, _)| times + 1);
        let wait = (RETRY * 2u32.saturating_pow(times)).min(LONGEST_WAIT);
        refused.insert(file, (times, Instant::now() + wait));
    }

    fn is_at(&self, id: &str, path: &str) -> bool {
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
        let mut there = false;
        if let Some(id) = &note.id {
            match self.backend.replace(id, &name, data, sync_plan::base(note.version)) {
                Ok(_) => {
                    self.invalidate(&parent_path);
                    return Ok(None);
                }
                Err(err) if err == CONFLICT => there = true,
                Err(err) if err == GONE => {}
                Err(err) => return Err(err),
            }
        }
        let parent = self.resolve(&parent_path).map_err(|e| e.to_string())?.filter(|p| p.is_folder);
        if parent.is_none() {
            log::warn!("[drive] the folder of {} is gone; it goes to the top folder", note.path);
        }
        let folder = if parent.is_some() { parent_path } else { paths::ROOT.into() };
        let parent = parent.and_then(|p| p.id);
        there |=
            self.find_child(parent.as_deref(), paths::leaf(&note.path), false).map_err(|e| e.to_string())?.is_some();
        let made = if there {
            self.save_beside(parent.as_deref(), &name, data)?
        } else {
            self.backend.upload(parent.as_deref(), &name, data)?
        };
        self.invalidate(&folder);
        Ok(Some(made))
    }

    /// Keep sending what could not be saved, for as long as the drive is mounted.
    pub fn keep_retrying(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.recover_unsaved();
        let spawned = std::thread::Builder::new().name("cloud-drive-retry".into()).spawn(move || {
            while let Some(core) = core.upgrade() {
                core.account();
                core.retry_unsaved();
                drop(core);
                std::thread::sleep(RETRY);
            }
        });
        if let Err(err) = spawned {
            log::warn!("[drive] failed saves will not be sent again: {err}");
        }
    }
}
