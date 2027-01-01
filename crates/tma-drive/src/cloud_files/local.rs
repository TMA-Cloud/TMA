//! The local side of the sync root: reading folders without downloading
//! anything, and creating or updating placeholders.

use std::path::{Path, PathBuf};

use jiff::Timestamp;

use crate::backend::Entry;
use crate::cloud_files::cfapi::{self, FileId, FileTime, Handle, Metadata, NewPlaceholder, Pin, Update};
use crate::core::Node;
use crate::sync_plan::{self, Contents, Local, Stamp};

/// 100 ns ticks between 1601 (Windows) and 1970 (Unix).
const EPOCH_DIFF_MS: i64 = 11_644_473_600_000;

pub fn file_time(at: Timestamp) -> FileTime {
    (at.as_millisecond() + EPOCH_DIFF_MS).max(0) * 10_000
}

/// A listing node as a planner entry; the root and local-only nodes have no id.
pub fn entry(node: &Node) -> Option<Entry> {
    Some(Entry {
        id: node.id.clone()?,
        name: node.name.clone(),
        is_folder: node.is_folder,
        size: node.size,
        modified: node.modified,
        accessed: node.accessed,
        version: node.version,
        editor: node.editor.clone(),
    })
}

fn metadata(entry: &Entry) -> Metadata {
    let written = file_time(entry.modified);
    Metadata {
        folder: entry.is_folder,
        size: entry.size,
        written,
        accessed: entry.accessed.map(file_time).unwrap_or(written),
        // Someone else is editing it: Office then opens it read-only.
        read_only: entry.editor.is_some(),
    }
}

/// A placeholder for a server item: no contents until opened, folders listed when browsed.
/// None for a name Windows cannot hold.
pub fn placeholder(entry: &Entry) -> Option<NewPlaceholder> {
    NewPlaceholder::new(&entry.name, metadata(entry), Stamp::of(entry).encode())
}

pub fn create(dir: &Path, entry: &Entry) -> std::io::Result<()> {
    let item = placeholder(entry).ok_or_else(|| std::io::Error::other("not a name Windows can hold"))?;
    cfapi::create(dir, &[item])
}

/// What a placeholder knows: its stamp, whether it still matches the server,
/// and (for a folder) whether its contents are on disk.
fn known(state: Option<cfapi::State>) -> (Option<Stamp>, bool, bool) {
    match state {
        // What a program appends leaves the synced mark on, but counts as changed.
        Some(s) => (Stamp::decode(&s.identity), s.in_sync && s.changed == 0, !s.partial),
        // A plain folder made here is always on disk.
        None => (None, false, true),
    }
}

fn is_synced(path: &Path) -> std::io::Result<bool> {
    Ok(known(cfapi::state(path)?).1)
}

/// The server file a placeholder stands for, as stamped on it.
pub fn stamp(path: &Path) -> Option<Stamp> {
    known(cfapi::state(path).ok()?).0
}

pub struct Folder {
    pub items: Vec<Local>,
    /// Items another app has open; left alone until it lets go.
    pub busy: Vec<String>,
    /// Subfolders whose contents are on disk.
    pub populated: Vec<PathBuf>,
    /// Items marked in Explorer to be kept here or freed, where that is still to be done.
    pub pinned: Vec<PathBuf>,
}

/// The item at `path` as `read` finds it in its folder; `None` when it is gone or cannot be read now.
pub fn look(path: &Path) -> Option<Local> {
    let name = path.file_name()?.to_str()?.to_string();
    let is_dir = std::fs::symlink_metadata(path).ok()?.is_dir();
    let (stamp, in_sync, _) = known(cfapi::state(path).ok()?);
    Some(Local { name, is_dir, stamp, in_sync })
}

/// A local folder's items, read without downloading or listing anything new.
pub fn read(dir: &Path) -> std::io::Result<Folder> {
    let mut folder = Folder { items: Vec::new(), busy: Vec::new(), populated: Vec::new(), pinned: Vec::new() };
    for item in std::fs::read_dir(dir)?.flatten() {
        let Ok(name) = item.file_name().into_string() else { continue };
        let Ok(meta) = item.metadata() else { continue };
        let is_dir = meta.is_dir();
        let path = item.path();
        match cfapi::state(&path) {
            Ok(state) => {
                if state.as_ref().is_some_and(|s| s.pin == Pin::Free || s.pin == Pin::Keep && s.partial) {
                    folder.pinned.push(path.clone());
                }
                let (stamp, in_sync, populated) = known(state);
                if is_dir && populated {
                    folder.populated.push(path);
                }
                folder.items.push(Local { name, is_dir, stamp, in_sync });
            }
            Err(_) => folder.busy.push(name),
        }
    }
    Ok(folder)
}

