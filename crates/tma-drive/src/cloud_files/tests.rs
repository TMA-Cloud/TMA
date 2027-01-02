//! The sync loop's handling of a server that does not answer or moved on, against a server
//! in memory. The folder is an ordinary one, so nothing in it becomes a placeholder here.

mod cloud;
mod folders;
mod following;
mod names;
mod on_real_folders;
mod real;
mod replacing;
mod stress;
mod while_renaming;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tma_core::api::Changes;

use super::cfapi::{self, Refusal};
use super::local;
use super::renames::Renamed;
use super::saves::Saved;
use super::worker::{Shared, lock};
use crate::backend::{Backend, BackendResult, CONFLICT, Entry, GONE, Space};
use crate::core::Core;
use crate::core::tests::tempdir::Dir;
use crate::sync_plan::Stamp;

#[derive(Default)]
struct Server {
    /// Items by the folder they are in.
    items: Mutex<Vec<(Option<String>, Entry)>>,
    /// Folders whose listing gets no answer; `None` is the root.
    silent: Mutex<Vec<Option<String>>>,
    refuses_deletes: AtomicBool,
    /// Someone else saves over each file right after it arrives.
    raced: AtomicBool,
    listed: Mutex<Vec<Option<String>>>,
    /// Happens while the next listing is on its way.
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Happens once the next save arrived, before the drive hears of it.
    on_save: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// What every file holds; none can be read while this is empty.
    contents: Mutex<&'static str>,
    deleted: Mutex<Vec<String>>,
    changed: Mutex<Vec<Option<String>>>,
}

impl Server {
    fn add(&self, parent: Option<&str>, id: &str, is_folder: bool) {
        let entry = Entry {
            id: id.into(),
            name: id.into(),
            is_folder,
            size: 3,
            modified: jiff::Timestamp::UNIX_EPOCH,
            accessed: None,
            version: 5,
            editor: None,
        };
        self.items.lock().unwrap().push((parent.map(String::from), entry));
    }

    /// Add an item whose id is its name, or another one if that is taken; returns the id.
    fn make(&self, parent: Option<&str>, name: &str, is_folder: bool) -> String {
        let taken = self.items.lock().unwrap().iter().any(|(_, e)| e.id == name)
            || self.deleted.lock().unwrap().iter().any(|id| id == name);
        let id = if taken { format!("another {name}") } else { name.to_string() };
        self.add(parent, &id, is_folder);
        self.items.lock().unwrap().iter_mut().filter(|(_, e)| e.id == id).for_each(|(_, e)| e.name = name.into());
        id
    }

    fn silence(&self, folders: &[Option<&str>]) {
        *self.silent.lock().unwrap() = folders.iter().map(|f| f.map(String::from)).collect();
    }

    /// The items of a folder, as "name id".
    fn names(&self, parent: Option<&str>) -> Vec<String> {
        let items = self.items.lock().unwrap();
        items.iter().filter(|(p, _)| p.as_deref() == parent).map(|(_, e)| format!("{} {}", e.name, e.id)).collect()
    }

    fn save(&self, id: &str) -> i64 {
        let mut items = self.items.lock().unwrap();
        let entry = &mut items.iter_mut().find(|(_, e)| e.id == id).unwrap().1;
        entry.version += 1;
        entry.version
    }

    fn arrived(&self, id: &str, version: i64) -> i64 {
        if self.raced.load(Ordering::Relaxed) {
            self.save(id);
        }
        version
    }

    fn deleted(&self) -> Vec<String> {
        std::mem::take(&mut self.deleted.lock().unwrap())
    }

    fn listed(&self) -> Vec<Option<String>> {
        std::mem::take(&mut self.listed.lock().unwrap())
    }
}

