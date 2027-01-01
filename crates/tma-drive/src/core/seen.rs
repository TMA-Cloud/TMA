//! What each program has seen of a file. Its save replaces the version it saw, however it
//! writes: over the file, or to a new one that is renamed over it. When someone else saved
//! since, both stay, and what the program goes on to save goes into the conflicted copy.
//!
//! A program has seen what it read or wrote itself. One that never did, like `cp`, means to
//! replace whatever is there. A save made here is news to nobody here, as on any disk.

use super::handle::State;
use super::scratch::Hidden;
use super::{Core, lock};
use crate::paths;

/// Beyond this many programs of one file, those that have ended are forgotten.
const MAX_OPENERS: usize = 64;

/// The version (0 for a program the system does not name) `by` has seen at a path.
#[derive(Clone)]
pub(super) struct Opened {
    pub by: u32,
    /// Empty for a file the server did not have yet.
    pub id: String,
    pub version: i64,
    /// The conflicted copy its saves went to since, by id and version.
    copy: Option<(String, i64)>,
    /// It read this while a save of the file waited here to be sent, and knows nothing of that.
    behind: bool,
}

/// A program writes to a file without having seen what the server has there.
#[derive(Debug, Clone)]
pub(super) struct Unseen {
    pub by: u32,
    /// The conflicted copy it has already.
    pub copy: Option<(String, i64)>,
}

fn is_running(by: u32) -> bool {
    !cfg!(target_os = "linux") || by == 0 || std::path::Path::new(&format!("/proc/{by}")).exists()
}

/// What is known of `by`; of a program the system does not name, what was last seen here at all.
fn known(openers: &[Opened], by: u32) -> Option<&Opened> {
    openers.iter().find(|o| o.by == by).or_else(|| openers.last().filter(|_| by == 0))
}

fn put(openers: &mut Vec<Opened>, new: Opened) {
    openers.retain(|o| o.by != new.by);
    if openers.len() >= MAX_OPENERS {
        openers.retain(|o| is_running(o.by));
    }
    if openers.len() >= MAX_OPENERS {
        openers.remove(0);
    }
    openers.push(new);
}

impl Core {
    /// Program `by` has read or written file `id` whole at this version.
    pub(super) fn note_seen(&self, path: &str, by: u32, id: &str, version: i64) {
        if version > 0 && !self.is_synced() {
            let new = Opened { by, id: id.to_string(), version, copy: None, behind: false };
            put(lock(&self.opened).entry(paths::key(path)).or_default(), new);
        }
    }

    /// It has opened the file, which says nothing new of one that it knows already.
    pub(super) fn note_opened(&self, path: &str, by: u32, id: &str, version: i64) {
        let known = lock(&self.opened).get(&paths::key(path)).is_some_and(|all| all.iter().any(|o| o.by == by));
        if !known {
            self.note_seen(path, by, id, version);
        }
    }

    /// It has made a new file, which the server does not have yet. What it knows of an earlier
    /// one, that it renamed away or deleted, still holds.
    pub(super) fn note_made(&self, path: &str, by: u32) {
        let mut opened = lock(&self.opened);
        let openers = opened.entry(paths::key(path)).or_default();
        if known(openers, by).is_none() {
            put(openers, Opened { by, id: String::new(), version: 0, copy: None, behind: false });
        }
    }

    /// A new file that is only here was renamed. What is known of one that the server has under
    /// either name still holds.
    pub(super) fn move_made(&self, from: &str, to: &str) {
        let mut opened = lock(&self.opened);
        let made: Vec<_> = opened
            .get_mut(&paths::key(from))
            .into_iter()
            .flat_map(|all| all.extract_if(.., |o| o.id.is_empty()))
            .collect();
        let openers = opened.entry(paths::key(to)).or_default();
        for new in made {
            if known(openers, new.by).is_none() {
                put(openers, new);
            }
        }
    }

    /// The version `from` was saved over here, by `by`, and is `to` now, also for all others
    /// that had seen it. `whole` says that `by` wrote all there is.
    pub(super) fn note_saved(&self, path: &str, by: u32, from: (&str, i64), to: (&str, i64), whole: bool) {
        let mut knows = false;
        let knew_last = self.knew_last(path);
        let mut opened = lock(&self.opened);
        let mut openers = opened.get_mut(&paths::key(path));
        // What they had seen under this name is gone from there: it is made anew, by one of them.
        let is_new = from.0 != to.0 && openers.iter().flat_map(|all| all.iter()).all(|o| o.id != to.0);
        for o in openers.iter_mut().flat_map(|all| all.iter_mut()) {
            // All who had the new file open know what it was saved as, also over an older one.
            let had_new = whole && o.copy.is_none() && (o.id.is_empty() || (is_new && knew_last(o)));
            if had_new || (o.id.as_str(), o.version) == from {
                (o.id, o.version, o.copy, o.behind) = (to.0.to_string(), to.1, None, false);
            } else if o.copy.as_ref().is_some_and(|(id, version)| (id.as_str(), *version) == from) {
                o.copy = Some((to.0.to_string(), to.1));
                knows = true;
            }
            knows |= o.by == by;
        }
        drop(opened);
        if let Some(hidden) =
            lock(&self.hidden).get_mut(&paths::key(path)).filter(|h| (h.id.as_str(), h.version) == from)
        {
            hidden.version = to.1;
        }
        if whole || !knows {
            self.note_seen(path, by, to.0, to.1);
        }
    }

