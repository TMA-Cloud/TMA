use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use jiff::Timestamp;

use super::*;
use crate::backend::{Backend, BackendResult, CONFLICT, Entry, GONE, Lock, Space};

/// parent, name, is_folder, bytes
type Item = (Option<String>, String, bool, Vec<u8>);

#[derive(Default)]
pub(crate) struct Mock {
    items: Mutex<HashMap<String, Item>>,
    next: Mutex<u32>,
    uploads: Mutex<u32>,
    /// Content versions, raised by every replace (1 when absent), as the server keeps them.
    versions: Mutex<HashMap<String, i64>>,
    /// An item the next listing leaves out, as a listing taken just before it was made would.
    hide_once: Mutex<Option<String>>,
    /// Edit locks by id: who holds each ("me" for this drive).
    locks: Mutex<HashMap<String, String>>,
    /// What was deleted, for `restore`.
    trash: Mutex<HashMap<String, Item>>,
    /// Refuses whatever changes a file while set, as a server out of reach or out of space does.
    failing: std::sync::atomic::AtomicBool,
    /// Runs once an upload has arrived, before the drive hears of it.
    pub(crate) uploaded: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs before an upload or a replace takes effect.
    pub(crate) sending: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once a replace has arrived, before the drive hears of it.
    pub(crate) replaced: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs before a download starts.
    pub(crate) downloading: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once an item is in the trash, before the drive hears of it.
    pub(crate) deleted: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once a listing was made, before the drive hears of it.
    listed: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once an item is renamed, before the drive hears of it.
    renamed: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// How long replacing a file takes.
    pub(crate) replacing: Mutex<std::time::Duration>,
    /// No listing is answered while set.
    list_fails: std::sync::atomic::AtomicBool,
    /// What replacing a file's contents is answered with while set.
    replace_fails: Mutex<Option<String>>,
    /// The next upload or replace arrives, but its answer does not.
    lost: Mutex<bool>,
    download_fails: std::sync::atomic::AtomicBool,
    /// The time of the file that was sent last.
    sent_at: Mutex<Option<Timestamp>>,
}

impl Mock {
    /// Run a hook, once.
    fn run(hook: &Mutex<Option<Box<dyn FnOnce() + Send>>>) {
        let hook = hook.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(crate) fn fail(&self, on: bool) {
        self.failing.store(on, Ordering::Relaxed);
    }

    /// The answer to what has just arrived.
    fn answer<T>(&self, answer: T) -> BackendResult<T> {
        if std::mem::take(&mut *self.lost.lock().unwrap()) { Err("no answer".into()) } else { Ok(answer) }
    }

    fn up(&self) -> BackendResult<()> {
        if self.failing.load(Ordering::Relaxed) { Err("no answer".into()) } else { Ok(()) }
    }

    fn id(&self) -> String {
        let mut n = self.next.lock().unwrap();
        *n += 1;
        format!("id{n}")
    }

    pub(crate) fn find(&self, parent: Option<&str>, name: &str) -> Option<String> {
        self.items.lock().unwrap().iter().find(|(_, v)| v.0.as_deref() == parent && v.1 == name).map(|(k, _)| k.clone())
    }

    fn version(&self, id: &str) -> i64 {
        self.versions.lock().unwrap().get(id).copied().unwrap_or(1)
    }

    pub(crate) fn bytes(&self, id: &str) -> Vec<u8> {
        self.items.lock().unwrap().get(id).map(|v| v.3.clone()).unwrap_or_default()
    }
}

impl Backend for Mock {
    fn list(&self, parent: Option<&str>) -> BackendResult<Vec<Entry>> {
        if self.list_fails.load(Ordering::Relaxed) {
            return Err("no answer".into());
        }
        let hidden = self.hide_once.lock().unwrap().take();
        let listed = self
            .items
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, v)| v.0.as_deref() == parent && hidden.as_deref() != Some(k.as_str()))
            .map(|(k, v)| Entry {
                id: k.clone(),
                name: v.1.clone(),
                is_folder: v.2,
                size: v.3.len() as u64,
                modified: Timestamp::now(),
                accessed: None,
                version: self.version(k),
                editor: self.locks.lock().unwrap().get(k).filter(|h| *h != "me").cloned(),
            })
            .collect();
        Self::run(&self.listed);
        Ok(listed)
    }
    fn download(&self, id: &str, dest: &Path) -> BackendResult<()> {
        Self::run(&self.downloading);
        if self.download_fails.load(Ordering::Relaxed) {
            return Err("no answer".into());
        }
        if !self.items.lock().unwrap().contains_key(id) {
            return Err(GONE.into());
        }
        std::fs::write(dest, self.bytes(id)).map_err(|e| e.to_string())
    }
    fn download_with(&self, id: &str, sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send)) -> BackendResult<()> {
        sink(&self.bytes(id))
    }
    fn upload(&self, parent: Option<&str>, name: &str, src: &Path) -> BackendResult<(String, i64)> {
        Self::run(&self.sending);
        self.up()?;
        *self.uploads.lock().unwrap() += 1;
        let id = self.id();
        let data = std::fs::read(src).map_err(|e| e.to_string())?;
        *self.sent_at.lock().unwrap() = times::of(&src.metadata().map_err(|e| e.to_string())?);
        let mut items = self.items.lock().unwrap();
        // The server gives a name that is taken a number.
        let there: Vec<_> = items.values().filter(|i| i.0.as_deref() == parent).map(|i| i.1.clone()).collect();
        let name = tma_core::names::first_free(name, there.iter().map(String::as_str), true);
        items.insert(id.clone(), (parent.map(String::from), name, false, data));
        drop(items);
        Self::run(&self.uploaded);
        self.answer((id, 1))
    }
    fn replace(&self, id: &str, _name: &str, src: &Path, base: Option<i64>) -> BackendResult<i64> {
        Self::run(&self.sending);
        let takes = *self.replacing.lock().unwrap();
        std::thread::sleep(takes);
        self.up()?;
        if let Some(err) = self.replace_fails.lock().unwrap().clone() {
            return Err(err);
        }
        if base.is_some_and(|b| b != self.version(id)) {
            return Err(CONFLICT.into());
        }
        let data = std::fs::read(src).map_err(|e| e.to_string())?;
        self.items.lock().unwrap().get_mut(id).ok_or(GONE)?.3 = data;
        let next = self.version(id) + 1;
        self.versions.lock().unwrap().insert(id.to_string(), next);
        Self::run(&self.replaced);
        self.answer(next)
    }
    fn mkdir(&self, parent: Option<&str>, name: &str) -> BackendResult<String> {
        // As the server: a live sibling's name, in any case, is refused.
        let taken = self
            .items
            .lock()
            .unwrap()
            .values()
            .any(|v| v.0.as_deref() == parent && v.1.to_lowercase() == name.to_lowercase());
        if taken {
            return Err("An item with this name is already here".into());
        }
        let id = self.id();
        self.items.lock().unwrap().insert(id.clone(), (parent.map(String::from), name.into(), true, Vec::new()));
        Ok(id)
    }
    fn rename(&self, id: &str, name: &str) -> BackendResult<()> {
        self.up()?;
        self.items.lock().unwrap().get_mut(id).ok_or("missing")?.1 = name.into();
        Self::run(&self.renamed);
        Ok(())
    }
    fn move_to(&self, id: &str, parent: Option<&str>) -> BackendResult<()> {
        self.items.lock().unwrap().get_mut(id).ok_or("missing")?.0 = parent.map(String::from);
        Ok(())
    }
    fn current_version(&self, id: &str) -> BackendResult<Option<i64>> {
        self.up()?;
        Ok(self.items.lock().unwrap().contains_key(id).then(|| self.version(id)))
    }
    fn delete(&self, id: &str) -> BackendResult<()> {
        self.up()?;
        if let Some(item) = self.items.lock().unwrap().remove(id) {
            self.trash.lock().unwrap().insert(id.to_string(), item);
        }
        Self::run(&self.deleted);
        // The answer may still get lost.
        self.up()
    }
    fn restore(&self, id: &str) -> BackendResult<()> {
        self.up()?;
        let item = self.trash.lock().unwrap().remove(id).ok_or(GONE)?;
        self.items.lock().unwrap().insert(id.to_string(), item);
        Ok(())
    }
    fn account(&self) -> BackendResult<String> {
        Ok("ada".into())
    }
    fn space(&self) -> BackendResult<Space> {
        Ok(Space { used: 10, total: None })
    }
    fn save_only(&self) -> BackendResult<bool> {
        Ok(false)
    }
    fn lock(&self, id: &str) -> BackendResult<Lock> {
        let mut locks = self.locks.lock().unwrap();
        match locks.get(id) {
            Some(holder) if holder != "me" => Ok(Lock::Busy(holder.clone())),
            _ => {
                locks.insert(id.to_string(), "me".into());
                Ok(Lock::Held)
            }
        }
    }
    fn unlock(&self, id: &str) -> BackendResult<()> {
        self.locks.lock().unwrap().retain(|k, h| k != id || h != "me");
        Ok(())
    }
}