impl Backend for Server {
    fn list(&self, parent: Option<&str>) -> BackendResult<Vec<Entry>> {
        let parent = parent.map(String::from);
        let meanwhile = self.meanwhile.lock().unwrap().take();
        if let Some(happens) = meanwhile {
            happens();
        }
        self.listed.lock().unwrap().push(parent.clone());
        if self.silent.lock().unwrap().contains(&parent) {
            return Err("no answer".into());
        }
        Ok(self.items.lock().unwrap().iter().filter(|(p, _)| *p == parent).map(|(_, e)| e.clone()).collect())
    }
    fn download(&self, _: &str, _: &Path) -> BackendResult<()> {
        Err("not here".into())
    }
    fn download_with(&self, _: &str, to: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send)) -> BackendResult<()> {
        let contents = *self.contents.lock().unwrap();
        if contents.is_empty() { Err("not here".into()) } else { to(contents.as_bytes()) }
    }
    fn upload(&self, parent: Option<&str>, name: &str, _: &Path) -> BackendResult<(String, i64)> {
        let id = self.make(parent, name, false);
        let version = self.arrived(&id, 5);
        Ok((id, version))
    }
    fn replace(&self, id: &str, _: &str, _: &Path, base: Option<i64>) -> BackendResult<i64> {
        let now = self.current_version(id)?.ok_or(GONE)?;
        if base.is_some_and(|base| base != now) {
            return Err(CONFLICT.into());
        }
        let version = self.save(id);
        let happens = self.on_save.lock().unwrap().take();
        if let Some(happens) = happens {
            happens();
        }
        Ok(self.arrived(id, version))
    }
    fn mkdir(&self, parent: Option<&str>, name: &str) -> BackendResult<String> {
        Ok(self.make(parent, name, true))
    }
    fn rename(&self, id: &str, name: &str) -> BackendResult<()> {
        let mut items = self.items.lock().unwrap();
        items.iter_mut().find(|(_, e)| e.id == id).ok_or(GONE)?.1.name = name.into();
        Ok(())
    }
    fn move_to(&self, id: &str, parent: Option<&str>) -> BackendResult<()> {
        let mut items = self.items.lock().unwrap();
        items.iter_mut().find(|(_, e)| e.id == id).ok_or(GONE)?.0 = parent.map(String::from);
        Ok(())
    }
    fn current_version(&self, id: &str) -> BackendResult<Option<i64>> {
        Ok(self.items.lock().unwrap().iter().find(|(_, e)| e.id == id).map(|(_, e)| e.version))
    }
    fn delete(&self, id: &str) -> BackendResult<()> {
        if self.refuses_deletes.load(Ordering::Relaxed) {
            return Err("not allowed".into());
        }
        self.items.lock().unwrap().retain(|(_, e)| e.id != id);
        self.deleted.lock().unwrap().push(id.into());
        Ok(())
    }
    fn restore(&self, _: &str) -> BackendResult<()> {
        Err("not here".into())
    }
    fn space(&self) -> BackendResult<Space> {
        Ok(Space::default())
    }
    fn save_only(&self) -> BackendResult<bool> {
        Ok(false)
    }
    fn changes(&self, _: Option<&str>) -> BackendResult<Changes> {
        let folders = std::mem::take(&mut *self.changed.lock().unwrap());
        Ok(Changes { cursor: "next".into(), folders, reset: false })
    }
}

/// A server holding the folder "sub" with "a.txt" in it, and the drive folder for it.
fn setup() -> (Arc<Server>, Shared, Dir) {
    let (server, dir) = (Arc::new(Server::default()), Dir::new());
    server.add(None, "sub", true);
    server.add(Some("sub"), "a.txt", false);
    let core = Core::new(server.clone(), dir.0.join("staging"), true).unwrap();
    let root = dir.0.join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    (server, Shared::new(Arc::new(core), root), dir)
}

fn deleted_ids(shared: &Shared) -> Vec<String> {
    lock(&shared.deletes).values().map(|d| d.id.clone()).collect()
}

/// Every wait is over.
fn hurry(shared: &Shared) {
    let mut deletes = lock(&shared.deletes);
    deletes.values_mut().for_each(|d| d.hurry());
}

#[test]
fn a_save_the_server_cannot_place_yet_is_sent_later() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    std::fs::write(sub.join("new.txt"), "x").unwrap();
    server.silence(&[None]);
    assert!(!shared.upload_folder(&sub), "no answer does not mean the folder is new");
    assert!(!shared.is_dirty(&shared.root));
    server.silence(&[]);
    shared.upload_folder(&sub);
    assert!(server.items.lock().unwrap().iter().any(|(p, e)| p.as_deref() == Some("sub") && e.id == "new.txt"));
}

