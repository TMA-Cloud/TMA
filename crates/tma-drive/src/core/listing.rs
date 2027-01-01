//! What is in a folder: the server's listing, cached for a moment, with what exists
//! only here. A cached listing answers lookups; what is saved, replaced or deleted
//! goes by a fresh one.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{Core, FsError, FsResult, Node, lock, times};
use crate::backend::Entry;
use crate::paths::{self, ROOT};

/// Listings are reused this long, so a save dialog's burst of lookups costs one request.
const DIR_TTL: Duration = Duration::from_secs(5);

thread_local! {
    /// Since when this thread reuses what is listed (see `Core::reusing_listings`).
    static REUSING_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
}

#[cfg(all(windows, feature = "mount"))]
fn reusing_since<T>(since: Option<Instant>, work: impl FnOnce() -> T) -> T {
    struct Until(Option<Instant>);
    impl Drop for Until {
        fn drop(&mut self) {
            REUSING_SINCE.set(self.0);
        }
    }
    let _until = Until(REUSING_SINCE.replace(since));
    work()
}

/// What the server has in a folder.
struct Children {
    nodes: Vec<Node>,
    /// Where each name is: programs look up every file of a big folder.
    by_name: HashMap<String, usize>,
}

impl Children {
    fn new(nodes: Vec<Node>) -> Self {
        // The first one, should there be several.
        let by_name = nodes.iter().enumerate().rev().map(|(at, node)| (paths::key(&node.name), at)).collect();
        Self { nodes, by_name }
    }

    fn get(&self, key: &str) -> Option<&Node> {
        self.by_name.get(key).map(|at| &self.nodes[*at])
    }
}

struct Listing {
    /// Of which folder: another one may have got its path since.
    id: Option<String>,
    children: Arc<Children>,
    fetched: Instant,
}

impl Listing {
    fn is_fresh(&self) -> bool {
        self.fetched.elapsed() < DIR_TTL || REUSING_SINCE.get().is_some_and(|since| self.fetched >= since)
    }
}

#[derive(Default)]
pub(super) struct Listings {
    by_path: HashMap<String, Listing>,
    /// What is asked for now. Forgotten before it arrives, a listing may be out of date.
    asked: HashMap<u64, Asked>,
    asks: u64,
}

struct Asked {
    folder: String,
    forgotten: bool,
}

impl Listings {
    /// Drop the listings of `root` and all under it.
    pub fn forget(&mut self, root: &str) {
        self.forget_if(|key| paths::is_at_or_under(key, root));
    }

    fn forget_if(&mut self, is_it: impl Fn(&str) -> bool) {
        self.by_path.retain(|key, _| !is_it(key));
        self.asked.values_mut().filter(|asked| is_it(&asked.folder)).for_each(|asked| asked.forgotten = true);
    }

    fn ask(&mut self, folder: &str) -> u64 {
        self.asks += 1;
        self.asked.insert(self.asks, Asked { folder: folder.into(), forgotten: false });
        self.asks
    }

    /// Whether what was asked for is still up to date as it arrives.
    fn arrived(&mut self, ask: u64) -> bool {
        self.asked.remove(&ask).is_some_and(|asked| !asked.forgotten)
    }
}

impl Core {
    fn node_from(&self, entry: Entry, parent: &str) -> Option<Node> {
        let name = self.to_local_name(&entry.name);
        self.check_name(&name).is_ok().then(|| Node {
            path: paths::join(parent, &name),
            modified: self.shown_time(&entry.id, entry.version, entry.modified),
            id: Some(entry.id),
            name,
            is_folder: entry.is_folder,
            size: entry.size,
            accessed: entry.accessed,
            version: entry.version,
            editor: entry.editor,
        })
    }

    fn list_dir(&self, folder: &Node) -> FsResult<Arc<Children>> {
        let key = paths::key(&folder.path);
        let ask = {
            let mut dirs = lock(&self.dirs);
            if let Some(listing) = dirs.by_path.get(&key).filter(|l| l.id == folder.id && l.is_fresh()) {
                return Ok(listing.children.clone());
            }
            dirs.ask(&key)
        };
        let listed = self.backend.list(folder.id.as_deref()).map(|entries| {
            let nodes = entries.into_iter().filter_map(|e| self.node_from(e, &folder.path)).collect();
            Arc::new(Children::new(nodes))
        });
        let mut dirs = lock(&self.dirs);
        let is_current = dirs.arrived(ask);
        let children = listed.map_err(FsError::Io)?;
        if is_current {
            if dirs.by_path.len() >= 1024 && !dirs.by_path.contains_key(&key) {
                dirs.by_path.clear();
            }
            dirs.by_path
                .insert(key, Listing { id: folder.id.clone(), children: children.clone(), fetched: Instant::now() });
        }
        Ok(children)
    }

    /// Do `work` with what is listed from now on, however long it takes, less what is forgotten
    /// meanwhile: with a slow server every step would list the whole path again.
    #[cfg(all(windows, feature = "mount"))]
    pub(crate) fn reusing_listings<T>(&self, work: impl FnOnce() -> T) -> T {
        reusing_since(Some(Instant::now()), work)
    }

