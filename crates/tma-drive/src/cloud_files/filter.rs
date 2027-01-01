//! What Windows asks of the sync engine: list a folder being browsed, download
//! a file being opened, and agree to deletes and renames of placeholders.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cloud_files::cfapi::{Handler, NewPlaceholder, Refusal, Request};
use crate::cloud_files::local;
use crate::cloud_files::renames::Renamed;
use crate::cloud_files::worker::{Shared, lock};
use crate::core::Populate;
use crate::paths;
use crate::sync_plan::Stamp;

/// Transfers must be whole 4 KiB pages, except the last one.
const PAGE: usize = 4096;
const CHUNK: usize = 1024 * 1024;
/// Windows gives up on a request after 60 seconds.
const RENAME_WITHIN: Duration = Duration::from_secs(40);
const LIST_WITHIN: Duration = Duration::from_secs(54);
/// Windows asks three times in a row for a folder it got no listing of, and the program waits
/// for all: when that took too long, it is refused at once for this long.
const ASKED_AGAIN: Duration = Duration::from_secs(1);

pub struct Filter {
    shared: Arc<Shared>,
    /// Folders the server did not list in time, and when that was.
    too_slow: Mutex<HashMap<PathBuf, Instant>>,
}

/// Connected while clearing a folder with the app closed: without a connected
/// engine Windows refuses even to delete placeholders.
pub struct Idle;

impl Handler for Idle {
    fn fetch_data(&self, _request: &Request) -> Result<(), Refusal> {
        Err(Refusal::NotRunning)
    }

    fn fetch_placeholders(&self, _request: &Request) -> Result<(), Refusal> {
        Err(Refusal::NotRunning)
    }

    fn delete(&self, request: &Request) -> Result<(), Refusal> {
        request.allow_delete().map_err(|e| unsuccessful("delete", e))
    }

    fn rename(&self, request: &Request, _target: &Path, _in_scope: bool) -> Result<(), Refusal> {
        request.allow_rename().map_err(|e| unsuccessful("rename", e))
    }
}

/// Changes the engine makes itself (resyncing) need no server call.
fn ours(request: &Request) -> bool {
    request.process_id() == std::process::id()
}

fn unsuccessful(what: &str, err: impl std::fmt::Display) -> Refusal {
    log::warn!("[drive] {what}: {err}");
    Refusal::Unsuccessful
}

/// Do `work` for a request, but answer within `limit`, if need be with a refusal: programs wait
/// for it. What the work came to after that goes to `late`.
fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
    late: impl FnOnce(Result<T, Refusal>) + Send + 'static,
) -> Result<T, Refusal> {
    // Without room in the channel, a result nobody waits for any more comes back.
    let (answer, answered) = std::sync::mpsc::sync_channel(0);
    let run = move || {
        if let Err(unheard) = answer.send(work()) {
            late(unheard.0);
        }
    };
    std::thread::Builder::new()
        .name("cloud-drive-request".into())
        .spawn(run)
        .map_err(|e| unsuccessful("request", e))?;
    answered.recv_timeout(limit).map_err(|err| match err {
        RecvTimeoutError::Timeout => {
            log::warn!("[drive] the server is too slow to answer; the request was refused");
            Refusal::TimedOut
        }
        RecvTimeoutError::Disconnected => Refusal::Unsuccessful,
    })?
}

impl Filter {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self { shared, too_slow: Mutex::default() }
    }

    fn was_too_slow(&self, folder: &Path) -> bool {
        let mut too_slow = lock(&self.too_slow);
        too_slow.retain(|_, at| at.elapsed() < ASKED_AGAIN);
        too_slow.contains_key(folder)
    }

    fn hydrate(&self, request: &Request) -> Result<(), Refusal> {
        let core = &self.shared.core;
        let path = request.path();
        let rel = self.shared.rel(path).map(|rel| self.shared.backup_of(&rel, request.identity()).unwrap_or(rel));
        if !rel.is_some_and(|rel| core.may_read(&rel)) {
            log::info!("[drive] save-only: refused to open {}", path.display());
            return Err(Refusal::AccessDenied);
        }
        let stamp = Stamp::decode(request.identity()).ok_or(Refusal::InvalidRequest)?;
        log::debug!("[drive] download {}", path.display());
        let size = request.file_size();
        // Straight from the server into the placeholder: whole pages, the last one may be short.
        let mut pending: Vec<u8> = Vec::with_capacity(CHUNK);
        let mut offset = 0u64;
        let outdated = |what: &str| {
            // Someone saved it since: the next try finds it as it is now.
            self.shared.relist(path.parent().unwrap_or(&self.shared.root));
            format!("the server copy is {what} than the file")
        };
        let flush = |pending: &mut Vec<u8>, offset: &mut u64| -> Result<(), String> {
            // Windows refuses what does not end with the file, and after some such tries may not
            // answer the programs that read it for a minute.
            if *offset + pending.len() as u64 > size {
                return Err(outdated("longer"));
            }
            request.write(pending, *offset).map_err(|e| format!("transfer: {e}"))?;
            *offset += pending.len() as u64;
            pending.clear();
            request.progress(size, *offset);
            Ok(())
        };
        let mut sink = |chunk: &[u8]| -> Result<(), String> {
            if ours(request) && self.shared.stopping() {
                return Err("the drive stops".into());
            }
            pending.extend_from_slice(chunk);
            if pending.len() >= CHUNK {
                let whole = pending.len() - pending.len() % PAGE;
                let rest = pending.split_off(whole);
                flush(&mut pending, &mut offset)?;
                pending = rest;
            }
            Ok(())
        };
        core.backend().download_with(&stamp.id, &mut sink).map_err(|e| unsuccessful("download", e))?;
        if offset + (pending.len() as u64) < size {
            return Err(unsuccessful("download", outdated("shorter")));
        }
        if !pending.is_empty() {
            flush(&mut pending, &mut offset).map_err(|e| unsuccessful("download", e))?;
        }
        Ok(())
    }
}