/// Do `work` on a file that may be read-only: nothing opens it for writing until that is off.
fn while_writable(path: &Path, work: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    if !is_read_only(path) {
        return work();
    }
    make_writable(path)?;
    let done = work();
    set_read_only(path, true)?;
    done
}

/// Make a folder made here a placeholder for its new server copy. A program may have it open, as
/// Windows does while something is moved into it.
pub fn adopt_folder(path: &Path, stamp: &Stamp) -> std::io::Result<()> {
    let id = cfapi::file_id(path)?;
    adopt_opened(Handle::open(path, true, false)?, id, path, stamp)
}

/// Windows did not ask the drive about a rename until now: the server's folder of that name is
/// not to be the one that has just left it.
pub(super) fn adopt_opened(mut folder: Handle, id: FileId, path: &Path, stamp: &Stamp) -> std::io::Result<()> {
    convert(&mut folder, stamp)?;
    if cfapi::file_id(path).is_ok_and(|now| now == id) {
        return Ok(());
    }
    forget_stamp(&mut folder)?;
    Err(std::io::Error::other("renamed meanwhile"))
}

/// The same for a file, whose contents the server has as they were `before`.
pub fn adopt(path: &Path, stamp: &Stamp, before: &Snapshot) -> std::io::Result<()> {
    while_writable(path, || convert(&mut open_as(path, before)?, stamp))
}

/// Open a file that is still as it was `before`. No program can change it while this is open:
/// asked any earlier, a save made right after would pass for one that the server has.
fn open_as(path: &Path, before: &Snapshot) -> std::io::Result<Handle> {
    let placeholder = Handle::open(path, true, true)?;
    if snapshot(path) != *before {
        return Err(std::io::Error::other("changed here meanwhile"));
    }
    Ok(placeholder)
}

/// Drop the contents of a file marked for that in Explorer, if the server has them all and no
/// program has it open. The mark goes, so it stays here again once it is opened.
pub fn free(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        // What is saved there from now on is to stay.
        return Handle::open(path, true, false)?.set_pin(Pin::Unset);
    }
    while_writable(path, || {
        let mut placeholder = Handle::open(path, true, true)?;
        // Only now, as no program can change it any more.
        let state = cfapi::state(path)?;
        if state.as_ref().is_some_and(|s| !s.partial) && std::fs::metadata(path)?.len() > 0 {
            if !known(state).1 {
                return Err(std::io::Error::other("it is still to be sent"));
            }
            placeholder.update(&Update { if_in_sync: true, dehydrate: true, ..Default::default() })?;
        }
        placeholder.set_pin(Pin::Unset)
    })
}

/// Download a file without a program opening it.
pub fn download(path: &Path) -> std::io::Result<()> {
    Handle::open(path, false, false)?.download()
}

fn convert(placeholder: &mut Handle, stamp: &Stamp) -> std::io::Result<()> {
    let blob = stamp.encode();
    if placeholder.convert(&blob).is_err() {
        // Already a placeholder (an earlier attempt converted it): just restamp it. What was
        // changed is counted anew only if the synced mark was off, and appending leaves it on.
        placeholder.update(&Update { identity: Some(&blob), mark_not_in_sync: true, ..Default::default() })?;
        placeholder.mark_in_sync()?;
    }
    Ok(())
}

/// Mark a folder the engine filled itself as listed, so it opens while the app is closed.
pub fn mark_listed(path: &Path) -> std::io::Result<()> {
    Handle::open(path, true, false)?.update(&Update { listed: true, ..Default::default() })
}

/// Follow a rename made on the server. Windows takes the rename for a local change,
/// so a copy that was in sync is marked so again; it would otherwise upload as an edit.
pub fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let is_dir = from.is_dir();
    let before = snapshot(from);
    let in_sync = is_synced(from)?;
    cfapi::rename_to_free(from, to)?;
    if in_sync && is_dir {
        cfapi::mark_in_sync(to)?;
    } else if in_sync && let Err(err) = open_as(to, &before).and_then(|mut file| file.mark_in_sync()) {
        // Found to hold no edit when its folder is looked at.
        log::debug!("[drive] {} is marked synced later: {err}", to.display());
    }
    Ok(())
}

