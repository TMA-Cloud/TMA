//! A server in memory that holds contents, for drives on real Cloud Files folders.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use tma_core::api::Changes;

use crate::backend::{Backend, BackendResult, CONFLICT, Entry, GONE, Space};
use crate::core::Core;

#[derive(Debug, Clone)]
pub struct Item {
    pub parent: Option<String>,
    pub name: String,
    pub is_folder: bool,
    pub data: Vec<u8>,
    pub version: i64,
    pub modified: jiff::Timestamp,
    pub trashed: bool,
}

#[derive(Default)]
struct State {
    items: BTreeMap<String, Item>,
    made: usize,
    /// Folders by when something in them changed.
    changed: Vec<Option<String>>,
    /// Each thing the drive asked to change.
    log: Vec<String>,
}

#[derive(Default)]
pub struct Cloud {
    state: Mutex<State>,
    pub account: String,
    pub down: AtomicBool,
    /// Too much changed for the feed: the next answer asks for a full pass.
    pub reset: AtomicBool,
    /// How long the server takes with an upload, a new folder, a rename to this name or a delete.
    slow: Mutex<HashMap<String, Duration>>,
    /// How long the answer to an upload takes, once the server has the file.
    pub answer: Mutex<Duration>,
    /// How long a listing takes to arrive.
    pub listing: Mutex<Duration>,
    /// How many listings were asked for.
    pub listings: AtomicUsize,
    /// Every upload whose file was opened, by name.
    pub received: Mutex<Vec<String>>,
    drive: Mutex<Weak<Core>>,
}

