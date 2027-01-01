//! What the Cloud Files adapter changes in a local folder so it matches the
//! server, and what it uploads. Pure, so it is tested on every platform.

use std::collections::{HashMap, HashSet};

use crate::backend::{BackendResult, CONFLICT, Entry};

/// One item in a local folder of the sync root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    pub name: String,
    pub is_dir: bool,
    /// The server identity stored in a placeholder; `None` for an item made here.
    pub stamp: Option<Stamp>,
    /// Whether a placeholder still matches what was last synced.
    pub in_sync: bool,
}

impl Local {
    /// An app's scratch file. Only files are: a folder may well be called "20261230".
    fn is_scratch(&self) -> bool {
        !self.is_dir && is_local_only(&self.name)
    }
}

/// What a placeholder remembers about the server copy it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    pub id: String,
    /// The server's content version when this copy was synced.
    pub version: i64,
}

impl Stamp {
    /// The identity of a placeholder that no longer stands for a server item.
    pub const UNSTAMPED: &[u8] = b"
";

    pub fn of(entry: &Entry) -> Self {
        Self { id: entry.id.clone(), version: entry.version }
    }

    /// Stored as the placeholder's blob: "id\nversion".
    pub fn encode(&self) -> Vec<u8> {
        format!("{}\n{}", self.id, self.version).into_bytes()
    }