impl Handler for Filter {
    fn fetch_data(&self, request: &Request) -> Result<(), Refusal> {
        self.hydrate(request)
    }

    fn fetch_placeholders(&self, request: &Request) -> Result<(), Refusal> {
        let rel = self.shared.rel(request.path()).ok_or(Refusal::NotUnderSyncRoot)?;
        log::debug!("[drive] list {rel}");
        let id = Stamp::decode(request.identity()).map(|stamp| stamp.id);
        // Asked for from now on, not a moment ago.
        let (told, moves) = (self.shared.told.load(Ordering::Relaxed), lock(&self.shared.moves).count);
        self.shared.core.invalidate(&rel);
        let (shared, late, late_rel) = (self.shared.clone(), self.shared.clone(), rel.clone());
        // Too late for this request: fill the folder, so it is there when it is opened again.
        if self.was_too_slow(request.path()) {
            return Err(Refusal::TimedOut);
        }
        let listed =
            within(LIST_WITHIN, move || shared.listing(&rel, id.as_deref()), move |_| late.populate(&late_rel));
        if matches!(listed, Err(Refusal::TimedOut)) {
            lock(&self.too_slow).insert(request.path().to_path_buf(), Instant::now());
        }
        let (id, entries) = listed?;
        // Made here before the folder was listed, so not what the server has under that name.
        let here: Vec<String> = std::fs::read_dir(request.path())
            .map(|items| items.flatten().map(|i| paths::key(&i.file_name().to_string_lossy())).collect())
            .unwrap_or_default();
        let placeholders: Vec<NewPlaceholder> = entries.iter().filter_map(local::placeholder).collect();
        request.list(&placeholders).map_err(|e| unsuccessful("placeholders", e))?;
        // Listed now, so server changes in it must reach it, not wait for the next full pass.
        self.shared.note_first_listing(id, request.path(), told);
        if self.shared.note_listed(request.path(), &entries, &here, moves).is_none() {
            // It may have got another name before that.
            self.shared.relist_tree(&self.shared.root);
        }
        self.shared.note_listed_pins(request.path());
        Ok(())
    }

    fn delete(&self, request: &Request) -> Result<(), Refusal> {
        log::debug!("[drive] delete {}", request.path().display());
        let is_dir = request.path().is_dir();
        request.allow_delete().map_err(|e| unsuccessful("delete", e))?;
        if !ours(request) {
            self.shared.left(request.path(), request.identity(), is_dir);
        }
        Ok(())
    }

    fn rename(&self, request: &Request, to: &Path, in_scope: bool) -> Result<(), Refusal> {
        if ours(request) {
            return request.allow_rename().map_err(|e| unsuccessful("rename", e));
        }
        let (from, is_dir) = (request.path(), request.path().is_dir());
        log::debug!("[drive] rename {} -> {}", from.display(), to.display());
        if !in_scope {
            // Moved out of the drive: it leaves the cloud, as with any synced folder.
            request.allow_rename().map_err(|e| unsuccessful("rename", e))?;
            self.shared.left(from, request.identity(), is_dir);
            return Ok(());
        }
        let _turn = self.shared.start_renaming(from, to);
        let item =
            Renamed { from: from.to_path_buf(), to: to.to_path_buf(), identity: request.identity().to_vec(), is_dir };
        let (shared, late, late_item, asked) = (self.shared.clone(), self.shared.clone(), item.clone(), item.clone());
        let until = Instant::now() + RENAME_WITHIN;
        within(
            RENAME_WITHIN,
            move || shared.core.reusing_listings(|| shared.follow_rename(&item, until)),
            // The program was told that it failed, so the folder goes by the server.
            move |_| {
                [&late_item.from, &late_item.to].into_iter().filter_map(|p| p.parent()).for_each(|d| late.relist(d))
            },
        )?;
        request.allow_rename().map_err(|e| unsuccessful("rename", e))?;
        self.shared.settle_rename(&asked);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[test]
    fn a_slow_server_gets_a_refusal_in_time() {
        let ms = Duration::from_millis;
        assert_eq!(within(ms(5000), || Ok(1), |_| ()), Ok(1));
        assert_eq!(within(ms(5000), || Err::<u8, _>(Refusal::InUse), |_| ()), Err(Refusal::InUse));
        let heard = Arc::new(AtomicU32::new(0));
        let late = heard.clone();
        let slow = move || {
            std::thread::sleep(ms(200));
            Ok(7)
        };
        let started = Instant::now();
        let answer = within(ms(20), slow, move |came| late.store(came.unwrap_or(0), Ordering::Relaxed));
        assert_eq!(answer, Err(Refusal::TimedOut));
        assert!(started.elapsed() < ms(200));
        while heard.load(Ordering::Relaxed) != 7 {
            assert!(started.elapsed() < ms(10_000), "the late answer is used");
            std::thread::sleep(ms(5));
        }
    }
}