/// Mark a copy synced again if it still holds what was synced. False if it does not.
pub fn mark_unedited(path: &Path, synced: Option<u64>) -> std::io::Result<bool> {
    let before = snapshot(path);
    if !is_unedited(path, synced) {
        return Ok(false);
    }
    while_writable(path, || open_as(path, &before)?.mark_in_sync())?;
    Ok(true)
}

/// Whether a copy that is not in sync still holds what was synced (see `sync_plan::is_unedited`),
/// `synced` being the size of the version it stands for, if the server still has that.
fn is_unedited(path: &Path, synced: Option<u64>) -> bool {
    let (Ok(meta), Ok(Some(state))) = (std::fs::metadata(path), cfapi::state(path)) else { return false };
    let copy = Contents {
        changed: state.changed,
        size: meta.len(),
        downloaded: !state.partial,
        read_only: meta.permissions().readonly(),
    };
    sync_plan::is_unedited(copy, synced)
}

/// Whether a file is read-only, as one someone else is editing: Windows puts nothing in its place.
pub fn is_read_only(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().readonly())
}

/// Whether Windows can put another file in the place of `path`, which it refuses while any
/// program has that open. It asks the drive before it finds out.
pub fn replaceable(path: &Path) -> bool {
    match keep_closed(path) {
        Ok(_) => true,
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

/// No program can open the file while the result is open, only delete or rename it. Fails while
/// one has it open.
fn keep_closed(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const SHARE_DELETE: u32 = 0x4;
    std::fs::OpenOptions::new().access_mode(DELETE).share_mode(SHARE_DELETE).open(path)
}

pub(super) fn set_read_only(path: &Path, read_only: bool) -> std::io::Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    if permissions.readonly() == read_only {
        return Ok(());
    }
    permissions.set_readonly(read_only);
    std::fs::set_permissions(path, permissions)
}

/// Clear the read-only mark (someone else editing) so the placeholder opens for writing;
/// the metadata written next sets it again if they still are.
fn make_writable(path: &Path) -> std::io::Result<()> {
    set_read_only(path, false)
}

/// Point a placeholder at a newer server copy and drop the stale local contents.
pub fn refresh(path: &Path, entry: &Entry) -> std::io::Result<()> {
    if !entry.is_folder && !is_synced(path)? {
        return Err(std::io::Error::other("changed here meanwhile"));
    }
    make_writable(path)?;
    let mut placeholder = Handle::open(path, true, true)?;
    if entry.is_folder {
        return placeholder.update(&synced_as(entry, &Stamp::of(entry).encode()));
    }
    // Only now, as no program can change it any more.
    if !is_synced(path)? {
        return Err(std::io::Error::other("changed here meanwhile"));
    }
    point_at(&mut placeholder, path, entry)
}

/// Drop a synced file's contents, then give it the server copy's size and stamp. Windows
/// refuses a new size together with dropping the contents of a file that was downloaded
/// ("The parameter is incorrect"), which left it on the old version for good; given
/// the new size alone, its next download overran the old size ("The cloud operation is invalid").
/// A file made here that got shorter then read as zeros, until its contents were dropped once
/// more. Its stamp comes last, so a refresh that got cut off is done again.
/// Windows also refuses to drop what is always kept on this device: marked so again after it,
/// it is downloaded anew.
fn point_at(placeholder: &mut Handle, path: &Path, entry: &Entry) -> std::io::Result<()> {
    if !cfapi::state(path)?.is_some_and(|s| s.pin == Pin::Keep) {
        return replace_contents(placeholder, entry);
    }
    placeholder.set_pin(Pin::Unset)?;
    let done = replace_contents(placeholder, entry);
    placeholder.set_pin(Pin::Keep)?;
    done
}

fn replace_contents(placeholder: &mut Handle, entry: &Entry) -> std::io::Result<()> {
    let drop = Update { if_in_sync: true, dehydrate: true, ..Default::default() };
    placeholder.update(&drop)?;
    placeholder.update(&Update {
        metadata: Some(metadata(entry)),
        if_in_sync: true,
        mark_in_sync: true,
        ..Default::default()
    })?;
    placeholder.update(&Update { identity: Some(&Stamp::of(entry).encode()), mark_in_sync: true, ..drop })
}

/// The server copy's metadata and stamp, in sync, if nothing changed it here meanwhile.
fn synced_as<'a>(entry: &Entry, blob: &'a [u8]) -> Update<'a> {
    Update {
        metadata: Some(metadata(entry)),
        identity: Some(blob),
        if_in_sync: true,
        mark_in_sync: true,
        ..Default::default()
    }
}