    pub fn decode(blob: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(blob).ok()?;
        let (id, version) = text.split_once('\n').unwrap_or((text, "0"));
        (!id.is_empty()).then(|| Self { id: id.to_string(), version: version.parse().unwrap_or(0) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    /// On the server but not here: add a placeholder.
    Create(Entry),
    /// Changed on the server: refresh the placeholder and drop the stale contents.
    Update { name: String, entry: Entry },
    /// Renamed on the server.
    Rename { from: String, entry: Entry },
    /// Names that went round on the server: each item here gets the name of the next one, and the
    /// last one that of the first.
    Swap(Vec<(String, Entry)>),
    /// Gone from the server (deleted or moved elsewhere).
    Remove(String),
}

impl Fix {
    /// Whether this changes what is here under that name.
    fn touches(&self, name: &str) -> bool {
        match self {
            Fix::Create(entry) => entry.name == name,
            Fix::Update { name: own, .. } | Fix::Remove(own) => own == name,
            Fix::Rename { .. } | Fix::Swap(_) => self.renamed().contains(&name),
        }
    }

    /// The names here that this gives another one.
    pub fn renamed(&self) -> Vec<&str> {
        match self {
            Fix::Rename { from, .. } => vec![from],
            Fix::Swap(ring) => ring.iter().map(|(from, _)| from.as_str()).collect(),
            _ => Vec::new(),
        }
    }

    /// Whether this puts back an item deleted here that the server is still to hear about.
    fn undoes_delete(&self, deleted: &HashSet<String>) -> bool {
        matches!(self, Fix::Create(entry) if deleted.contains(&entry.id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upload {
    /// A file made here; `replace` is the server file of the same name it overwrites.
    File { name: String, replace: Option<String> },
    /// A folder made here; `existing` is a server folder of the same name to adopt.
    Folder { name: String, existing: Option<String> },
    /// A placeholder edited here, from the server copy at content version `base`.
    Changed { name: String, id: String, base: i64 },
}

impl Upload {
    /// The name here of what is sent.
    pub fn name(&self) -> &str {
        match self {
            Self::File { name, .. } | Self::Folder { name, .. } | Self::Changed { name, .. } => name,
        }
    }
}

/// The version of a copy that does not hold what the server has. It never matches: a save of it is
/// a conflict, and a resync refreshes it.
pub const OUTDATED: i64 = -1;

/// The version to send with a save; 0 means the copy predates versions, so the save is not checked.
pub fn base(version: i64) -> Option<i64> {
    (version != 0).then_some(version)
}

/// What a file written anew over server file `there` is checked against: the version its
/// path was last `synced` at. When that is unknown the server's copy may be newer, which
/// counts as a conflict, so both are kept.
pub fn rewrite_base(there: &Entry, synced: Option<i64>) -> BackendResult<Option<i64>> {
    match synced {
        Some(version) => Ok(base(version)),
        // A server without versions cannot tell either way.
        None if there.version == 0 => Ok(None),
        None => Err(CONFLICT.into()),
    }
}

/// The versions synced paths hold, as kept between runs: a line each, "id\tversion\tpath".
pub fn write_synced(synced: &HashMap<String, (String, i64)>) -> String {
    synced.iter().map(|(path, (id, version))| format!("{id}\t{version}\t{path}\n")).collect()
}

pub fn read_synced(text: &str) -> HashMap<String, (String, i64)> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let (id, version, path) = (parts.next()?, parts.next()?.parse().ok()?, parts.next()?);
            Some((path.to_string(), (id.to_string(), version)))
        })
        .collect()
}

/// How long to wait before looking again at a folder that has failed `attempts`
/// passes in a row: `first`, doubling each time, never more than `cap`.
pub fn retry_after(attempts: u32, first: std::time::Duration, cap: std::time::Duration) -> std::time::Duration {
    first.saturating_mul(1u32.checked_shl(attempts.saturating_sub(1)).unwrap_or(u32::MAX)).min(cap)
}

/// Lock and scratch files apps keep beside a document; never uploaded. Not for folders.
pub fn is_local_only(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.starts_with("~$")
        || lower.starts_with(".~lock.")
        || lower.ends_with(".tmp")
        || is_excel_scratch(name)
        || matches!(lower.as_str(), "desktop.ini" | "thumbs.db" | ".ds_store")
}

/// What browsers call a file they are still downloading: a new one is sent once it has its real name.
fn is_partial_download(name: &str) -> bool {
    let lower = name.to_lowercase();
    [".crdownload", ".part", ".partial", ".download", ".opdownload"].iter().any(|end| lower.ends_with(end))
}

/// Excel saves through files named with eight uppercase hex digits and no extension.
fn is_excel_scratch(name: &str) -> bool {
    name.len() == 8 && name.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

/// Word and Excel save by renaming the document to a scratch name as a backup,
/// writing the new copy under the real name, then deleting the backup. That
/// rename stays local, so the server file keeps its name and id for the new copy.
pub fn is_save_backup(from: &str, to: &str) -> bool {
    !is_local_only(from) && is_local_only(to)
}

/// What a file with a scratch name stands for on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backup {
    /// Itself: it is a file of that name there too, or has no scratch name.
    No,
    /// The document of this name, which an app renamed here as its backup.
    Of(String),
    /// The server could not say, or has it elsewhere now. It may be a backup of a
    /// document still in use, so nothing may be deleted on the server for it.
    Unknown,
}

/// What the placeholder `name` of server item `id` is, by its folder's `server` listing
/// (`None` when there was no answer).
pub fn backup(name: &str, is_dir: bool, id: &str, server: Option<&[Entry]>) -> Backup {
    if is_dir || !is_local_only(name) {
        return Backup::No;
    }
    match server.and_then(|entries| entries.iter().find(|e| e.id == id)) {
        Some(entry) if key(&entry.name) == key(name) => Backup::No,
        Some(entry) => Backup::Of(entry.name.clone()),
        None => Backup::Unknown,
    }
}

/// Whether the server's copy is still the one last synced here, so deleting it or putting
/// another in its place discards nothing unseen. A folder has no contents of its own.
pub fn as_synced(is_dir: bool, synced: i64, now: i64) -> bool {
    is_dir || synced == now
}

/// Whether a rename here may put an item in the place of `there` on the server: only over
/// the copy this folder `last` held under that name, by id and version.
pub fn may_replace(last: Option<&(String, i64)>, there: &Entry) -> bool {
    last.is_some_and(|(id, version)| *id == there.id && as_synced(there.is_folder, *version, there.version))
}

/// Where a file last seen at a path is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place<P> {
    Here,
    /// Under this other path in the drive folder.
    At(P),
    /// Under a scratch name, as the backup of a save.
    Backup,
    /// Deleted, or out of the drive folder.
    Gone,
}

/// What became of a document whose file Windows does not ask the drive about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trail<P> {
    /// It is where it was, perhaps saved anew.
    Stays,
    Moved(P),
    Backup,
    Deleted,
}

/// What became of the document at a path, by the `places` of the files seen there, oldest
/// first. `taken` when there is a file at the path now. As with a placeholder, a document goes
/// where its file goes, whatever is written under its old name afterwards.
pub fn trail<P>(taken: bool, places: Vec<Place<P>>) -> Trail<P> {
    let backup = places.iter().any(|p| matches!(p, Place::Backup));
    let here = taken || places.iter().any(|p| matches!(p, Place::Here));
    let moved = places.into_iter().find_map(|p| if let Place::At(to) = p { Some(to) } else { None });
    match moved {
        Some(to) => Trail::Moved(to),
        None if here => Trail::Stays,
        None if backup => Trail::Backup,
        None => Trail::Deleted,
    }
}

/// What Windows knows of the contents of a copy.
#[derive(Debug, Clone, Copy)]
pub struct Contents {
    /// Bytes written here since it was last in sync. What was cut off does not count.
    pub changed: i64,
    pub size: u64,
    pub downloaded: bool,
    pub read_only: bool,
}

/// Whether a copy that lost its synced mark, as a rename makes it, still holds the synced
/// contents. `synced` is the size of the version it stands for; when the server has another
/// one by now, only a copy never opened, or made read-only as someone else edits it, counts.
pub fn is_unedited(copy: Contents, synced: Option<u64>) -> bool {
    let untouched = !copy.downloaded || copy.read_only && copy.size > 0;
    copy.changed == 0 && synced.map_or(untouched, |size| size == copy.size)
}

/// The size of the version that the copy in `step` stands for, if the server still has that one.
pub fn synced_size(step: &Upload, server: &[Entry]) -> Option<u64> {
    let Upload::Changed { id, base, .. } = step else { return None };
    server.iter().find(|e| e.id == *id && e.version == *base).map(|e| e.size)
}

/// Whether to look through all folders, `first` and `last` being how long ago Windows said
/// it had lost changes: once that stops, but not later than `cap` when it goes on.
pub fn rescan_due(
    first: std::time::Duration,
    last: std::time::Duration,
    quiet: std::time::Duration,
    cap: std::time::Duration,
) -> bool {
    last >= quiet || first >= cap
}

fn key(name: &str) -> String {
    name.to_lowercase()
}

/// The item here that stands for server item `id`, not counting an editor's scratch
/// copies. A file the server renamed keeps its old name here while a program holds it.
pub fn holding<'a>(local: &'a [Local], id: &str) -> Option<&'a Local> {
    local.iter().find(|l| !l.is_scratch() && l.stamp.as_ref().is_some_and(|s| s.id == id))
}