thread_local! {
    /// Colleagues reach the server also while this computer does not.
    static COLLEAGUE: Cell<bool> = const { Cell::new(false) };
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl State {
    /// `name`, or a numbered one if another item in `parent` has it, as the server picks.
    fn free_name(&self, parent: &Option<String>, name: &str, is_file: bool, except: &str) -> String {
        let numbered = (1..).map(|n| tma_core::names::numbered_name(name, n, is_file));
        std::iter::once(name.to_string()).chain(numbered).find(|n| !self.taken(parent, n, except)).unwrap()
    }

    fn taken(&self, parent: &Option<String>, name: &str, except: &str) -> bool {
        self.items.iter().any(|(id, i)| !i.trashed && i.parent == *parent && same(&i.name, name) && id != except)
    }

    fn live(&mut self, id: &str) -> BackendResult<&mut Item> {
        self.items.get_mut(id).filter(|i| !i.trashed).ok_or_else(|| GONE.to_string())
    }

    /// As the server does: with everything in it.
    fn trash(&mut self, id: &str, trashed: bool) {
        let inside = |i: &Item| i.parent.as_deref() == Some(id);
        let children: Vec<_> = self.items.iter().filter(|(_, i)| inside(i)).map(|(id, _)| id.clone()).collect();
        children.iter().for_each(|child| self.trash(child, trashed));
        self.items.get_mut(id).unwrap().trashed = trashed;
    }

    fn add(&mut self, parent: Option<&str>, name: &str, is_folder: bool, data: Vec<u8>) -> String {
        self.made += 1;
        let id = format!("id{}", self.made);
        let parent = parent.map(String::from);
        let modified = jiff::Timestamp::now();
        let name = name.to_string();
        self.changed.push(parent.clone());
        self.items.insert(id.clone(), Item { parent, name, is_folder, data, version: 1, modified, trashed: false });
        id
    }

    /// Where an item is, or `None` when it or a folder around it is in the trash.
    fn path(&self, id: &str) -> Option<String> {
        let item = self.items.get(id).filter(|i| !i.trashed)?;
        match &item.parent {
            Some(parent) => Some(format!("{}\\{}", self.path(parent)?, item.name)),
            None => Some(item.name.clone()),
        }
    }
}

impl Cloud {
    pub fn new(account: String) -> Arc<Self> {
        Arc::new(Self { account, ..Self::default() })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn drive(&self, core: &Arc<Core>) {
        *self.drive.lock().unwrap() = Arc::downgrade(core);
    }

    /// Have the drive list anew what it looks at next.
    pub fn forget_listings(&self) {
        if let Some(core) = self.drive.lock().unwrap().upgrade() {
            core.invalidate_all();
        }
    }

    fn up(&self) -> BackendResult<()> {
        if self.down.load(Ordering::Relaxed) && !COLLEAGUE.get() { Err("no answer".into()) } else { Ok(()) }
    }

    fn told(&self) {
        if let Some(core) = self.drive.lock().unwrap().upgrade() {
            core.changed_elsewhere();
        }
    }

    pub fn receives(&self, name: &str) -> bool {
        self.received.lock().unwrap().iter().any(|n| n == name)
    }

    pub fn slow(&self, name: &str, by: Duration) {
        self.slow.lock().unwrap().insert(name.into(), by);
    }

    fn receive(&self, name: &str, src: &Path) -> BackendResult<Vec<u8>> {
        let mut file = std::fs::File::open(src).map_err(|e| e.to_string())?;
        self.received.lock().unwrap().push(name.into());
        let wait = self.slow.lock().unwrap().get(name).copied();
        if let Some(wait) = wait {
            std::thread::sleep(wait);
        }
        self.up()?;
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(|e| e.to_string())?;
        Ok(data)
    }

    // What a colleague does. A path names an item, "" the root.

    pub fn id(&self, path: &str) -> Option<String> {
        let state = self.state();
        state.items.keys().find(|id| state.path(id).is_some_and(|p| same(&p, path))).cloned()
    }

    pub fn make(&self, folder: &str, name: &str, data: Option<&str>) -> String {
        let parent = self.id(folder);
        let id = self.state().add(parent.as_deref(), name, data.is_none(), data.unwrap_or_default().into());
        self.told();
        id
    }

    /// Returns the text it had.
    pub fn save(&self, id: &str, data: &str) -> Option<String> {
        let before = {
            let mut state = self.state();
            let item = state.live(id).ok()?;
            let before = String::from_utf8_lossy(&item.data).into_owned();
            (item.data, item.version, item.modified) = (data.into(), item.version + 1, jiff::Timestamp::now());
            let parent = item.parent.clone();
            state.changed.push(parent);
            before
        };
        self.told();
        Some(before)
    }

    pub fn act(&self, act: impl FnOnce(&Self) -> BackendResult<()>) -> bool {
        COLLEAGUE.set(true);
        let done = act(self).is_ok();
        COLLEAGUE.set(false);
        self.told();
        done
    }

    /// The texts in an item and in all under it.
    pub fn texts_in(&self, id: &str) -> Vec<String> {
        let state = self.state();
        let is_in = |at: &str| {
            let up = |at: &String| state.items[at].parent.clone();
            std::iter::successors(Some(at.to_string()), up).any(|at| at == id)
        };
        let files = state.items.iter().filter(|(at, i)| !i.is_folder && is_in(at));
        files.map(|(_, i)| String::from_utf8_lossy(&i.data).into_owned()).collect()
    }

    /// The texts of the backups (`a.txt~`) that are in the trash.
    pub fn backups_in_trash(&self) -> Vec<String> {
        let state = self.state();
        let backups = state.items.values().filter(|i| i.trashed && i.name.ends_with('~'));
        backups.map(|i| String::from_utf8_lossy(&i.data).into_owned()).collect()
    }

    /// Everything there, contents by path; `None` for a folder.
    pub fn tree(&self) -> BTreeMap<String, Option<String>> {
        let state = self.state();
        let text = |i: &Item| (!i.is_folder).then(|| String::from_utf8_lossy(&i.data).into_owned());
        state.items.iter().filter_map(|(id, i)| Some((state.path(id)?, text(i)))).collect()
    }

    pub fn item(&self, id: &str) -> Item {
        self.state().items[id].clone()
    }

    pub fn log(&self) -> Vec<String> {
        self.state().log.clone()
    }
}

impl Backend for Cloud {
    fn list(&self, parent: Option<&str>) -> BackendResult<Vec<Entry>> {
        self.up()?;
        self.listings.fetch_add(1, Ordering::Relaxed);
        let state = self.state();
        let here = state.items.iter().filter(|(_, i)| !i.trashed && i.parent.as_deref() == parent);
        let entry = |(id, i): (&String, &Item)| Entry {
            id: id.clone(),
            name: i.name.clone(),
            is_folder: i.is_folder,
            size: i.data.len() as u64,
            modified: i.modified,
            accessed: None,
            version: i.version,
            editor: None,
        };
        let listed = here.map(entry).collect();
        drop(state);
        let takes = *self.listing.lock().unwrap();
        std::thread::sleep(takes);
        Ok(listed)
    }
    fn download(&self, id: &str, dest: &Path) -> BackendResult<()> {
        std::fs::write(dest, &self.item(id).data).map_err(|e| e.to_string())
    }
    fn download_with(&self, id: &str, sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send)) -> BackendResult<()> {
        self.up()?;
        let data = self.state().live(id)?.data.clone();
        sink(&data)
    }
    fn upload(&self, parent: Option<&str>, name: &str, src: &Path) -> BackendResult<(String, i64)> {
        self.up()?;
        let data = self.receive(name, src)?;
        let mut state = self.state();
        let folder = parent.map(String::from);
        if parent.is_some_and(|p| state.path(p).is_none()) {
            return Err("no such folder".into());
        }
        let name = state.free_name(&folder, name, true, "");
        state.log.push(format!("upload {name}"));
        let id = state.add(parent, &name, false, data);
        drop(state);
        let takes = *self.answer.lock().unwrap();
        std::thread::sleep(takes);
        Ok((id, 1))
    }
    fn replace(&self, id: &str, name: &str, src: &Path, base: Option<i64>) -> BackendResult<i64> {
        self.up()?;
        let data = self.receive(name, src)?;
        let mut state = self.state();
        let item = state.live(id)?;
        if base.is_some_and(|base| base != item.version) {
            return Err(CONFLICT.into());
        }
        (item.data, item.version, item.modified) = (data, item.version + 1, jiff::Timestamp::now());
        let (version, parent) = (item.version, item.parent.clone());
        state.changed.push(parent);
        // Nobody checked whose text goes.
        state.log.push(format!("{} {name}", if base.is_some() { "replace" } else { "overwrite" }));
        Ok(version)
    }
    fn mkdir(&self, parent: Option<&str>, name: &str) -> BackendResult<String> {
        self.up()?;
        let id = {
            let mut state = self.state();
            if state.taken(&parent.map(String::from), name, "") {
                return Err("taken".into());
            }
            state.log.push(format!("mkdir {name}"));
            state.add(parent, name, true, Vec::new())
        };
        let wait = self.slow.lock().unwrap().get(name).copied();
        std::thread::sleep(wait.unwrap_or_default());
        Ok(id)
    }
    fn rename(&self, id: &str, name: &str) -> BackendResult<()> {
        self.up()?;
        let mut state = self.state();
        let parent = state.live(id)?.parent.clone();
        if state.taken(&parent, name, id) {
            return Err("taken".into());
        }
        state.live(id)?.name = name.into();
        state.changed.push(parent);
        state.log.push(format!("rename {name}"));
        drop(state);
        let wait = self.slow.lock().unwrap().get(name).copied();
        std::thread::sleep(wait.unwrap_or_default());
        Ok(())
    }
    fn move_to(&self, id: &str, parent: Option<&str>) -> BackendResult<()> {
        self.up()?;
        let mut state = self.state();
        let to = parent.map(String::from);
        let (from, name) = state.live(id).map(|i| (i.parent.clone(), i.name.clone()))?;
        if parent.is_some_and(|p| state.path(p).is_none()) {
            return Err("no such folder".into());
        }
        if parent == Some(id) {
            return Err("into itself".into());
        }
        let is_file = !state.live(id)?.is_folder;
        let name = if from == to { name } else { state.free_name(&to, &name, is_file, id) };
        state.live(id)?.parent = to.clone();
        state.live(id)?.name.clone_from(&name);
        state.changed.extend([from, to]);
        state.log.push(format!("move {name}"));
        Ok(())
    }
    fn current_version(&self, id: &str) -> BackendResult<Option<i64>> {
        self.up()?;
        let state = self.state();
        Ok(state.path(id).map(|_| state.items[id].version))
    }
    fn delete(&self, id: &str) -> BackendResult<()> {
        self.up()?;
        let name = self.state().live(id)?.name.clone();
        let wait = self.slow.lock().unwrap().get(&name).copied();
        std::thread::sleep(wait.unwrap_or_default());
        let mut state = self.state();
        let (name, parent) = state.live(id).map(|i| (i.name.clone(), i.parent.clone()))?;
        state.trash(id, true);
        state.changed.push(parent);
        state.log.push(format!("delete {name}"));
        Ok(())
    }
    fn restore(&self, id: &str) -> BackendResult<()> {
        self.up()?;
        let mut state = self.state();
        let (parent, name) = state.items.get(id).map(|i| (i.parent.clone(), i.name.clone())).ok_or(GONE)?;
        let name = if state.taken(&parent, &name, id) { format!("{name} (restored-{id})") } else { name };
        state.trash(id, false);
        state.log.push(format!("restore {name}"));
        state.items.get_mut(id).unwrap().name = name;
        state.changed.push(parent);
        Ok(())
    }
    fn space(&self) -> BackendResult<Space> {
        Ok(Space::default())
    }
    fn save_only(&self) -> BackendResult<bool> {
        Ok(false)
    }
    fn account(&self) -> BackendResult<String> {
        Ok(self.account.clone())
    }
    fn changes(&self, cursor: Option<&str>) -> BackendResult<Changes> {
        self.up()?;
        let state = self.state();
        let seen = cursor.map_or(state.changed.len(), |c| c.parse().unwrap());
        // Each folder once, as the server does.
        let folders = BTreeSet::from_iter(state.changed[seen..].iter().cloned()).into_iter().collect();
        Ok(Changes {
            cursor: state.changed.len().to_string(),
            folders,
            reset: self.reset.swap(false, Ordering::Relaxed),
        })
    }
}