pub(crate) fn setup() -> (Arc<Mock>, Core, tempdir::Dir) {
    let mock = Arc::new(Mock::default());
    let dir = tempdir::Dir::new();
    let core = Core::new(mock.clone(), dir.0.clone(), true).unwrap();
    (mock, core, dir)
}

pub(crate) mod tempdir {
    pub struct Dir(pub std::path::PathBuf);
    impl Dir {
        pub fn new() -> Self {
            let p = std::env::temp_dir().join(format!("tma-drive-test-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

pub(crate) fn save(core: &Core, path: &str, data: &[u8]) {
    let h = core.create(path, false).unwrap();
    core.write(&h, 0, data, false, false).unwrap();
    core.cleanup(&h);
    core.close(&h);
}

#[test]
fn create_write_uploads_once() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"hello");
    let id = mock.find(None, "a.txt").unwrap();
    assert_eq!(mock.bytes(&id), b"hello");
    assert_eq!(*mock.uploads.lock().unwrap(), 1);
    // Reading back goes through a fresh download.
    let h = core.open("\\a.txt").unwrap();
    let mut buf = [0u8; 16];
    let n = core.read(&h, 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"hello");
    assert_eq!(core.read(&h, 5, &mut buf), Err(FsError::EndOfFile));
}

#[test]
fn empty_create_stays_local_until_written() {
    let (mock, core, _d) = setup();
    let h = core.create("\\new.docx", false).unwrap();
    core.cleanup(&h);
    core.close(&h);
    assert!(mock.find(None, "new.docx").is_none());
    // The placeholder is listed, and writing to it uploads it.
    let node = core.resolve("\\new.docx").unwrap().unwrap();
    assert!(node.id.is_none());
    let h = core.open("\\new.docx").unwrap();
    core.write(&h, 0, b"doc", false, false).unwrap();
    core.cleanup(&h);
    assert_eq!(mock.bytes(&mock.find(None, "new.docx").unwrap()), b"doc");
}

#[test]
fn saving_again_replaces_instead_of_duplicating() {
    let (mock, core, _d) = setup();
    save(&core, "\\r.txt", b"one");
    core.invalidate_all();
    save(&core, "\\r.txt", b"two");
    assert_eq!(mock.list(None).unwrap().len(), 1);
    assert_eq!(mock.bytes(&mock.find(None, "r.txt").unwrap()), b"two");
}

#[test]
fn temp_then_rename_over_existing() {
    // Word and Excel save to a temporary name, then rename over the original.
    let (mock, core, _d) = setup();
    save(&core, "\\report.docx", b"v1");
    let id = mock.find(None, "report.docx").unwrap();
    save(&core, "\\~WRD0001.tmp", b"v2");
    core.rename("\\~WRD0001.tmp", "\\report.docx").unwrap();
    let entries = mock.list(None).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "report.docx");
    assert_eq!(entries[0].id, id, "the document keeps its id");
    assert_eq!(mock.bytes(&entries[0].id), b"v2");
}

/// The app hears that a save failed, and what it wrote is kept and goes up later.
#[test]
fn a_save_that_fails_is_reported_and_kept() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"first");
    let id = mock.find(None, "a.txt").unwrap();
    mock.fail(true);
    for (path, data) in [("\\a.txt", b"second"), ("\\b.txt", b"newone")] {
        let h = core.open(path).or_else(|_| core.create(path, false)).unwrap();
        core.write(&h, 0, data, false, false).unwrap();
        assert!(matches!(core.flush(&h), Err(FsError::Io(_))), "{path}: close() must not report success");
        core.cleanup(&h);
        core.close(&h);
    }
    core.retry_unsaved();
    assert_eq!(mock.bytes(&id), b"first");