/// Whether the item here named `name` stands for server item `id`.
fn stands_for(local: &[Local], name: &str, id: &str) -> bool {
    local.iter().any(|l| key(&l.name) == key(name) && l.stamp.as_ref().is_some_and(|s| s.id == id))
}

/// Whether a new file, last synced here as server file `id`, is a save of that file.
/// The server renamed it while a program held it open, so the program saved under the
/// old name; it is still that file as long as the server has it and nothing else here does.
pub fn renamed_while_open(local: &[Local], server: &[Entry], id: &str) -> bool {
    server.iter().any(|e| e.id == id && !e.is_folder) && holding(local, id).is_none()
}

fn same_type(local: &Local, entry: &Entry) -> bool {
    local.is_dir == entry.is_folder
}

/// The local changes that bring a folder in line with the server listing.
/// Items made or edited here are never removed or overwritten.
pub fn reconcile(local: &[Local], server: &[Entry]) -> Vec<Fix> {
    let by_id: HashMap<&str, &Entry> = server.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut claimed: HashSet<&str> = HashSet::new();
    let mut fixes = Vec::new();
    let mut renames: Vec<(&Local, &Entry)> = Vec::new();
    for item in local {
        let Some(stamp) = &item.stamp else { continue };
        match by_id.get(stamp.id.as_str()) {
            Some(entry) if same_type(item, entry) => {
                claimed.insert(entry.id.as_str());
                let outdated = !item.is_dir && item.in_sync && stamp.version != entry.version;
                // A save's backup copy: renaming it back would undo the app's save.
                if entry.name != item.name && item.is_scratch() {
                    continue;
                }
                if entry.name != item.name {
                    let recased = key(&entry.name) == key(&item.name);
                    if !recased && (item.is_dir || item.in_sync) && stands_for(local, &entry.name, &entry.id) {
                        // A save under the old name, made while the server renamed the file: the copy
                        // under the new name holds the same contents now. Or a folder made here with
                        // the new name, which is that one now: what was edited in this one still goes up.
                        fixes.push(Fix::Remove(item.name.clone()));
                        continue;
                    }
                    renames.push((item, entry));
                }
                if outdated {
                    // Before it is renamed: if either has to wait, this is the name it is looked for by.
                    fixes.push(Fix::Update { name: item.name.clone(), entry: (*entry).clone() });
                }
            }
            _ if item.is_dir || item.in_sync => fixes.push(Fix::Remove(item.name.clone())),
            _ => {}
        }
    }
    let mut taken: HashSet<String> = local.iter().map(|l| key(&l.name)).collect();
    for fix in &fixes {
        if let Fix::Remove(name) = fix {
            taken.remove(&key(name));
        }
    }
    // One rename may make room for the next, as when "b" became "c" and then "a" became "b".
    let free = |taken: &HashSet<String>, item: &Local, entry: &Entry| {
        key(&entry.name) == key(&item.name) || !taken.contains(&key(&entry.name))
    };
    while let Some(next) = renames.iter().position(|(item, entry)| free(&taken, item, entry)) {
        let (item, entry) = renames.remove(next);
        taken.remove(&key(&item.name));
        taken.insert(key(&entry.name));
        fixes.push(Fix::Rename { from: item.name.clone(), entry: entry.clone() });
    }
    while let Some(ring) = take_ring(&mut renames) {
        fixes.push(Fix::Swap(ring));
    }
    for entry in server {
        if !claimed.contains(entry.id.as_str()) && !taken.contains(&key(&entry.name)) {
            fixes.push(Fix::Create(entry.clone()));
        }
    }
    fixes
}

