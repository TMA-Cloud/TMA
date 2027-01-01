//! What is written beside a save that is kept on this computer, and how it gets onto the
//! disk so that a crash or a power cut leaves all of it or nothing.

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use super::lock;

/// Where a save belongs: its account, server id, the content version it started from and
/// its drive path, a line each. The path is last, as it may hold anything. A new file has no
/// id, and a version only if it was written where a file was renamed to a backup name: that one's.
pub(super) struct Note {
    pub account: String,
    pub id: Option<String>,
    pub version: i64,
    pub path: String,
}

impl Note {
    pub fn text(&self) -> String {
        format!("{}\n{}\n{}\n{}", self.account, self.id.as_deref().unwrap_or_default(), self.version, self.path)
    }

    pub fn read(file: &Path) -> Option<Self> {
        Self::parse(&std::fs::read_to_string(file).ok()?)
    }

    pub fn parse(text: &str) -> Option<Self> {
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

/// The note of a save that is to be sent.
pub(super) const NOTE: &str = "txt";
/// The note of one that arrived after its file was deleted, and is to go to the trash.
pub(super) const UNWANTED: &str = "del";
/// The note of one whose file is being deleted: neither sent nor dropped until that is done.
pub(super) const ASIDE: &str = "aside";
/// The note of one whose file may be deleted: the server did not say so.
pub(super) const UNSURE: &str = "unsure";

pub(super) fn is_kind(file: &Path, kind: &str) -> bool {
    file.extension().is_some_and(|e| e == kind)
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
pub(super) fn create_private(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)
}

pub(super) fn write_synced(file: &Path, text: &str) -> std::io::Result<()> {
    let mut out = std::fs::File::create(file)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()
}

/// The kept save of the note `file` belongs elsewhere now.
pub(super) fn rewrite(file: &Path, note: &Note) {
    let draft = file.with_extension("new");
    if let Err(err) = write_synced(&draft, &note.text()).and_then(|()| std::fs::rename(&draft, file)) {
        log::warn!("[drive] a kept save of {} still goes by its old name: {err}", note.path);
    }
}

/// Windows syncs only what is open for writing.
pub(super) fn sync_file(file: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new().write(true).open(file)?.sync_all()
}

/// Move a file, also to another disk; there it gets its name once it is whole.
pub(super) fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to).or_else(|_| {
        let part = to.with_extension("part");
        std::fs::copy(from, &part)?;
        // The time it was saved is its time on the server too.
        std::fs::File::options().write(true).open(&part)?.set_modified(from.metadata()?.modified()?)?;
        sync_file(&part)?;
        std::fs::rename(&part, to)?;
        std::fs::remove_file(from)
    })
}

/// Files renamed in `dir` keep their new names through a power cut.
pub(super) fn sync_names(dir: &Path) -> std::io::Result<()> {
    if cfg!(unix) { std::fs::File::open(dir)?.sync_all() } else { Ok(()) }
}

pub(super) fn remove(note: &Path) {
    // The contents first: a note alone is dropped later, contents alone would stay for ever.
    for kind in ["data", NOTE, ASIDE, UNSURE] {
        let _ = std::fs::remove_file(note.with_extension(kind));
    }
}