    // The app was closed before the server came back; another account's saves are not ours to send.
    mock.fail(false);
    let kept = dir.0.join("unsaved");
    std::fs::write(kept.join("other.txt"), "bob\n\n0\n\\c.txt").unwrap();
    std::fs::write(kept.join("other.data"), b"bob's").unwrap();
    let again = Core::new(mock.clone(), dir.0.clone(), true).unwrap();
    again.retry_unsaved();
    assert_eq!(mock.bytes(&id), b"second");
    assert_eq!(mock.bytes(&mock.find(None, "b.txt").unwrap()), b"newone");
    assert_eq!(names(&mock), ["a.txt", "b.txt"]);
    assert_eq!(std::fs::read_dir(&kept).unwrap().count(), 2, "only the other account's is left");
}

#[test]
fn a_kept_save_never_overwrites_a_newer_one() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"first");
    let id = mock.find(None, "a.txt").unwrap();
    core.invalidate_all();
    let h = core.open("\\a.txt").unwrap();
    core.write(&h, 0, b"mine!", false, false).unwrap();
    mock.fail(true);
    core.cleanup(&h);
    core.close(&h);
    mock.fail(false);
    someone_else_saves(&mock, &id, b"theirs");
    core.retry_unsaved();
    assert_eq!(mock.bytes(&id), b"theirs");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"mine!"[..]));
}

fn read(core: &Core, path: &str) -> Vec<u8> {
    let h = core.open(path).unwrap();
    let mut buf = [0u8; 64];
    let read = match core.read(&h, 0, &mut buf) {
        Err(FsError::EndOfFile) => 0,
        read => read.unwrap(),
    };
    core.cleanup(&h);
    core.close(&h);
    buf[..read].to_vec()
}

/// Write to a file, new or there already, as an app that opens it for each save does.
fn save_again(core: &Core, path: &str, data: &[u8], read: bool) {
    let h = core.open(path).or_else(|_| core.create(path, false)).unwrap();
    if read {
        core.read(&h, 0, &mut [0; 64]).unwrap();
    }
    core.overwrite(&h).unwrap();
    core.write(&h, 0, data, false, false).unwrap();
    core.cleanup(&h);
    core.close(&h);
}

fn kept(dir: &tempdir::Dir) -> usize {
    std::fs::read_dir(dir.0.join("unsaved")).map_or(0, |d| d.count() / 2)
}

/// Fifty autosaves while the server refuses are one document, not fifty conflicted copies of it.
#[test]
fn the_newest_kept_save_of_a_file_wins() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    core.invalidate_all();
    mock.fail(true);
    for data in [b"one", b"two", b"six"] {
        save_again(&core, "\\a.txt", data, false);
    }
    assert_eq!(kept(&dir), 1);
    // Read again, it shows the server's contents: what is saved now does not hold the kept edits.
    save_again(&core, "\\a.txt", b"new", true);
    assert_eq!(kept(&dir), 2);
    mock.fail(false);
    core.retry_unsaved();
    assert_eq!(mock.bytes(&id), b"six");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"new"[..]));
}

#[test]
fn saves_kept_in_the_same_millisecond_stay_in_order() {
    let names: Vec<String> = (0..1000).map(|_| super::notes::new_name()).collect();
    assert!(names.is_sorted());
}

#[test]
fn a_kept_save_follows_its_file() {
    let (mock, core, dir) = setup();
    let folder = mock.mkdir(None, "Work").unwrap();
    for name in ["kept", "gone", "away"] {
        save(&core, &format!("\\Work\\{name}.txt"), b"v1");
    }
    core.invalidate_all();
    mock.fail(true);
    for name in ["kept", "gone", "away", "new"] {
        save_again(&core, &format!("\\Work\\{name}.txt"), name.as_bytes(), false);
    }
    mock.fail(false);
    let h = core.open("\\Work\\gone.txt").unwrap();
    core.delete(&h).unwrap();
    core.close(&h);
    core.rename("\\Work", "\\Job").unwrap();
    // Renamed on the server as well, which the drive has not heard of.
    mock.rename(&folder, "Elsewhere").unwrap();
    core.invalidate_all();
    core.retry_unsaved();
    let parent = Some(folder.as_str());
    assert_eq!(mock.bytes(&mock.find(parent, "kept.txt").unwrap()), b"kept");
    assert_eq!(mock.bytes(&mock.find(parent, "away.txt").unwrap()), b"away");
    assert!(mock.find(parent, "gone.txt").is_none() && mock.find(None, "gone.txt").is_none(), "deleted stays deleted");
    assert_eq!(mock.bytes(&mock.find(None, "new.txt").unwrap()), b"new", "its folder is not to be found");
    assert_eq!(kept(&dir), 0);
}

/// An app that empties a file and writes it anew has saved all there is: nothing older goes up later.
#[test]
fn a_save_that_arrives_ends_the_kept_one() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    core.invalidate_all();
    mock.fail(true);
    for path in ["\\a.txt", "\\new.txt"] {
        save_again(&core, path, b"old", false);
    }
    assert_eq!(kept(&dir), 2);
    mock.fail(false);
    for path in ["\\a.txt", "\\new.txt"] {
        save_again(&core, path, b"new", false);
    }
    assert_eq!(kept(&dir), 0);
    core.retry_unsaved();
    assert_eq!(names(&mock), ["a.txt", "new.txt"]);
}

/// A program that still has the file open from before did not see the kept edits, so they stay.
#[test]
fn a_kept_save_outlives_a_save_that_does_not_hold_it() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    core.invalidate_all();
    let other = core.open("\\a.txt").unwrap();
    core.write(&other, 0, b"other", false, false).unwrap();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine!", false);
    mock.fail(false);
    core.cleanup(&other);
    core.close(&other);
    assert_eq!(kept(&dir), 1);
    core.retry_unsaved();
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"mine!"[..]));
}