#[test]
fn an_upload_is_noted_at_the_version_it_made() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    server.raced.store(true, Ordering::Relaxed);
    std::fs::write(sub.join("new.txt"), "x").unwrap();
    shared.upload_folder(&sub);
    assert_eq!(shared.synced_at(&sub.join("new.txt")), Some(("new.txt".into(), 5)), "a colleague made 6");
    // The next save, over a server file this time.
    lock(&shared.synced).insert(crate::paths::key(&sub.join("a.txt").to_string_lossy()), ("a.txt".into(), 5));
    std::fs::write(sub.join("a.txt"), "y").unwrap();
    shared.upload_folder(&sub);
    assert_eq!(shared.synced_at(&sub.join("a.txt")), Some(("a.txt".into(), 6)), "a colleague made 7");
}

#[test]
fn a_delete_is_kept_until_the_server_takes_it() {
    let (server, shared, _dir) = setup();
    let gone = shared.root.join("sub").join("a.txt");
    shared.queue_delete("a.txt".into(), 5, gone.clone(), false);
    server.silence(&[Some("sub")]);
    for _ in 0..8 {
        hurry(&shared);
        shared.run_deletes();
    }
    assert!(deleted_ids(&shared).contains(&"a.txt".to_string()), "however long the server is away");
    server.silence(&[]);
    shared.run_deletes();
    assert!(server.deleted().is_empty(), "it waits longer after each failure");
    hurry(&shared);
    shared.run_deletes();
    assert_eq!(server.deleted(), ["a.txt"]);
    assert!(deleted_ids(&shared).is_empty());

    // Refused for good, the file comes back.
    server.add(Some("sub"), "b.txt", false);
    server.refuses_deletes.store(true, Ordering::Relaxed);
    shared.queue_delete("b.txt".into(), 5, gone.with_file_name("b.txt"), false);
    for left in [1, 1, 1, 1, 0] {
        hurry(&shared);
        shared.run_deletes();
        assert_eq!(deleted_ids(&shared).len(), left);
    }
    assert!(lock(&shared.stale).contains_key(&shared.root.join("sub")));
}

#[test]
fn a_delete_is_checked_before_it_is_sent() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    // Someone saved it since: it stays, and so does the folder deleted with it.
    std::fs::remove_dir(&sub).unwrap();
    shared.queue_delete("a.txt".into(), 4, sub.join("a.txt"), false);
    shared.queue_delete("sub".into(), 5, sub.clone(), true);
    shared.finish_deletes();
    assert!(server.deleted().is_empty() && deleted_ids(&shared).is_empty());
    // Back on this computer.
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("a.txt"), "x").unwrap();
    shared.queue_delete("a.txt".into(), 5, sub.join("a.txt"), false);
    shared.finish_deletes();
    assert!(server.deleted().is_empty());
    std::fs::remove_file(sub.join("a.txt")).unwrap();
    // Moved to another folder by someone.
    server.add(None, "moved.txt", false);
    shared.queue_delete("moved.txt".into(), 5, sub.join("moved.txt"), false);
    shared.finish_deletes();
    assert!(server.deleted().is_empty());
    // Untouched, all goes as the drive stops, the folder last.
    std::fs::remove_dir(&sub).unwrap();
    shared.queue_delete("sub".into(), 5, sub.clone(), true);
    shared.queue_delete("a.txt".into(), 5, sub.join("a.txt"), false);
    shared.finish_deletes();
    assert_eq!(server.deleted(), ["a.txt", "sub"]);
}