    /// Do `work` with listings of the last seconds only, also as part of what reuses them.
    #[cfg(all(windows, feature = "mount"))]
    pub(crate) fn by_recent_listings<T>(&self, work: impl FnOnce() -> T) -> T {
        reusing_since(None, work)
    }

    /// A folder's children, plus empty placeholder and scratch files apps created
    /// here, less documents an app renamed to a backup name.
    pub fn children(&self, folder: &Node) -> FsResult<Vec<Node>> {
        let here = self.local_nodes(&folder.path);
        let mut children = self.list_dir(folder)?.nodes.clone();
        children.retain(|c| !self.is_hidden(&c.path));
        if !here.is_empty() {
            let mut names: HashSet<String> = children.iter().map(|c| paths::key(&c.name)).collect();
            children.extend(here.into_iter().filter(|node| names.insert(paths::key(&node.name))));
        }
        Ok(children)
    }

    /// The names in a folder, as far as they are known.
    pub(super) fn names_in(&self, folder: &str) -> Vec<String> {
        let there = self.resolve(folder).ok().flatten().and_then(|folder| self.children(&folder).ok());
        there.unwrap_or_else(|| self.local_nodes(folder)).into_iter().map(|node| node.name).collect()
    }

    /// The one of its `children` that has this name.
    fn child(&self, folder: &Node, name: &str) -> FsResult<Option<Node>> {
        let here = self.local_nodes(&folder.path);
        let (children, wanted) = (self.list_dir(folder)?, paths::key(name));
        let there = children.get(&wanted).filter(|c| !self.is_hidden(&c.path)).cloned();
        Ok(there.or_else(|| here.into_iter().find(|c| paths::key(&c.name) == wanted)))
    }

    /// What is in a folder here and not on the server. An empty file goes from its list to the
    /// kept saves and then to the server: looked at in that order, it is always in one of them.
    fn local_nodes(&self, folder: &str) -> Vec<Node> {
        let mut nodes = self.scratch_nodes(folder);
        let empties = self.empty_nodes(folder);
        nodes.extend(self.new_file_nodes(folder));
        nodes.extend(empties);
        nodes
    }

    /// Refuse a folder that still holds something. The server's own listing decides: it
    /// also has names that are not shown here, and one that fails is no empty folder.
    pub(super) fn ensure_empty(&self, id: &str, path: &str) -> FsResult<()> {
        let empty_here = self.local_nodes(path).is_empty() && !self.keeps_in(path);
        let there = self.backend.list(Some(id)).map_err(FsError::Io)?;
        if empty_here && there.is_empty() { Ok(()) } else { Err(FsError::NotEmpty) }
    }

    pub fn resolve(&self, path: &str) -> FsResult<Option<Node>> {
        let path = paths::normalize(path);
        let mut current = Node::root();
        if path == ROOT {
            return Ok(Some(current));
        }
        for part in path.split('\\').filter(|p| !p.is_empty()) {
            if !current.is_folder {
                return Ok(None);
            }
            match self.child(&current, part)? {
                Some(next) => current = next,
                None => return Ok(None),
            }
        }
        Ok(Some(current))
    }

    /// The server's item of this name, by a fresh listing.
    pub(super) fn find_child(&self, parent_id: Option<&str>, name: &str, folder: bool) -> FsResult<Option<Entry>> {
        let entries = self.backend.list(parent_id).map_err(FsError::Io)?;
        let wanted = self.to_server_name(name);
        Ok(entries.into_iter().find(|e| e.is_folder == folder && paths::same_name(&e.name, &wanted)))
    }

    /// The folder `name` under `parent_id`, reused rather than duplicated: one the server
    /// already has, or a new one. The server refuses a name taken since the lookup, and
    /// the folder found then is the one.
    pub(super) fn folder_for(&self, parent_id: Option<&str>, name: &str) -> FsResult<String> {
        if let Some(found) = self.find_child(parent_id, name, true)? {
            return Ok(found.id);
        }
        match self.backend.mkdir(parent_id, &self.to_server_name(name)) {
            Ok(id) => Ok(id),
            Err(e) => self.find_child(parent_id, name, true)?.map(|found| found.id).ok_or_else(|| {
                log::warn!("mkdir failed: {e}");
                FsError::AccessDenied
            }),
        }
    }

    pub fn invalidate(&self, dir: &str) {
        let folder = paths::key(dir);
        lock(&self.dirs).forget_if(|key| key == folder);
    }

    /// Forget every listing (a change was made elsewhere).
    pub fn invalidate_all(&self) {
        lock(&self.dirs).forget(ROOT);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Someone changed files elsewhere (a server event).
    pub fn changed_elsewhere(&self) {
        if self.is_synced() {
            self.generation.fetch_add(1, Ordering::Relaxed);
        } else {
            self.invalidate_all();
        }
    }
}

impl Node {
    fn root() -> Self {
        Self { name: String::new(), ..Self::new(ROOT.into(), None, true) }
    }

    /// An item the server's listing does not have, or not yet.
    pub(super) fn new(path: String, id: Option<String>, is_folder: bool) -> Self {
        Self {
            id,
            name: paths::leaf(&path).to_string(),
            is_folder,
            size: 0,
            modified: times::now(),
            accessed: None,
            path,
            version: 0,
            editor: None,
        }
    }
}