#[test]
fn a_kept_save_survives_every_kind_of_rename() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    let empty = core.create("\\empty.txt", false).unwrap();
    core.cleanup(&empty);
    core.close(&empty);
    core.invalidate_all();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine", false);
    save_again(&core, "\\empty.txt", b"full", false);
    mock.fail(false);
    core.rename("\\a.txt", "\\a.txt").unwrap();
    core.rename("\\empty.txt", "\\named.txt").unwrap();
    core.retry_unsaved();
    assert_eq!(mock.bytes(&id), b"mine", "renamed to its own name");
    assert_eq!(names(&mock), ["a.txt", "named.txt"], "not on the server yet when it was renamed");
}

/// Deleted here while its kept save was on the way: what arrived is taken back.
#[test]
fn a_file_deleted_while_it_is_sent_stays_deleted() {
    let (mock, core, dir) = setup();
    let core = Arc::new(core);
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine", false);
    mock.fail(false);
    let deleting = core.clone();
    *mock.uploaded.lock().unwrap() = Some(Box::new(move || {
        assert!(deleting.drop_unsaved(&deleting.going("\\a.txt", None)));
    }));
    core.retry_unsaved();
    assert_eq!((names(&mock).len(), kept(&dir)), (0, 0));
}

/// The disk could not say that the new contents are on it, so what was kept before stays too.
#[test]
fn a_doubtful_save_does_not_replace_a_kept_one() {
    let (mock, core, dir) = setup();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"safe", false);
    let h = core.create("\\a.txt", false).unwrap();
    core.write(&h, 0, b"doubtful", false, false).unwrap();
    core.keep_unsaved(&mut h.state.lock().unwrap(), 0, None, false);
    assert_eq!(kept(&dir), 2);
}

/// The kept save may go up at the very moment its file is deleted.
#[test]
fn a_kept_save_does_not_outlive_its_file() {
    let (mock, core, dir) = setup();
    let core = Arc::new(core);
    save(&core, "\\a.txt", b"v1");
    core.invalidate_all();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine", false);
    mock.fail(false);
    let sending = core.clone();
    *mock.deleted.lock().unwrap() = Some(Box::new(move || sending.retry_unsaved()));
    delete(&core, "\\a.txt");
    core.retry_unsaved();
    assert_eq!((names(&mock).len(), kept(&dir)), (0, 0));
}

/// What arrived after its file was deleted goes to the trash, if need be after a restart.
#[test]
fn an_unwanted_upload_is_deleted_in_the_end() {
    let (mock, core, dir) = setup();
    let core = Arc::new(core);
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine", false);
    mock.fail(false);
    let (deleting, server) = (core.clone(), mock.clone());
    *mock.uploaded.lock().unwrap() = Some(Box::new(move || {
        assert!(deleting.drop_unsaved(&deleting.going("\\a.txt", None)));
        server.fail(true);
    }));
    core.retry_unsaved();
    assert_eq!(names(&mock), ["a.txt"], "the server did not answer");
    mock.fail(false);
    let restarted = Core::new(mock.clone(), dir.0.clone(), true).unwrap();
    restarted.recover_unsaved();
    restarted.retry_unsaved();
    assert_eq!(names(&mock).len(), 0);
    assert_eq!(std::fs::read_dir(dir.0.join("unsaved")).unwrap().count(), 0);
}

/// Renamed while it goes up, or just before: it ends up under the new name, and only there.
#[test]
fn a_kept_save_renamed_while_it_is_sent_goes_by_its_new_name() {
    let (mock, core, dir) = setup();
    let core = Arc::new(core);
    core.create("\\Dir", true).unwrap();
    // An app creates it empty and writes it later, so the drive shows it already.
    let empty = core.create("\\a.txt", false).unwrap();
    core.cleanup(&empty);
    core.close(&empty);
    mock.fail(true);
    save_again(&core, "\\a.txt", b"first", false);
    std::thread::sleep(std::time::Duration::from_millis(2));
    save_again(&core, "\\Dir\\z.txt", b"second", false);
    mock.fail(false);
    let moving = core.clone();
    *mock.uploaded.lock().unwrap() = Some(Box::new(move || {
        moving.rename("\\a.txt", "\\b.txt").unwrap();
        moving.rename("\\Dir", "\\New").unwrap();
    }));
    core.retry_unsaved();
    core.retry_unsaved();
    assert_eq!((names(&mock), kept(&dir)), (vec!["New".into(), "b.txt".into()], 0));
    assert_eq!(mock.bytes(&mock.find(None, "b.txt").unwrap()), b"first");
    assert!(mock.find(mock.find(None, "New").as_deref(), "z.txt").is_some());
}

/// Saved again while an earlier save goes up: what is sent then may not go to the trash with it.
#[test]
fn a_save_over_an_upload_no_longer_wanted_stays() {
    for renamed in [false, true] {
        let (mock, core, dir) = setup();
        let core = Arc::new(core);
        let empty = core.create("\\a.txt", false).unwrap();
        core.cleanup(&empty);
        core.close(&empty);
        mock.fail(true);
        save_again(&core, "\\a.txt", b"older", false);
        mock.fail(false);
        let saving = core.clone();
        *mock.uploaded.lock().unwrap() = Some(Box::new(move || {
            if renamed {
                saving.rename("\\a.txt", "\\b.txt").unwrap();
            }
            save_again(&saving, "\\a.txt", b"newer", false);
        }));
        core.retry_unsaved();
        core.retry_unsaved();
        assert_eq!(names(&mock), if renamed { vec!["a.txt", "b.txt"] } else { vec!["a.txt"] });
        assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"newer");
        assert_eq!(std::fs::read_dir(dir.0.join("unsaved")).unwrap().count(), 0);
    }
}

/// The server did not delete the file, so its kept save is still all there is of the edits.
#[test]
fn a_refused_delete_keeps_the_kept_save() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    core.invalidate_all();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine", false);
    delete(&core, "\\a.txt");
    assert_eq!(kept(&dir), 1);
    mock.fail(false);
    core.retry_unsaved();
    assert_eq!((mock.bytes(&id), kept(&dir)), (b"mine".to_vec(), 0));
}