#[test]
fn a_folder_that_could_not_be_listed_is_listed_later() {
    let (server, shared, _dir) = setup();
    let root = shared.root.clone();
    shared.note_folder(None, &root);
    *lock(&shared.cursor) = Some("first".into());
    server.changed.lock().unwrap().push(None);
    server.silence(&[None]);
    shared.catch_up();
    assert!(lock(&shared.open_folders).contains_key(&None));
    server.listed();
    shared.relist_stale();
    assert!(server.listed().is_empty(), "not again at once");
    server.silence(&[]);
    lock(&shared.stale).values_mut().for_each(|again| again.hurry());
    shared.relist_stale();
    assert_eq!(server.listed(), [None]);
    assert!(lock(&shared.stale).is_empty());
    // Listed for another reason meanwhile, the folders below it are still looked at.
    shared.note_resync(&root, None);
    shared.core.invalidate_all();
    shared.resync_folder(&root);
    assert_eq!(lock(&shared.stale).keys().collect::<Vec<_>>(), [&root.join("sub")]);
    lock(&shared.stale).clear();
    server.listed();

    // A folder below the root that gives no answer stays open; one the server dropped does not.
    let sub = root.join("sub");
    shared.note_folder(Some("sub".into()), &sub);
    for (silent, open) in [(true, true), (false, false)] {
        server.silence(if silent { &[None] } else { &[] });
        if !silent {
            server.items.lock().unwrap().clear();
        }
        shared.core.invalidate_all();
        server.changed.lock().unwrap().push(Some("sub".into()));
        shared.catch_up();
        assert_eq!(lock(&shared.open_folders).contains_key(&Some("sub".into())), open);
    }
}

#[test]
fn changes_windows_lost_are_looked_for() {
    let (_server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    std::fs::create_dir(sub.join("empty")).unwrap();
    std::fs::write(sub.join("empty").join("~$a.docx"), "x").unwrap();
    std::fs::write(sub.join("new.txt"), "x").unwrap();
    let overflow = notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan);
    for event in [Ok(overflow), Err(notify::Error::generic("lost"))] {
        shared.watched(event);
        shared.find_lost();
        assert!(!shared.is_dirty(&sub), "more may be coming");
        let past = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        assert!(lock(&shared.lost).replace((past, past)).is_some());
        shared.find_lost();
        assert!(shared.is_dirty(&sub));
        assert!(!shared.is_dirty(&sub.join("empty")), "nothing to upload there");
        shared.forget_dirty();
    }
}

#[test]
fn a_file_a_program_has_open_cannot_be_replaced() {
    let dir = Dir::new();
    let path = dir.0.join("a.txt");
    assert!(local::replaceable(&path));
    std::fs::write(&path, "x").unwrap();
    assert!(local::replaceable(&path));
    // Even one that shares everything, as Rust opens files.
    let open = std::fs::File::open(&path).unwrap();
    assert!(!local::replaceable(&path));
    drop(open);
    assert!(local::replaceable(&path));
    assert!(cfapi::state(&path).unwrap().is_none());
}

/// What a program renamed, as Windows tells it.
fn renamed(from: &Path, to: &Path, id: &str) -> Renamed {
    let identity = Stamp { id: id.into(), version: 5 }.encode();
    Renamed { from: from.into(), to: to.into(), identity, is_dir: false }
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

fn synced(shared: &Shared, path: &Path, id: &str, version: i64) {
    shared.note_synced(path, &Stamp { id: id.into(), version });
}

#[test]
fn an_edit_of_a_file_in_the_trash_is_saved_anew() {
    let (server, shared, _dir) = setup();
    let path = shared.root.join("sub").join("a.txt");
    std::fs::write(&path, "mine").unwrap();
    let node = shared.folder(path.parent().unwrap()).unwrap().unwrap();
    let save = || {
        let number = shared.start_sending(&path);
        shared.save(&node, Some(("trashed".into(), Ok(Some(5)))), "a.txt", &path, number).unwrap()
    };
    // This very save is there under another id already.
    *server.contents.lock().unwrap() = "mine";
    assert_eq!(save(), Saved::There(Stamp { id: "a.txt".into(), version: 5 }));
    assert_eq!(server.names(Some("sub")), ["a.txt a.txt"]);
    // Someone put another file of that name there: both stay.
    *server.contents.lock().unwrap() = "theirs";
    assert_eq!(save(), Saved::Beside("a.txt".into()));
    let names = server.names(Some("sub"));
    assert!(names.len() == 2 && names.contains(&"a.txt a.txt".into()), "{names:?}");
    server.items.lock().unwrap().retain(|(_, e)| e.is_folder);
    assert_eq!(save(), Saved::There(Stamp { id: "a.txt".into(), version: 5 }));
    assert_eq!(server.names(Some("sub")), ["a.txt a.txt"]);
}

#[test]
fn a_save_after_a_backup_rename_is_a_file_of_its_own() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    let (path, backup) = (sub.join("a.txt"), sub.join("a.txt~"));
    std::fs::write(&path, "old").unwrap();
    synced(&shared, &path, "a.txt", 5);
    shared.follow_rename(&renamed(&path, &backup, "a.txt"), soon()).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(shared.synced_at(&path), None);
    assert_eq!(shared.synced_at(&backup), Some(("a.txt".into(), 5)));
    std::fs::write(&path, "new").unwrap();
    shared.upload_folder(&sub);
    assert_eq!(server.names(Some("sub")), ["a.txt~ a.txt", "a.txt another a.txt"]);
    // Word's backup stays here, and its next save is checked against what it holds.
    let (report, scratch) = (sub.join("Report.docx"), sub.join("~WRL0001.tmp"));
    std::fs::write(&report, "old").unwrap();
    server.add(Some("sub"), "Report.docx", false);
    shared.core.invalidate_all();
    synced(&shared, &report, "Report.docx", 5);
    shared.follow_rename(&renamed(&report, &scratch, "Report.docx"), soon()).unwrap();
    assert_eq!(shared.synced_at(&report), Some(("Report.docx".into(), 5)));
    assert!(server.names(Some("sub")).contains(&"Report.docx Report.docx".into()));
}

