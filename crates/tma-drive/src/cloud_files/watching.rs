//! What is noticed in the folder: the watcher's events, and looking through folders where
//! those say too little.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use notify::EventKind;
use notify::event::{ModifyKind, RenameMode};

use super::local;
use super::worker::{QUIET, Shared, lock};
use crate::sync_plan;

/// Windows says so when changes come too fast to report, as in a large unzip. Every folder is
/// looked through once that stops, and this often while it goes on.
const RESCAN_MAX: Duration = Duration::from_secs(60);

impl Shared {
    /// What the folder watcher saw.
    pub(super) fn watched(&self, event: notify::Result<notify::Event>) {
        let event = match event {
            Ok(event) if !event.need_rescan() => event,
            lost => {
                log::info!("[drive] Windows lost track of changes; looking through every folder: {lost:?}");
                let now = Instant::now();
                let mut lost = lock(&self.lost);
                let first = lost.map_or(now, |(first, _)| first);
                *lost = Some((first, now));
                return;
            }
        };
        let renamed_from = lock(&self.renamed_from).take();
        for path in event.paths {
            match event.kind {
                EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                    *lock(&self.renamed_from) = Some(path.clone());
                }
                EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
                    if let Some(from) = &renamed_from {
                        self.see_renamed(from, &path);
                    }
                }
                EventKind::Remove(_) => {
                    self.note_missing(&path);
                    *lock(&self.renamed_from) = Some(path.clone());
                }
                // So Windows tells of a move to another folder. The file may never have been seen
                // before that. It asked about a placeholder.
                EventKind::Create(_) => {
                    if let Some(from) = renamed_from.as_ref().filter(|from| from.file_name() == path.file_name())
                        && local::stamp(&path).is_none()
                    {
                        self.see_renamed(from, &path);
                    }
                }
                _ => {}
            }
            if path.is_dir() {
                self.changed(path.clone());
            } else {
                self.see_document(&path);
            }
            if let Some(parent) = path.parent() {
                self.changed(parent.to_path_buf());
            }
        }
    }

    /// Queue every populated folder, so changes made while the app was closed upload.
    pub(super) fn scan_all(&self) {
        let mut queue = vec![self.root.clone()];
        while let Some(dir) = queue.pop() {
            if let Ok(folder) = local::read(&dir) {
                // Saved by writing a new file, and not sent yet.
                for item in folder.items.iter().filter(|i| !i.is_dir && i.stamp.is_none()) {
                    self.see_document(&dir.join(&item.name));
                }
                queue.extend(folder.populated);
            }
            self.look_into(dir);
        }
    }

    /// Queue the folders holding something to upload, once Windows has lost changes. Read
    /// here only, as there may be thousands of folders to ask the server about.
    pub(super) fn find_lost(&self) {
        {
            let mut lost = lock(&self.lost);
            let due = |(first, last): (Instant, Instant)| {
                sync_plan::rescan_due(first.elapsed(), last.elapsed(), QUIET, RESCAN_MAX)
            };
            if !lost.is_some_and(due) {
                return;
            }
            *lost = None;
        }
        self.find_unsent(vec![self.root.clone()]);
    }

    /// Look through the folder now called `top`, once that is quiet: what is still to be sent
    /// from the folders in it was noted under their old names.
    pub(super) fn look_through(&self, top: &Path) {
        lock(&self.renamed).insert(top.to_path_buf(), Instant::now());
    }

    pub(super) fn find_renamed(&self, quiet: Duration) {
        let tops: Vec<PathBuf> =
            lock(&self.renamed).extract_if(|_, at| at.elapsed() >= quiet).map(|(top, _)| top).collect();
        self.find_unsent(tops);
    }

    fn find_unsent(&self, mut queue: Vec<PathBuf>) {
        while let Some(dir) = queue.pop() {
            let Ok(folder) = local::read(&dir) else { continue };
            queue.extend(folder.populated);
            if !folder.busy.is_empty() || !sync_plan::uploads(&folder.items, &[]).is_empty() {
                lock(&self.dirty).entry(dir).or_insert_with(Instant::now);
            }
        }
    }
}