/// Saved whole after a refused delete: the older kept save is in it, as without the delete.
#[test]
fn a_save_after_a_refused_delete_ends_the_kept_one() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    core.invalidate_all();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"older", false);
    delete(&core, "\\a.txt");
    mock.fail(false);
    save_again(&core, "\\a.txt", b"newer", false);
    core.retry_unsaved();
    assert_eq!((names(&mock), kept(&dir)), (vec!["a.txt".into()], 0));
}

/// The file was deleted, but the app was killed, or the answer lost, before it knew.
#[test]
fn a_deleted_file_does_not_come_back() {
    for killed in [false, true] {
        let (mock, core, dir) = setup();
        save(&core, "\\a.txt", b"v1");
        core.invalidate_all();
        mock.fail(true);
        save_again(&core, "\\a.txt", b"mine", false);
        mock.fail(false);
        let (server, at) = (mock.clone(), dir.0.clone());
        *mock.deleted.lock().unwrap() = Some(Box::new(move || {
            if killed {
                let restarted = Core::new(server, at, true).unwrap();
                restarted.recover_unsaved();
                restarted.retry_unsaved();
            } else {
                server.fail(true);
            }
        }));
        delete(&core, "\\a.txt");
        mock.fail(false);
        core.retry_unsaved();
        assert_eq!((names(&mock).len(), kept(&dir)), (0, 0), "killed: {killed}");
    }
}

/// A folder missing under its old name may have been renamed elsewhere, so what was kept of a
/// new file in it, which the server never had, is sent whatever came of the delete.
#[test]
fn a_new_file_outlives_a_refused_delete_of_its_folder() {
    let (mock, core, dir) = setup();
    core.create("\\Dir", true).unwrap();
    mock.fail(true);
    save_again(&core, "\\Dir\\new.txt", b"mine", false);
    delete(&core, "\\Dir");
    mock.fail(false);
    mock.rename(&mock.find(None, "Dir").unwrap(), "Renamed").unwrap();
    core.retry_unsaved();
    assert_eq!((names(&mock), kept(&dir)), (vec!["Renamed".into(), "new.txt".into()], 0));
    assert_eq!(mock.bytes(&mock.find(None, "new.txt").unwrap()), b"mine");
}

/// Killed before the unwanted upload was in the trash, the app still knows of it.
#[test]
fn an_unwanted_upload_is_noted_before_it_is_deleted() {
    let (mock, core, dir) = setup();
    let core = Arc::new(core);
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine", false);
    mock.fail(false);
    let (deleting, server, unsaved) = (core.clone(), mock.clone(), dir.0.join("unsaved"));
    let noted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = noted.clone();
    *mock.uploaded.lock().unwrap() = Some(Box::new(move || {
        assert!(deleting.drop_unsaved(&deleting.going("\\a.txt", None)));
        *server.deleted.lock().unwrap() = Some(Box::new(move || {
            let mut files = std::fs::read_dir(unsaved).unwrap().flatten();
            seen.store(files.any(|f| f.path().extension().is_some_and(|e| e == "del")), Ordering::Relaxed);
        }));
    }));
    core.retry_unsaved();
    assert!(noted.load(Ordering::Relaxed));
    assert_eq!(std::fs::read_dir(dir.0.join("unsaved")).unwrap().count(), 0);
}

/// Cut off between the steps of keeping or sending, nothing is forgotten and nothing is retried for ever.
#[test]
fn half_kept_saves_are_picked_up() {
    let (mock, core, dir) = setup();
    let unsaved = dir.0.join("unsaved");
    std::fs::create_dir_all(&unsaved).unwrap();
    std::fs::write(unsaved.join("1.tmp"), "ada\n\n0\n\\a.txt").unwrap();
    std::fs::write(unsaved.join("1.data"), b"mine").unwrap();
    std::fs::write(unsaved.join("2.txt"), "ada\n\n0\n\\sent.txt").unwrap();
    // Copied from another disk, and not to the end.
    std::fs::write(unsaved.join("3.tmp"), "ada\n\n0\n\\half.txt").unwrap();
    std::fs::write(unsaved.join("3.part"), b"ha").unwrap();
    core.recover_unsaved();
    core.retry_unsaved();
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"mine");
    assert_eq!(names(&mock), ["a.txt"]);
    assert_eq!(std::fs::read_dir(&unsaved).unwrap().count(), 0);
}

#[test]
fn a_refused_save_is_not_sent_every_time() {
    let (mock, core, dir) = setup();
    mock.fail(true);
    save_again(&core, "\\big.bin", b"too big", false);
    core.retry_unsaved();
    mock.fail(false);
    core.retry_unsaved();
    assert_eq!((names(&mock).len(), kept(&dir)), (0, 1), "it waits longer after each refusal");
}

/// A new file has a version too: one open file may be saved more than once.
#[test]
fn a_new_files_second_save_never_overwrites_someone_elses() {
    let (mock, core, _d) = setup();
    let h = core.create("\\new.txt", false).unwrap();
    core.write(&h, 0, b"one", false, false).unwrap();
    core.flush(&h).unwrap();
    let id = mock.find(None, "new.txt").unwrap();
    someone_else_saves(&mock, &id, b"theirs");
    core.write(&h, 0, b"two", false, false).unwrap();
    core.flush(&h).unwrap();
    assert_eq!(mock.bytes(&id), b"theirs");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"two"[..]));
}

/// What a conflicted copy is at says nothing about the file it stands beside.
#[test]
fn saving_a_conflicted_copy_again_never_lets_the_next_save_over_the_file() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.docx", b"v1");
    let id = mock.find(None, "a.docx").unwrap();
    core.invalidate_all();
    let h = core.open("\\a.docx").unwrap();
    core.write(&h, 0, b"mine 1", false, false).unwrap();
    someone_else_saves(&mock, &id, b"theirs");
    core.flush(&h).unwrap();
    core.write(&h, 0, b"mine 2", false, false).unwrap();
    core.flush(&h).unwrap();
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"mine 2"[..]));
    // An app that saves by renaming a new file over it goes by the version it was opened at.
    save(&core, "\\~WRD0001.tmp", b"mine 3");
    core.rename("\\~WRD0001.tmp", "\\a.docx").unwrap();
    assert_eq!(mock.bytes(&id), b"theirs");
}