/// The names here that keep an item from the one it has on the server: none of the `fixes` gives it
/// that. Something that is never sent, like a download that is not done, may have it for long.
pub fn in_the_way<'a>(local: &'a [Local], server: &[Entry], fixes: &[Fix]) -> Vec<&'a str> {
    let waits = |item: &Local| {
        let id = &item.stamp.as_ref()?.id;
        let entry = server.iter().find(|e| e.id == *id && same_type(item, e))?;
        let is_other = key(&entry.name) != key(&item.name) && !item.is_scratch();
        (is_other && !fixes.iter().any(|fix| fix.renamed().contains(&item.name.as_str()))).then(|| key(&entry.name))
    };
    let names: HashSet<String> = local.iter().filter_map(waits).collect();
    local.iter().filter(|item| names.contains(&key(&item.name))).map(|item| item.name.as_str()).collect()
}

/// Take out renames that wait for each other in a ring, as when two files swapped names.
fn take_ring(renames: &mut Vec<(&Local, &Entry)>) -> Option<Vec<(String, Entry)>> {
    let next = |of: usize| renames.iter().position(|(item, _)| key(&item.name) == key(&renames[of].1.name));
    let ring = (0..renames.len()).find_map(|first| {
        let mut ring = vec![first];
        while let Some(then) = ring.last().and_then(|last| next(*last)) {
            if then == first {
                return Some(ring);
            }
            if ring.contains(&then) {
                return None;
            }
            ring.push(then);
        }
        None
    })?;
    let taken = ring.iter().map(|at| (renames[*at].0.name.clone(), renames[*at].1.clone())).collect();
    let mut at = 0..;
    renames.retain(|_| at.next().is_none_or(|at| !ring.contains(&at)));
    Some(taken)
}

/// `reconcile` without what has to wait: items an app keeps `busy`, and those `deleted` here
/// that the server is still to hear about.
pub fn resync(local: &[Local], server: &[Entry], busy: &[String], deleted: &HashSet<String>) -> Vec<Fix> {
    let mut fixes = reconcile(local, server);
    fixes.retain(|fix| !busy.iter().any(|name| fix.touches(name)) && !fix.undoes_delete(deleted));
    fixes
}