#[test]
fn a_file_renamed_while_it_is_sent_is_noted_under_its_new_name() {
    let (server, shared, _dir) = setup();
    let shared = Arc::new(shared);
    let sub = shared.root.join("sub");
    let (path, backup) = (sub.join("a.txt"), sub.join("a.txt~"));
    std::fs::write(&path, "one two").unwrap();
    synced(&shared, &path, "a.txt", 5);
    let (drive, from, to) = (shared.clone(), path.clone(), backup.clone());
    *server.on_save.lock().unwrap() = Some(Box::new(move || {
        drive.follow_rename(&renamed(&from, &to, "a.txt"), soon()).unwrap();
        std::fs::rename(&from, &to).unwrap();
        std::fs::write(&from, "three").unwrap();
    }));
    shared.upload_folder(&sub);
    assert_eq!(shared.synced_at(&path), None, "a new file took that name");
    assert_eq!(shared.synced_at(&backup), Some(("a.txt".into(), 6)), "its next save builds on this one");
    assert!(lock(&shared.sending).is_empty());
    shared.upload_folder(&sub);
    assert_eq!(server.names(Some("sub")), ["a.txt~ a.txt", "a.txt another a.txt"]);
}

#[test]
fn what_a_folder_held_before_a_rename_is_not_noted_after_it() {
    let (_server, shared, _dir) = setup();
    let (sub, elsewhere) = (shared.root.join("sub"), shared.root.join("elsewhere"));
    let stamp = Stamp { id: "a.txt".into(), version: 5 };
    let seen = lock(&shared.moves).count;
    let note = || shared.note_unless_moved(&sub, [("a.txt", &stamp)].into_iter(), seen);
    assert_eq!(note(), Some(()));
    shared.moved_here(&elsewhere.join("b.txt"), &elsewhere.join("c.txt"));
    assert_eq!(note(), Some(()));
    shared.moved_here(&sub.join("a.txt"), &sub.join("a.txt~"));
    assert_eq!(note(), None);
    assert_eq!(shared.synced_at(&sub.join("a.txt")), None);
}

#[test]
fn a_rename_never_trashes_what_it_cannot_replace() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    let (temp, path) = (sub.join("b.txt"), sub.join("a.txt"));
    server.add(Some("sub"), "b.txt", false);
    std::fs::write(&temp, "new").unwrap();
    std::fs::write(&path, "old").unwrap();
    let rename = || shared.follow_rename(&renamed(&temp, &path, "b.txt"), soon());
    let read_only = |on: bool| local::set_read_only(&path, on).unwrap();
    synced(&shared, &path, "a.txt", 5);
    // Someone else edits it: Windows would refuse the rename after the server did it.
    read_only(true);
    assert_eq!(rename(), Err(Refusal::AccessDenied));
    read_only(false);
    let open = std::fs::File::open(&path).unwrap();
    assert_eq!(rename(), Err(Refusal::InUse));
    drop(open);
    // Saved by someone since it was synced here.
    synced(&shared, &path, "a.txt", 4);
    assert_eq!(rename(), Err(Refusal::Unsuccessful));
    synced(&shared, &path, "a.txt", 5);
    let late = shared.follow_rename(&renamed(&temp, &path, "b.txt"), Instant::now());
    assert_eq!(late, Err(Refusal::TimedOut), "the program was told so");
    assert!(server.deleted().is_empty());
    assert_eq!(rename(), Ok(()));
    assert_eq!((server.deleted(), server.names(Some("sub"))), (vec!["a.txt".into()], vec!["a.txt b.txt".into()]));
}