/// close() on a copied descriptor flushes too, so one open file may be saved several times.
#[test]
fn flushing_sends_only_what_changed() {
    let (mock, core, _d) = setup();
    let h = core.create("\\log.txt", false).unwrap();
    core.flush(&h).unwrap();
    assert!(mock.find(None, "log.txt").is_none(), "an empty new file waits for its contents");
    core.write(&h, 0, b"one", false, false).unwrap();
    core.flush(&h).unwrap();
    core.flush(&h).unwrap();
    let id = mock.find(None, "log.txt").unwrap();
    assert_eq!(mock.version(&id), 1);
    core.write(&h, 3, b" two", false, false).unwrap();
    core.cleanup(&h);
    core.close(&h);
    assert_eq!(mock.bytes(&id), b"one two");
    assert_eq!(names(&mock), ["log.txt"]);

    // Refused once, the rest of the edits belong to the conflicted copy as well.
    core.invalidate_all();
    let h = core.open("\\log.txt").unwrap();
    core.write(&h, 0, b"ONE", false, false).unwrap();
    someone_else_saves(&mock, &id, b"theirs");
    core.flush(&h).unwrap();
    core.write(&h, 0, b"1", false, false).unwrap();
    core.cleanup(&h);
    assert_eq!(mock.bytes(&id), b"theirs");
    assert_eq!(names(&mock).len(), 2);
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"1NE two"[..]));
}

#[test]
fn a_failed_rename_leaves_what_it_would_have_replaced() {
    let (mock, core, _d) = setup();
    save(&core, "\\new.txt", b"new");
    save(&core, "\\old.txt", b"old");
    mock.fail(true);
    assert!(core.rename("\\new.txt", "\\old.txt").is_err());
    assert_eq!(names(&mock), ["new.txt", "old.txt"]);
}

fn delete(core: &Core, path: &str) {
    let h = core.open(path).unwrap();
    let _ = core.delete(&h);
    core.close(&h);
}

pub(crate) fn names(mock: &Mock) -> Vec<String> {
    let mut names: Vec<String> = mock.list(None).unwrap().into_iter().map(|e| e.name).collect();
    names.sort();
    names
}

/// The document renamed to a backup, the new copy written to `temp` and renamed
/// over it, then the backup deleted: how Word and Excel save.
fn office_save(core: &Core, doc: &str, backup: &str, temp: &str, data: &[u8]) {
    save(core, temp, data);
    core.rename(doc, backup).unwrap();
    assert!(core.resolve(doc).unwrap().is_none(), "the document is renamed away here");
    assert!(core.resolve(backup).unwrap().is_some());
    core.rename(temp, doc).unwrap();
    delete(core, backup);
}

#[test]
fn office_saves_keep_the_document_and_upload_no_scratch_files() {
    let (mock, core, _d) = setup();
    save(&core, "\\Roadmap.docx", b"v1");
    save(&core, "\\Contacts.csv", b"a");
    let (doc, csv) = (mock.find(None, "Roadmap.docx").unwrap(), mock.find(None, "Contacts.csv").unwrap());
    office_save(&core, "\\Roadmap.docx", "\\~WRL0001.tmp", "\\~WRD0000.tmp", b"v2");
    office_save(&core, "\\Contacts.csv", "\\B9EC1600", "\\A1B2C3D4", b"a,b");
    // A second save in a row behaves the same.
    office_save(&core, "\\Roadmap.docx", "\\~WRL0002.tmp", "\\~WRD0001.tmp", b"v3");
    assert_eq!(names(&mock), ["Contacts.csv", "Roadmap.docx"]);
    assert_eq!(mock.find(None, "Roadmap.docx").as_deref(), Some(doc.as_str()));
    assert_eq!(mock.find(None, "Contacts.csv").as_deref(), Some(csv.as_str()));
    assert_eq!(mock.bytes(&doc), b"v3");
    assert_eq!(mock.bytes(&csv), b"a,b");
    assert_eq!(*mock.uploads.lock().unwrap(), 2, "only the two documents were ever uploaded");
    assert!(core.resolve("\\~WRL0001.tmp").unwrap().is_none());
}

#[test]
fn libreoffice_saves_replace_in_place() {
    let (mock, core, _d) = setup();
    save(&core, "\\notes.odt", b"v1");
    let id = mock.find(None, "notes.odt").unwrap();
    save(&core, "\\lu12345.tmp", b"v2");
    assert!(mock.find(None, "lu12345.tmp").is_none(), "the temporary copy stays local");
    core.rename("\\lu12345.tmp", "\\lu67890.tmp").unwrap();
    assert!(mock.find(None, "lu67890.tmp").is_none(), "under another temporary name too");
    core.rename("\\lu67890.tmp", "\\notes.odt").unwrap();
    assert_eq!(names(&mock), ["notes.odt"]);
    assert_eq!(mock.bytes(&id), b"v2");
}

#[test]
fn backups_can_be_read_put_back_or_deleted_by_hand() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.docx", b"old");
    let id = mock.find(None, "a.docx").unwrap();
    // A save that gives up puts the backup back: nothing changes on the server.
    core.rename("\\a.docx", "\\~WRL0001.tmp").unwrap();
    let h = core.open("\\~WRL0001.tmp").unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(core.read(&h, 0, &mut buf), Ok(3));
    assert_eq!(&buf[..3], b"old");
    core.cleanup(&h);
    core.close(&h);
    core.rename("\\~WRL0001.tmp", "\\a.docx").unwrap();
    assert_eq!(names(&mock), ["a.docx"]);
    assert_eq!(core.resolve("\\a.docx").unwrap().and_then(|n| n.id), Some(id.clone()));
    // A file renamed to a scratch name by hand and then deleted is deleted.
    core.rename("\\a.docx", "\\a.tmp").unwrap();
    delete(&core, "\\a.tmp");
    assert!(mock.list(None).unwrap().is_empty());
}