/// What in a local folder needs uploading.
pub fn uploads(local: &[Local], server: &[Entry]) -> Vec<Upload> {
    let find = |name: &str, folder: bool| {
        server.iter().find(|e| e.is_folder == folder && key(&e.name) == key(name)).map(|e| e.id.clone())
    };
    local
        .iter()
        .filter(|item| !item.is_scratch())
        .filter_map(|item| match &item.stamp {
            None if item.is_dir => Some(Upload::Folder { name: item.name.clone(), existing: find(&item.name, true) }),
            None => match find(&item.name, false) {
                None if is_partial_download(&item.name) => None,
                replace => Some(Upload::File { name: item.name.clone(), replace }),
            },
            Some(stamp) if !item.is_dir && !item.in_sync => {
                Some(Upload::Changed { name: item.name.clone(), id: stamp.id.clone(), base: stamp.version })
            }
            Some(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, folder: bool, ms: i64) -> Entry {
        Entry {
            id: id.into(),
            name: name.into(),
            is_folder: folder,
            size: 3,
            modified: jiff::Timestamp::from_millisecond(ms).unwrap(),
            accessed: None,
            version: ms,
            editor: None,
        }
    }

    fn placeholder(name: &str, id: &str, version: i64, in_sync: bool) -> Local {
        Local { name: name.into(), is_dir: false, stamp: Some(Stamp { id: id.into(), version }), in_sync }
    }

    fn plain(name: &str, is_dir: bool) -> Local {
        Local { name: name.into(), is_dir, stamp: None, in_sync: false }
    }

    #[test]
    fn a_file_renamed_while_open_is_found_and_saved_by_id() {
        // Excel holds "Invoice.xlsx" while the server renames it; the rename waits here.
        let server = [entry("a", "Invoice details.xlsx", false, 5)];
        let held = [placeholder("Invoice.xlsx", "a", 5, true)];
        assert_eq!(holding(&held, "a").map(|l| l.name.as_str()), Some("Invoice.xlsx"));
        // Its save replaces the placeholder with a new file under the old name; only the
        // scratch backup still carries the id until Excel deletes it.
        let saved = [plain("Invoice.xlsx", false), placeholder("9C2F1A00", "a", 5, false)];
        assert_eq!(holding(&saved, "a"), None);
        assert!(renamed_while_open(&saved, &server, "a"));
        // Not when the renamed file is here already, or gone from the server.
        let both = [plain("Invoice.xlsx", false), placeholder("Invoice details.xlsx", "a", 5, true)];
        assert!(!renamed_while_open(&both, &server, "a"));
        assert!(!renamed_while_open(&saved, &[entry("b", "Other.xlsx", false, 5)], "a"));
        assert!(!renamed_while_open(&saved, &[entry("a", "Invoice details", true, 5)], "a"));
        // The save went into "a" and its new name came down meanwhile; once Excel lets go,
        // the old-name copy is marked as "a" too, and goes unless it changed again.
        let done = [placeholder("Invoice.xlsx", "a", 6, true), placeholder("Invoice details.xlsx", "a", 6, true)];
        let server = [entry("a", "Invoice details.xlsx", false, 6)];
        assert_eq!(reconcile(&done, &server), [Fix::Remove("Invoice.xlsx".into())]);
        let edited = [placeholder("Invoice.xlsx", "a", 6, false), placeholder("Invoice details.xlsx", "a", 6, true)];
        assert_eq!(reconcile(&edited, &server), []);
    }

    #[test]
    fn a_rewrite_is_checked_or_kept_beside() {
        let there = entry("a", "Report.xlsx", false, 7);
        assert_eq!(rewrite_base(&there, Some(5)), Ok(Some(5)), "the server refuses it, being at 7");
        assert_eq!(rewrite_base(&there, None), Err(CONFLICT.into()), "never over a version nobody here has seen");
        assert_eq!(rewrite_base(&entry("a", "Report.xlsx", false, 0), None), Ok(None));

        let synced = HashMap::from([
            ("c:\\drive\\a b.txt".to_string(), ("id1".to_string(), 5)),
            ("c:\\drive\\\u{e9}.txt".to_string(), ("id2".to_string(), 0)),
        ]);
        assert_eq!(read_synced(&write_synced(&synced)), synced);
        assert!(read_synced("cut off").is_empty());
    }

    #[test]
    fn stamps_round_trip() {
        let s = Stamp { id: "abc".into(), version: 42 };
        assert_eq!(Stamp::decode(&s.encode()), Some(s));
        assert_eq!(Stamp::decode(b"only-id"), Some(Stamp { id: "only-id".into(), version: 0 }));
        assert_eq!(Stamp::decode(b""), None);
        assert_eq!(Stamp::decode(Stamp::UNSTAMPED), None);
    }

    #[test]
    fn creates_missing_and_removes_gone() {
        let local = vec![placeholder("old.txt", "1", 5, true)];
        let server = vec![entry("2", "new.txt", false, 5)];
        let fixes = reconcile(&local, &server);
        assert_eq!(fixes, vec![Fix::Remove("old.txt".into()), Fix::Create(server[0].clone())]);
    }

    #[test]
    fn follows_server_renames_and_updates() {
        let local = vec![placeholder("a.txt", "1", 5, true), placeholder("b.txt", "2", 5, true)];
        let server = vec![entry("1", "renamed.txt", false, 5), entry("2", "b.txt", false, 9)];
        let fixes = reconcile(&local, &server);
        assert_eq!(
            fixes,
            vec![
                Fix::Update { name: "b.txt".into(), entry: server[1].clone() },
                Fix::Rename { from: "a.txt".into(), entry: server[0].clone() },
            ]
        );
        // Both at once.
        let server = [entry("1", "renamed.txt", false, 9)];
        let update = Fix::Update { name: "a.txt".into(), entry: server[0].clone() };
        let rename = Fix::Rename { from: "a.txt".into(), entry: server[0].clone() };
        assert_eq!(reconcile(&local[..1], &server), [update, rename]);
    }

    #[test]
    fn never_touches_local_work() {
        // Edited here, deleted on the server: kept for upload.
        let local = vec![placeholder("draft.txt", "1", 5, false), plain("mine.txt", false)];
        // A server file with the same name as a local new one is not added beside it.
        let server = vec![entry("9", "mine.txt", false, 5)];
        assert!(reconcile(&local, &server).is_empty());
        // An edited placeholder is not refreshed even if the server changed.
        let local = vec![placeholder("a.txt", "1", 5, false)];
        assert!(reconcile(&local, &[entry("1", "a.txt", false, 9)]).is_empty());
    }

    #[test]
    fn replaced_on_server_swaps_the_placeholder() {
        let local = vec![placeholder("a.txt", "1", 5, true)];
        let server = vec![entry("2", "a.txt", false, 5)];
        let fixes = reconcile(&local, &server);
        assert_eq!(fixes, vec![Fix::Remove("a.txt".into()), Fix::Create(server[0].clone())]);
    }

    #[test]
    fn office_scratch_names_stay_local() {
        for name in ["~WRL0001.tmp", "~WRD0000.tmp", "ppt1A2B.tmp", "B9EC1600", "~$port.docx"] {
            assert!(is_local_only(name), "{name}");
        }
        for name in ["Contacts.csv", "b9ec1600", "B9EC160", "B9EC1600.csv", "DEADBEEF1"] {
            assert!(!is_local_only(name), "{name}");
        }
        assert!(is_save_backup("Roadmap 2027.docx", "~WRL0001.tmp"));
        assert!(is_save_backup("Contacts.csv", "B9EC1600"));
        assert!(!is_save_backup("~WRD0000.tmp", "Roadmap 2027.docx"));
        assert!(!is_save_backup("a.txt", "b.txt"));
    }

    #[test]
    fn folders_with_scratch_names_sync_like_any_other() {
        for name in ["20261230", "DEADBEEF", "build.tmp"] {
            let made = [plain(name, true)];
            assert_eq!(uploads(&made, &[]), [Upload::Folder { name: name.into(), existing: None }]);
            assert_eq!(uploads(&[plain(name, false)], &[]), [], "a file of that name is an app's");
            // Renamed on the server, it follows.
            let mut here = placeholder(name, "1", 5, true);
            here.is_dir = true;
            assert_eq!(holding(std::slice::from_ref(&here), "1"), Some(&here));
            let there = entry("1", "Renamed", true, 5);
            assert_eq!(
                reconcile(&[here], std::slice::from_ref(&there)),
                [Fix::Rename { from: name.into(), entry: there }]
            );
            assert_eq!(backup(name, true, "1", None), Backup::No);
        }
    }

    #[test]
    fn a_scratch_name_nobody_can_place_is_never_taken_for_the_document() {
        let server = [entry("1", "Report.docx", false, 5), entry("2", "old.tmp", false, 5)];
        assert_eq!(backup("~WRL0001.tmp", false, "1", Some(&server)), Backup::Of("Report.docx".into()));
        assert_eq!(backup("OLD.tmp", false, "2", Some(&server)), Backup::No, "a server file called that");
        assert_eq!(backup("Report.docx", false, "1", None), Backup::No);
        // No answer, or moved to another folder meanwhile.
        assert_eq!(backup("~WRL0001.tmp", false, "1", None), Backup::Unknown);
        assert_eq!(backup("~WRL0001.tmp", false, "9", Some(&server)), Backup::Unknown);
    }

    #[test]
    fn only_what_was_seen_here_is_replaced() {
        let there = entry("1", "b.txt", false, 7);
        let last = |id: &str, version| Some((id.to_string(), version));
        assert!(may_replace(last("1", 7).as_ref(), &there));
        assert!(!may_replace(last("1", 6).as_ref(), &there), "someone saved it since");
        assert!(!may_replace(last("2", 7).as_ref(), &there), "another file of that name");
        assert!(!may_replace(None, &there), "never shown here");
        assert!(may_replace(last("1", 0).as_ref(), &entry("1", "b", true, 7)));
    }

    #[test]
    fn a_pending_delete_is_not_undone() {
        let gone = HashSet::from(["1".to_string()]);
        assert!(Fix::Create(entry("1", "a.txt", false, 5)).undoes_delete(&gone));
        assert!(!Fix::Create(entry("2", "a.txt", false, 5)).undoes_delete(&gone));
        assert!(!Fix::Remove("a.txt".into()).undoes_delete(&gone));
    }

    #[test]
    fn only_untouched_contents_count_as_unedited() {
        let copy = |changed, size| Contents { changed, size, downloaded: true, read_only: false };
        assert!(is_unedited(copy(0, 16), Some(16)), "renamed");
        assert!(!is_unedited(copy(16, 16), Some(16)), "written over in place, the same size");
        assert!(!is_unedited(copy(0, 4096), Some(10_000)), "cut off at a whole page, which Windows does not count");
        assert!(!is_unedited(copy(0, 0), Some(16)), "emptied");
        assert!(!is_unedited(copy(0, 16), None), "nothing to compare it with");
        // Someone else edits it and has saved since: read-only here, it cannot have been cut.
        let read_only = |changed, size| Contents { read_only: true, ..copy(changed, size) };
        assert!(is_unedited(read_only(0, 16), None));
        assert!(!is_unedited(read_only(4, 16), None), "edited before it was made read-only");
        assert!(!is_unedited(read_only(0, 0), None));
        let partly = |changed, size| Contents { downloaded: false, ..copy(changed, size) };
        assert!(is_unedited(partly(0, 16), None), "never opened here");
        assert!(!is_unedited(partly(4, 16), None) && !is_unedited(partly(0, 8), Some(16)));

        let step = Upload::Changed { name: "a.txt".into(), id: "1".into(), base: 5 };
        assert_eq!(synced_size(&step, &[entry("1", "a.txt", false, 5)]), Some(3));
        assert_eq!(synced_size(&step, &[entry("1", "a.txt", false, 6)]), None, "another version's size says nothing");
    }

    #[test]
    fn of_two_folders_for_one_the_misnamed_goes() {
        let folder = |name: &str| Local { is_dir: true, ..placeholder(name, "1", 0, true) };
        let fixes = reconcile(&[folder("old"), folder("new")], &[entry("1", "new", true, 0)]);
        assert_eq!(fixes, [Fix::Remove("old".into())]);
    }

    #[test]
    fn what_is_in_use_or_deleted_here_is_left_alone() {
        let local = [placeholder("open.txt", "1", 5, true), placeholder("b.txt", "2", 5, true)];
        let server =
            [entry("1", "open.txt", false, 6), entry("2", "b.txt", false, 6), entry("3", "gone.txt", false, 5)];
        let fixes = resync(&local, &server, &["open.txt".into()], &HashSet::from(["3".to_string()]));
        assert_eq!(fixes, [Fix::Update { name: "b.txt".into(), entry: server[1].clone() }]);
    }

    #[test]
    fn a_rename_waits_for_its_name_to_be_free() {
        // On the server "b.txt" became "c.txt", then "a.txt" became "b.txt", over a deleted one.
        let local = [
            placeholder("a.txt", "1", 5, true),
            placeholder("b.txt", "2", 5, true),
            placeholder("c.txt", "3", 5, true),
        ];
        let server = [entry("1", "b.txt", false, 5), entry("2", "c.txt", false, 5), entry("4", "a.txt", false, 5)];
        let renamed = |from: &str, to: &Entry| Fix::Rename { from: from.into(), entry: to.clone() };
        assert_eq!(
            reconcile(&local, &server),
            [
                Fix::Remove("c.txt".into()),
                renamed("b.txt", &server[1]),
                renamed("a.txt", &server[0]),
                Fix::Create(server[2].clone()),
            ]
        );
        // Three went round, beside a swap of two; a new file here is in the way of neither.
        let here = ["a", "b", "c", "x", "y"].map(|name| placeholder(name, name, 5, true));
        let there = [("a", "b"), ("b", "c"), ("c", "a"), ("x", "y"), ("y", "x")];
        let there = there.map(|(id, name)| entry(id, name, false, 5));
        let ring = |of: &[usize]| Fix::Swap(of.iter().map(|i| (here[*i].name.clone(), there[*i].clone())).collect());
        assert_eq!(reconcile(&here, &there), [ring(&[0, 1, 2]), ring(&[3, 4])]);
        // Never over a file made here, which is still to be uploaded.
        let local = [placeholder("a.txt", "1", 5, true), plain("b.txt", false)];
        assert_eq!(reconcile(&local, &server[..1]), []);
    }

    #[test]
    fn lost_changes_are_looked_for_once_they_stop() {
        let s = std::time::Duration::from_secs;
        assert!(!rescan_due(s(10), s(1), s(2), s(60)));
        assert!(rescan_due(s(10), s(2), s(2), s(60)));
        assert!(rescan_due(s(60), s(0), s(2), s(60)), "a long unzip never stops");
    }

    #[test]
    fn a_save_backup_is_not_renamed_back() {
        // Word renamed the document to its backup name; the server still has the real name.
        let local = vec![placeholder("~WRL0001.tmp", "1", 5, true)];
        let server = vec![entry("1", "Roadmap 2027.docx", false, 5)];
        assert!(reconcile(&local, &server).is_empty());
    }

    #[test]
    fn plans_uploads() {
        let local = vec![
            plain("new.txt", false),
            plain("~$Report.docx", false),
            plain("Report.docx", false),
            plain("Folder", true),
            placeholder("edited.txt", "7", 5, false),
            placeholder("same.txt", "8", 5, true),
        ];
        let server = vec![entry("3", "report.docx", false, 5), entry("4", "folder", true, 5)];
        assert_eq!(
            uploads(&local, &server),
            vec![
                Upload::File { name: "new.txt".into(), replace: None },
                Upload::File { name: "Report.docx".into(), replace: Some("3".into()) },
                Upload::Folder { name: "Folder".into(), existing: Some("4".into()) },
                Upload::Changed { name: "edited.txt".into(), id: "7".into(), base: 5 },
            ]
        );
    }

    #[test]
    fn downloads_wait_for_their_real_name() {
        for name in ["Unconfirmed 1.crdownload", "setup.a1B2.zip.PART", "x.partial", "x.download", "x.opdownload"] {
            assert_eq!(uploads(&[plain(name, false)], &[]), [], "{name}");
        }
        assert_eq!(uploads(&[plain("part.zip", false), plain("x.part", true)], &[]).len(), 2);
        // One the server has syncs like any other, however it is saved.
        assert_eq!(uploads(&[placeholder("song.part", "1", 5, false)], &[]).len(), 1);
        assert_eq!(uploads(&[plain("song.part", false)], &[entry("1", "song.part", false, 5)]).len(), 1);
    }

    #[test]
    fn a_document_goes_where_its_file_goes() {
        use Place::{At, Backup, Gone, Here};
        assert_eq!(trail(false, vec![At("b")]), Trail::Moved("b"));
        assert_eq!(trail(true, vec![At("a~"), Here]), Trail::Moved("a~"), "what is there now is another one");
        assert_eq!(trail(false, vec![Gone, At("b")]), Trail::Moved("b"), "saved twice, then renamed");
        assert_eq!(trail::<&str>(false, vec![Gone]), Trail::Deleted);
        assert_eq!(trail::<&str>(true, vec![Gone]), Trail::Stays, "deleted and written again");
        assert_eq!(trail::<&str>(true, vec![Backup, Gone]), Trail::Stays, "a save of Word");
        assert_eq!(trail::<&str>(false, vec![Backup]), Trail::Backup, "in the middle of one");
        assert_eq!(trail::<&str>(false, vec![Here]), Trail::Stays);
    }

    #[test]
    fn retries_back_off_to_the_cap() {
        let (first, cap) = (std::time::Duration::from_millis(1500), std::time::Duration::from_secs(30));
        let waits: Vec<u64> = (1..=7).map(|n| retry_after(n, first, cap).as_millis() as u64).collect();
        assert_eq!(waits, [1500, 3000, 6000, 12000, 24000, 30000, 30000]);
        assert_eq!(retry_after(200, first, cap), cap);
    }

    #[test]
    fn a_save_names_the_version_it_came_from() {
        assert_eq!((base(0), base(3), base(OUTDATED)), (None, Some(3), Some(OUTDATED)));
    }
}
