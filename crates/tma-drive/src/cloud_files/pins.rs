//! "Always keep on this device" and "Free up space" in Explorer. Both only mark a file or
//! folder; the drive downloads or drops the contents. Downloads run on a thread of their own,
//! so a large one holds up no upload.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use super::cfapi::{self, Pin};
use super::local;
use super::refusals::carry;
use super::worker::{Again, Shared, lock};
use crate::core::Populate;

/// How long until a new wish is looked at if nothing wakes the thread.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// What was asked for in Explorer and is still to be done.
#[derive(Default)]
pub(super) struct Pins {
    asked: Mutex<HashMap<PathBuf, Again>>,
    wake: Condvar,
}

impl Pins {
    /// `from` is called `to` now, and what is in it is still wished for.
    pub fn renamed(&self, from: &Path, to: &Path) {
        carry(&self.asked, from, to, Again::hurry);
    }

    pub fn wake(&self) {
        self.wake.notify_all();
    }
}

impl Shared {
    /// Do for `path`, if it is marked in Explorer, what can be done at once, and leave the rest
    /// to `serve_pins`.
    pub(super) fn note_pin(&self, path: &Path) {
        let later = match cfapi::state(path) {
            Ok(Some(state)) if state.pin == Pin::Keep => state.partial,
            Ok(Some(state)) if state.pin == Pin::Free => local::free(path).is_err(),
            _ => false,
        };
        if later {
            lock(&self.pins.asked).entry(path.to_path_buf()).or_insert(Again::after(Duration::ZERO));
            self.pins.wake();
        }
    }

    /// The folder `dir` was just listed for a program: its items are marked like itself.
    pub(super) fn note_listed_pins(&self, dir: &Path) {
        if cfapi::state(dir).is_ok_and(|s| s.is_some_and(|s| s.pin == Pin::Keep)) {
            self.look_into(dir.to_path_buf());
        }
    }

    /// Download what is to be kept here, and free what a program had open, until the drive stops.
    pub(super) fn serve_pins(&self) {
        while !self.stopping() {
            let due = {
                let asked = lock(&self.pins.asked);
                asked.iter().find(|(_, again)| again.is_due()).map(|(path, again)| (path.clone(), *again))
            };
            let Some((path, again)) = due else {
                let asked = lock(&self.pins.asked);
                drop(self.pins.wake.wait_timeout(asked, LOOK_EVERY));
                continue;
            };
            let done = self.settle_pin(&path);
            if let Err(err) = &done {
                log::debug!("[drive] {} is kept or freed later: {err}", path.display());
            }
            let mut asked = lock(&self.pins.asked);
            match done {
                Ok(()) => drop(asked.remove(&path)),
                Err(_) => drop(asked.insert(path, again.later())),
            }
        }
    }

    fn settle_pin(&self, path: &Path) -> std::io::Result<()> {
        // Gone, or renamed: found again under its new name.
        if !path.exists() {
            return Ok(());
        }
        let Some(state) = cfapi::state(path)? else { return Ok(()) };
        match state.pin {
            Pin::Unset => Ok(()),
            Pin::Free => local::free(path),
            Pin::Keep if !state.partial => Ok(()),
            Pin::Keep => {
                let rel = self.rel(path).ok_or(std::io::ErrorKind::NotFound)?;
                if path.is_dir() {
                    // Its items are marked like the folder, and found once they are here.
                    self.populate(&rel);
                    return if cfapi::is_populated(path) { Ok(()) } else { Err(std::io::Error::other("not listed")) };
                }
                if !self.core.may_read(&rel) {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                local::download(path)
            }
        }
    }
}