#[test]
fn folders_are_reused_and_moves_work() {
    let (mock, core, _d) = setup();
    let a = core.create("\\Docs", true).unwrap();
    let b = core.create("\\Docs", true).unwrap();
    assert_eq!(a.node().id, b.node().id);
    save(&core, "\\x.txt", b"x");
    core.rename("\\x.txt", "\\Docs\\y.txt").unwrap();
    let docs = mock.find(None, "Docs").unwrap();
    assert!(mock.find(Some(&docs), "y.txt").is_some());
    // Over an empty folder that was looked into just now.
    core.create("\\Empty", true).unwrap();
    assert!(core.resolve("\\Empty\\y.txt").unwrap().is_none());
    core.rename("\\Docs", "\\Empty").unwrap();
    assert!(core.resolve("\\Empty\\y.txt").unwrap().is_some());
}

#[test]
fn save_only_refuses_reading_existing_files() {
    let (_mock, core, _d) = setup();
    save(&core, "\\s.txt", b"secret");
    core.deny_read.store(true, Ordering::Relaxed);
    let h = core.open("\\s.txt").unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(core.read(&h, 0, &mut buf), Err(FsError::AccessDenied));
    // FUSE and NFS honour the same exception for what TMA Cloud opened.
    core.allow_read("\\s.txt", std::time::Duration::from_secs(60));
    let h = core.open("\\s.txt").unwrap();
    assert_eq!(core.read(&h, 0, &mut buf), Ok(6));
}

#[test]
fn delete_and_non_empty_folder() {
    let (mock, core, _d) = setup();
    core.create("\\F", true).unwrap();
    save(&core, "\\F\\in.txt", b"1");
    let f = core.open("\\F").unwrap();
    assert_eq!(core.can_delete(&f), Err(FsError::NotEmpty));
    let file = core.open("\\F\\in.txt").unwrap();
    core.delete(&file).unwrap();
    assert!(mock.find(mock.find(None, "F").as_deref(), "in.txt").is_none());
}

#[test]
fn reserved_characters_round_trip() {
    let (mock, core, _d) = setup();
    mock.items.lock().unwrap().insert("q".into(), (None, "what?.txt".into(), false, b"q".to_vec()));
    let local = tma_core::names::server_to_windows("what?.txt");
    assert!(core.resolve(&format!("\\{local}")).unwrap().is_some());
}

#[test]
fn save_only_lets_through_what_tma_cloud_opened() {
    let (_mock, core, _dir) = setup();
    assert!(core.may_read(r"\Docs\a.txt"));
    core.deny_read.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(!core.may_read(r"\Docs\a.txt"));
    core.allow_read(r"\Docs", std::time::Duration::from_secs(60));
    assert!(core.may_read(r"\docs\A.txt"));
    assert!(core.may_read(r"\Docs"));
    assert!(!core.may_read(r"\Docs2\b.txt"));
    core.allow_read(r"\Old", std::time::Duration::ZERO);
    assert!(!core.may_read(r"\Old\c.txt"));
}

#[test]
fn drive_paths_use_windows_names() {
    let (_mock, core, dir) = setup();
    let local = |name: &str| tma_core::names::server_to_windows(name);
    let expected = format!(r"\{}\{}", local("Q1: plans"), local("a?.txt"));
    assert_eq!(core.local_path(&["Q1: plans".into()], "a?.txt").as_ref(), Some(&expected));
    assert_eq!(core.local_path(&[], "a.txt").as_deref(), Some(r"\a.txt"));
    // What the server says never leads out of the drive.
    let plain = Core::new(Arc::new(Mock::default()), dir.0.clone(), false).unwrap();
    for core in [&core, &plain] {
        assert_eq!(core.local_path(&[], "../../evil.sh"), None);
        assert_eq!(core.local_path(&["Docs/../..".into()], "a.txt"), None);
        assert_eq!(core.local_path(&["".into()], "a.txt"), None);
    }
    assert_eq!(plain.local_path(&["..".into()], "a.txt"), None);
    assert_eq!(plain.local_path(&[], r"..\..\evil.sh"), None);
}

fn folders_named(mock: &Mock, name: &str) -> usize {
    mock.items.lock().unwrap().values().filter(|v| v.2 && v.1.to_lowercase() == name.to_lowercase()).count()
}

#[test]
fn mkdir_reuses_a_folder_whatever_its_case() {
    let (mock, core, _d) = setup();
    mock.items.lock().unwrap().insert("old".into(), (None, "Äpfel".into(), true, Vec::new()));
    core.create("\\äpfel", true).unwrap();
    assert_eq!(folders_named(&mock, "äpfel"), 1);
}

#[test]
fn mkdir_after_a_stale_lookup_uses_the_existing_folder() {
    let (mock, core, _d) = setup();
    mock.items.lock().unwrap().insert("docs".into(), (None, "Docs".into(), true, Vec::new()));
    // The first lookup misses it; the server then refuses the name, and the second lookup finds it.
    *mock.hide_once.lock().unwrap() = Some("docs".into());
    core.create("\\Docs", true).unwrap();
    assert_eq!(folders_named(&mock, "docs"), 1);
}

/// Another person's save, straight to the server.
pub(crate) fn someone_else_saves(mock: &Mock, id: &str, data: &[u8]) {
    let tmp = std::env::temp_dir().join(format!("tma-other-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, data).unwrap();
    mock.replace(id, "other", &tmp, None).unwrap();
    let _ = std::fs::remove_file(&tmp);
}

fn conflicted_copy(mock: &Mock) -> Option<Vec<u8>> {
    let name = names(mock).into_iter().find(|n| n.contains("(conflicted copy "))?;
    Some(mock.bytes(&mock.find(None, &name)?))
}

#[test]
fn a_save_from_an_outdated_copy_is_kept_beside_the_newer_one() {
    // 15 October: one person saved twice, someone else saved in between from their
    // own copy, and the first person's second save vanished. Now neither is lost.
    let (mock, core, _d) = setup();
    save(&core, "\\sheet.xlsx", b"v1");
    let id = mock.find(None, "sheet.xlsx").unwrap();
    core.invalidate_all();
    let mine = core.open("\\sheet.xlsx").unwrap();
    core.write(&mine, 0, b"mine 1", false, false).unwrap();
    core.cleanup(&mine);
    assert_eq!(mock.bytes(&id), b"mine 1", "a save from the current copy lands");
    someone_else_saves(&mock, &id, b"theirs");
    core.write(&mine, 0, b"mine 2", false, false).unwrap();
    core.cleanup(&mine);
    core.close(&mine);
    assert_eq!(mock.bytes(&id), b"theirs", "the newer save is not overwritten");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"mine 2"[..]));
}