/// Make a synced file read-only while someone else edits it, or writable again.
/// Only the attribute changes, which keeps it in sync; updating placeholder metadata would download it.
pub fn mark_editor(path: &Path, entry: &Entry) -> std::io::Result<()> {
    set_read_only(path, entry.editor.is_some())
}

/// Throw away a local edit already kept elsewhere (a conflicted copy), as it was `before`: the
/// placeholder points at the server copy again, in sync, contents dropped.
pub fn revert(path: &Path, entry: &Entry, before: &Snapshot) -> std::io::Result<()> {
    make_writable(path)?;
    // Not the server's version yet: cut off before the contents are dropped, it is refreshed later.
    let blob = Stamp { version: sync_plan::OUTDATED, ..Stamp::of(entry) }.encode();
    let mut placeholder = open_as(path, before)?;
    // An app that saved by writing a new file left a plain file: make it a placeholder again.
    let _ = placeholder.convert(&blob);
    // The edit is kept elsewhere: mark the file synced so its contents may be dropped.
    placeholder.update(&Update { identity: Some(&blob), mark_in_sync: true, ..Default::default() })?;
    point_at(&mut placeholder, path, entry)
}

/// As `revert`, for an edit whose file `id` is in another folder on the server now: marked synced,
/// it is removed here like any other that is gone. Not if it is no longer as it was `before`.
pub fn give_up(path: &Path, id: &str, before: &Snapshot) -> std::io::Result<()> {
    adopt(path, &Stamp { id: id.to_string(), version: sync_plan::OUTDATED }, before)
}

/// Remove what the server no longer has, keeping anything changed or made here.
/// Returns whether everything went.
pub fn remove_synced(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return true };
    if !meta.is_dir() {
        // Until it is gone no program can write to it.
        let Ok(_closed) = keep_closed(path) else { return false };
        return is_synced(path).unwrap_or(false) && std::fs::remove_file(path).is_ok();
    }
    // A folder never browsed holds nothing on disk; listing it would only download its children.
    if !cfapi::is_populated(path) && std::fs::remove_dir(path).is_ok() {
        return true;
    }
    let mut all = true;
    if let Ok(items) = std::fs::read_dir(path) {
        for item in items.flatten() {
            all &= remove_synced(&item.path());
        }
    }
    all && std::fs::remove_dir(path).is_ok()
}

/// Whether a program holds this downloaded file open for writing, refusing other
/// writers, as Excel does with a workbook it shows. Asking to read while refusing
/// writers fails exactly then; a placeholder not downloaded is never open.
pub fn held_open(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ_DELETE: u32 = 0x1 | 0x4;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    if cfapi::state(path).is_ok_and(|s| s.is_some_and(|s| s.partial)) {
        return false;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_DELETE)
        .open(path)
        .is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

/// Whether a file or folder is a placeholder of the drive (not one made here and not yet uploaded).
pub fn is_placeholder(path: &Path) -> bool {
    cfapi::state(path).is_ok_and(|s| s.is_some())
}

/// Forget the server copy a placeholder stood for, so its folder uploads again.
/// The identity is never left empty: an empty one would leave the old stamp in place.
pub fn unstamp(path: &Path) -> std::io::Result<()> {
    forget_stamp(&mut Handle::open(path, true, false)?)
}

fn forget_stamp(placeholder: &mut Handle) -> std::io::Result<()> {
    placeholder.update(&Update { identity: Some(Stamp::UNSTAMPED), mark_not_in_sync: true, ..Default::default() })
}

/// Which file it is, its size and write time, to tell whether it changed while uploading.
pub type Snapshot = Option<(u64, std::time::SystemTime, FileId)>;

pub fn snapshot(path: &Path) -> Snapshot {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?, cfapi::file_id(path).ok()?))
}