#[test]
fn a_folder_made_again_does_not_get_its_old_contents() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    shared.queue_delete("sub".into(), 5, sub.clone(), true);
    std::fs::write(sub.join("new.txt"), "x").unwrap();
    server.refuses_deletes.store(true, Ordering::Relaxed);
    shared.upload_folder(&sub);
    shared.upload_folder(&shared.root);
    assert_eq!(server.names(None), ["sub sub"], "nothing goes in before the old one is gone");
    assert_eq!(server.names(Some("sub")), ["a.txt a.txt"]);
    server.refuses_deletes.store(false, Ordering::Relaxed);
    shared.upload_folder(&shared.root);
    assert_eq!(server.names(None), ["sub another sub"]);
    assert_eq!(server.deleted(), ["sub"]);
}

#[test]
fn a_new_file_knows_the_version_it_replaces() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    let node = shared.folder(&sub).unwrap().unwrap();
    // The folder was opened; "made.txt" had been made here before.
    server.add(Some("sub"), "made.txt", false);
    shared.core.invalidate_all();
    shared.note_listed(&sub, &shared.server(&node).unwrap(), &["made.txt".into()], 0).unwrap();
    std::fs::write(sub.join("a.txt"), "x").unwrap();
    std::fs::write(sub.join("made.txt"), "x").unwrap();
    shared.upload_folder(&sub);
    assert_eq!(shared.synced_at(&sub.join("a.txt")), Some(("a.txt".into(), 6)));
    assert_eq!(server.names(Some("sub")).len(), 3, "a conflicted copy of made.txt only");
    // Deleted and written again: still so when its first upload fails.
    let path = sub.join("b.txt");
    shared.queue_delete("b.txt".into(), 5, path.clone(), false);
    assert_eq!(shared.take_delete(&path), Some(("b.txt".into(), 5)));
    assert_eq!(shared.synced_version(&path, "b.txt"), Some(5));
}

#[test]
fn the_last_saves_are_sent_as_the_drive_stops() {
    let (server, shared, _dir) = setup();
    let sub = shared.root.join("sub");
    std::fs::write(sub.join("new.txt"), "x").unwrap();
    shared.changed(sub);
    // A busy computer may need longer than the app waits; the rest is then sent at the next start.
    shared.stop_with(Duration::from_secs(60));
    shared.finish_saves();
    assert!(server.names(Some("sub")).contains(&"new.txt new.txt".into()));
}

#[test]
fn a_rename_from_the_server_replaces_nothing_made_here() {
    let dir = Dir::new();
    let (from, to) = (dir.0.join("a.txt"), dir.0.join("b.txt"));
    std::fs::write(&from, "synced").unwrap();
    std::fs::write(&to, "just made").unwrap();
    assert!(local::rename(&from, &to).is_err());
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "just made");
    std::fs::remove_file(&to).unwrap();
    local::rename(&from, &to).unwrap();
    local::rename(&to, &dir.0.join("B.txt")).unwrap();
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().flatten().next().unwrap().file_name(), "B.txt");
}

#[test]
fn a_listing_from_before_a_rename_is_not_used() {
    let (server, shared, _dir) = setup();
    let shared = Arc::new(shared);
    ["b.txt", "d.txt"].iter().for_each(|name| server.add(None, name, false));
    let meanwhile = |from: &str, to: &str| {
        let (renaming, id) = (shared.clone(), Path::new(from).file_name().unwrap().to_str().unwrap());
        let item = renamed(&shared.root.join(from), &shared.root.join(to), id);
        *server.meanwhile.lock().unwrap() = Some(Box::new(move || renaming.follow_rename(&item, soon()).unwrap()));
    };
    meanwhile("d.txt", "e.txt");
    assert!(!shared.resync_folder(&shared.root));
    assert!(lock(&shared.stale).contains_key(&shared.root), "looked at again");
    // One in another folder changes nothing in this one.
    shared.forget_listing(&shared.root);
    meanwhile("sub\\a.txt", "sub\\c.txt");
    assert!(shared.resync_folder(&shared.root));
    assert_eq!(server.names(Some("sub")), ["c.txt a.txt"]);
}