#[test]
fn saving_again_from_one_open_file_never_conflicts_with_itself() {
    let (mock, core, _d) = setup();
    save(&core, "\\sheet.xlsx", b"v1");
    let id = mock.find(None, "sheet.xlsx").unwrap();
    core.invalidate_all();
    let mine = core.open("\\sheet.xlsx").unwrap();
    for data in [b"save 1", b"save 2", b"save 3"] {
        core.write(&mine, 0, data, false, false).unwrap();
        core.cleanup(&mine);
    }
    core.close(&mine);
    assert_eq!(mock.bytes(&id), b"save 3");
    assert_eq!(conflicted_copy(&mock), None);
}

#[test]
fn an_office_save_over_a_newer_server_copy_becomes_a_conflicted_copy() {
    let (mock, core, _d) = setup();
    save(&core, "\\Roadmap.docx", b"v1");
    let id = mock.find(None, "Roadmap.docx").unwrap();
    core.invalidate_all();
    // Word opens the document, someone else saves, then Word saves its way.
    core.close(&core.open("\\Roadmap.docx").unwrap());
    someone_else_saves(&mock, &id, b"theirs");
    office_save(&core, "\\Roadmap.docx", "\\~WRL0001.tmp", "\\~WRD0000.tmp", b"mine");
    assert_eq!(mock.bytes(&id), b"theirs");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"mine"[..]));
}

#[test]
fn a_document_someone_else_is_editing_is_read_only() {
    let (mock, core, _d) = setup();
    save(&core, "\\Budget.xlsx", b"v1");
    let id = mock.find(None, "Budget.xlsx").unwrap();
    mock.locks.lock().unwrap().insert(id.clone(), "Sam".into());
    core.invalidate_all();
    let handle = core.open("\\Budget.xlsx").unwrap();
    assert_eq!(handle.node().editor.as_deref(), Some("Sam"));
    assert_eq!(core.write(&handle, 0, b"mine", false, false), Err(FsError::AccessDenied));
    core.close(&handle);
    assert_eq!(mock.bytes(&id), b"v1");
}

#[test]
fn an_open_office_document_is_locked_until_it_closes() {
    let (mock, core, _d) = setup();
    save(&core, "\\Budget.xlsx", b"v1");
    let id = mock.find(None, "Budget.xlsx").unwrap();
    core.invalidate_all();
    // Excel opens the document and leaves its owner file beside it.
    let owner = core.create("\\~$Budget.xlsx", false).unwrap();
    core.close(&owner);
    assert_eq!(mock.locks.lock().unwrap().get(&id).map(String::as_str), Some("me"));
    let owner = core.open("\\~$Budget.xlsx").unwrap();
    core.delete(&owner).unwrap();
    core.close(&owner);
    assert!(mock.locks.lock().unwrap().is_empty(), "closing the document frees it");
}

#[test]
fn a_file_held_for_a_running_program_stays_locked_until_every_program_exits() {
    let (mock, core, _d) = setup();
    save(&core, "\\notes.txt", b"v1");
    let id = mock.find(None, "notes.txt").unwrap();
    core.invalidate_all();
    let locked = || mock.locks.lock().unwrap().get(&id).cloned();
    assert_eq!(core.leases().hold(&id), None);
    assert_eq!(core.leases().hold(&id), None, "opened twice");
    assert_eq!(locked().as_deref(), Some("me"));
    // An owner file coming and going in the folder does not end the program's hold.
    core.close(&core.create("\\~$other.docx", false).unwrap());
    let owner = core.open("\\~$other.docx").unwrap();
    core.delete(&owner).unwrap();
    core.close(&owner);
    assert_eq!(locked().as_deref(), Some("me"));
    core.leases().let_go(&id);
    assert_eq!(locked().as_deref(), Some("me"), "the second program still has it");
    core.leases().let_go(&id);
    assert_eq!(locked(), None);
}

#[test]
fn a_file_someone_else_is_editing_is_not_held() {
    let (mock, core, _d) = setup();
    save(&core, "\\notes.txt", b"v1");
    let id = mock.find(None, "notes.txt").unwrap();
    mock.locks.lock().unwrap().insert(id.clone(), "Sam".into());
    assert_eq!(core.leases().hold(&id).as_deref(), Some("Sam"));
    core.leases().let_go(&id);
    assert_eq!(mock.locks.lock().unwrap().get(&id).map(String::as_str), Some("Sam"));
}

#[test]
fn a_change_elsewhere_keeps_listings_for_an_adapter_that_asks_what_changed() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"one");
    let root = core.resolve(crate::paths::ROOT).unwrap().unwrap();
    assert_eq!(core.children(&root).unwrap().len(), 1);
    let add =
        |id: &str, name: &str| mock.items.lock().unwrap().insert(id.into(), (None, name.into(), false, Vec::new()));
    // Without a change feed, any change elsewhere drops every listing.
    add("x1", "b.txt");
    let before = core.generation();
    core.changed_elsewhere();
    assert!(core.generation() > before);
    assert_eq!(core.children(&root).unwrap().len(), 2);
    // With one, the event only wakes the adapter, which drops the folders the feed names.
    core.follow_changes();
    add("x2", "c.txt");
    let before = core.generation();
    core.changed_elsewhere();
    assert!(core.generation() > before);
    assert_eq!(core.children(&root).unwrap().len(), 2, "still the cached listing");
    core.invalidate(crate::paths::ROOT);
    assert_eq!(core.children(&root).unwrap().len(), 3);
}

#[test]
fn volume_space_comes_from_the_account() {
    let (_mock, core, _dir) = setup();
    // No quota: a large synthetic volume, less what the account already uses.
    assert_eq!(core.space(), (1 << 50, (1 << 50) - 10));
}

mod arriving;
mod backups;
mod dates;
mod elsewhere;
mod failing;
mod interrupted;
mod named;
mod new_files;
mod stay_empty;
mod unseen;