    /// A save of file `id` that waited here has arrived: version `from` is `to` now, for all but
    /// those that read the file while it waited.
    pub(super) fn note_sent(&self, path: &str, id: &str, from: i64, to: i64) {
        let is_from = |o: &Opened| o.id == id && o.version == from;
        let behind: Vec<Opened> = {
            let mut opened = lock(&self.opened);
            let openers = opened.get_mut(&paths::key(path));
            openers.into_iter().flat_map(|all| all.extract_if(.., |o| o.behind && is_from(o))).collect()
        };
        self.note_saved(path, 0, (id, from), (id, to), false);
        // After the others: who never read it goes by the last one that did.
        let mut opened = lock(&self.opened);
        let openers = opened.entry(paths::key(path)).or_default();
        openers.retain(|o| behind.iter().all(|b| b.by != o.by));
        openers.extend(behind);
    }

    /// What it saved went to a conflicted copy, by id and version.
    pub(super) fn note_copy(&self, path: &str, by: u32, copy: (String, i64)) {
        let mut opened = lock(&self.opened);
        let openers = opened.entry(paths::key(path)).or_default();
        match openers.iter_mut().find(|o| o.by == by) {
            Some(o) => o.copy = Some(copy),
            None => put(openers, Opened { by, id: String::new(), version: 0, copy: Some(copy), behind: false }),
        }
    }

    /// The version program `by` has seen of file `id` at `path`. A program that never saw one
    /// may save for one that has, so it goes by the last one that did.
    pub(super) fn opened_version(&self, path: &str, by: u32, id: &str) -> Option<i64> {
        let opened = lock(&self.opened);
        let openers = opened.get(&paths::key(path))?;
        let one = match openers.iter().find(|o| o.by == by) {
            Some(own) => Some(own).filter(|o| o.id == id),
            None => openers.iter().rev().find(|o| o.id == id),
        };
        one.map(|o| o.version)
    }

    /// Whether a program knew the last file that was renamed away from `path`: what is made
    /// there anew is a save of that one. One that saw an older version knows neither.
    pub(super) fn knew_last(&self, path: &str) -> impl Fn(&Opened) -> bool + use<> {
        let last = lock(&self.away).get(&paths::key(path)).cloned();
        move |o| o.id.is_empty() || last.as_ref().is_none_or(|(id, version)| (&o.id, o.version) == (id, *version))
    }

    /// What the programs but `by` have seen at `path`.
    pub(super) fn others(&self, path: &str, by: u32) -> Vec<Opened> {
        let opened = lock(&self.opened);
        opened.get(&paths::key(path)).into_iter().flatten().filter(|o| o.by != by).cloned().collect()
    }

    /// Whether any program here has seen or made a file at `path`.
    pub(super) fn is_known(&self, path: &str) -> bool {
        lock(&self.opened).get(&paths::key(path)).is_some_and(|openers| !openers.is_empty())
    }

    /// The version that what `by` wrote anew at `path` is a save of, if file `id` made room for it
    /// there under a backup name. One that never saw that goes by the program that renamed it.
    pub(super) fn rewritten_version(&self, path: &str, by: u32, hidden: &Hidden) -> Option<i64> {
        let opened = lock(&self.opened);
        let own = opened.get(&paths::key(path)).and_then(|openers| openers.iter().find(|o| o.by == by));
        match own {
            Some(own) if own.id == hidden.id => Some(own.version),
            // It only knows what is new there.
            Some(own) if !own.id.is_empty() || own.copy.is_some() => None,
            _ => Some(hidden.version),
        }
    }

    /// What is new at `path`, and kept, is a save of file `id` from this version on.
    pub(super) fn note_save_of(&self, path: &str, id: &str, version: i64) {
        let mut opened = lock(&self.opened);
        for o in opened.get_mut(&paths::key(path)).into_iter().flatten() {
            if o.id.is_empty() && o.copy.is_none() {
                (o.id, o.version) = (id.to_string(), version);
            }
        }
    }

    /// Whether program `by` knows the file at `path`, and not as this version of file `id`.
    pub(super) fn unseen(&self, path: &str, by: u32, id: &str, version: i64) -> Option<Unseen> {
        let opened = lock(&self.opened);
        let last = known(opened.get(&paths::key(path))?, by)?;
        (last.id != id || last.version != version).then(|| Unseen { by, copy: last.copy.clone() })
    }

    /// Program `by` reads the file.
    pub(super) fn reads(&self, state: &State, by: u32) {
        if let Some(id) = state.on_server() {
            self.note_seen(&state.node.path, by, id, state.node.version);
            if state.behind {
                let mut opened = lock(&self.opened);
                let openers = opened.get_mut(&paths::key(&state.node.path)).into_iter().flatten();
                openers.filter(|o| o.by == by).for_each(|o| o.behind = true);
            }
        }
    }

    /// Program `by` is about to write over what is in the file, or to cut it off.
    pub(super) fn replaces(&self, state: &mut State, by: u32) {
        if let Some(id) = state.on_server()
            && !self.is_arriving(&state.node.path)
        {
            state.unseen = self.unseen(&state.node.path, by, id, state.node.version);
        }
    }

    /// A rename here has put file `to`, by id and version, at `path`. Those of the `gone` that had
    /// seen what `was` there know it.
    pub(super) fn note_replaced(&self, path: &str, gone: Vec<Opened>, was: impl Fn(&Opened) -> bool, to: (&str, i64)) {
        let mut opened = lock(&self.opened);
        let openers = opened.entry(paths::key(path)).or_default();
        for mut old in gone.into_iter().rev() {
            if openers.iter().any(|new| new.by == old.by) {
                continue;
            }
            if was(&old) {
                (old.id, old.version, old.copy) = (to.0.to_string(), to.1, None);
            }
            openers.insert(0, old);
        }
    }
}