#[test]
fn a_document_gone_unseen_is_deleted() {
    let (server, shared, _dir) = setup();
    server.add(None, "d.txt", false);
    let (root, path) = (shared.root.clone(), shared.root.join("d.txt"));
    synced(&shared, &path, "d.txt", 5);
    let removed = notify::EventKind::Remove(notify::event::RemoveKind::Any);
    shared.watched(Ok(notify::Event::new(removed).add_path(path.clone())));
    assert!(shared.strays().contains_key("d.txt"), "it is not made here again meanwhile");
    shared.upload_folder(&root);
    assert!(lock(&shared.deletes).is_empty(), "a save may still write it anew");
    std::thread::sleep(super::worker::QUIET);
    let renaming = shared.start_renaming(&root.join("b.txt"), &path);
    shared.upload_folder(&root);
    assert!(lock(&shared.deletes).is_empty(), "another one is about to come there");
    drop(renaming);
    shared.upload_folder(&root);
    assert!(deleted_ids(&shared).contains(&"d.txt".to_string()));
    assert_eq!(server.names(None), ["sub sub", "d.txt d.txt"], "not at once");
}

/// A busy computer tells of a save only once the file has gone to another folder.
#[test]
fn a_document_moved_before_it_was_seen_stays_that_one() {
    use notify::event::{CreateKind, EventKind, RemoveKind};
    for (between, stays) in [(None, true), (Some("other.txt"), false)] {
        let (server, shared, _dir) = setup();
        server.add(None, "d.txt", false);
        let [from, to] = ["d.txt", "sub\\d.txt"].map(|name| shared.root.join(name));
        synced(&shared, &from, "d.txt", 5);
        std::fs::write(&to, "new").unwrap();
        let tell = |kind, path: &Path| shared.watched(Ok(notify::Event::new(kind).add_path(path.into())));
        tell(EventKind::Remove(RemoveKind::Any), &from);
        // Then they are two things: one was deleted and another made.
        between.into_iter().for_each(|name| tell(EventKind::Create(CreateKind::File), &shared.root.join(name)));
        tell(EventKind::Create(CreateKind::File), &to);
        assert!(shared.follow_files(&shared.root));
        assert_eq!(server.names(Some("sub")).contains(&"d.txt d.txt".to_string()), stays);
        assert_eq!(shared.synced_at(&to).is_some(), stays);
    }
}

/// Else it would be looked for under its old name, and what waits there forgotten.
#[test]
fn a_folder_that_waits_to_be_listed_is_found_by_its_new_name() {
    let (_server, shared, _dir) = setup();
    let [from, to, inside] = ["sub", "other", "sub\\deep"].map(|name| shared.root.join(name));
    shared.relist(&from);
    shared.relist_tree(&inside);
    shared.moved_here(&from, &to);
    let mut waiting: Vec<_> = lock(&shared.stale).keys().cloned().collect();
    waiting.sort();
    assert_eq!(waiting, [to.clone(), to.join("deep")]);
}

/// It cannot be looked into then, and must not be tried again and again meanwhile.
#[test]
fn a_folder_that_is_gone_does_not_hold_up_the_rest_during_a_rename() {
    let (_server, shared, _dir) = setup();
    let shared = Arc::new(shared);
    shared.relist(&shared.root.join("gone"));
    let renaming = shared.start_renaming(&shared.root.join("gone\\a.txt"), &shared.root.join("b.txt"));
    let started = Instant::now();
    let worker = {
        let shared = shared.clone();
        std::thread::spawn(move || shared.relist_stale())
    };
    while !worker.is_finished() && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(worker.is_finished(), "it goes on until the rename is over");
    drop(renaming);
    lock(&shared.stale).values_mut().for_each(|stale| stale.hurry());
    shared.relist_stale();
    assert!(lock(&shared.stale).is_empty());
}
