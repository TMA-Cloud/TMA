//! Cloud Drive in the desktop app: mounts after sign-in, unmounts on sign-out,
//! follows the server's save-only setting and drops cached listings when files
//! change elsewhere.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use tma_client::Client;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Off,
    Starting,
    Mounted(String),
    Failed(String),
    /// The OS piece (FUSE on Linux, a recent Windows) is missing.
    Unavailable(String),
}

/// How far the latest start of the drive has come.
#[derive(Default)]
struct Now {
    /// Which start this is; a stop counts as one.
    run: u64,
    status: Status,
    /// The mounted drive's mode, once the server said.
    save_only: Option<bool>,
    /// The running drive, for paths into it and save-only exceptions.
    core: Option<Arc<tma_drive::Core>>,
    /// Dropped to stop this start's thread.
    stop: Option<Sender<()>>,
    /// Mounts of this and earlier starts that are not unmounted yet.
    mounts: usize,
}

/// The desktop app's Cloud Drive; every clone is the same one.
#[derive(Clone, Default)]
pub struct Drive(Arc<(Mutex<Now>, Condvar)>);

/// One start of the drive. A stop does not wait for its thread, so that may still be
/// mounting or unmounting when the next start is under way: what it reports then is ignored.
#[derive(Clone)]
struct Run {
    drive: Drive,
    id: u64,
}

impl Run {
    /// Report how far this start has come; nothing happens once there was another start or a stop.
    fn update(&self, change: impl FnOnce(&mut Now)) {
        let mut now = self.drive.now();
        if now.run == self.id {
            change(&mut now);
        }
    }

    fn set(&self, status: Status) {
        self.update(|now| now.status = status);
    }

    /// Count a mount until the guard drops; `None` when this start is no longer wanted.
    fn mounting(&self) -> Option<Counted> {
        let mut now = self.drive.now();
        (now.run == self.id).then(|| {
            now.mounts += 1;
            Counted(self.drive.clone())
        })
    }
}

struct Counted(Drive);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.now().mounts -= 1;
        self.0.0.1.notify_all();
    }
}

impl Drive {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// End the start under way, if any, and begin the next at `status`.
    fn begin(&self, status: Status) -> (Run, Receiver<()>) {
        let (stop, stopped) = channel();
        let mut now = self.now();
        drop(now.stop.take());
        *now = Now { run: now.run + 1, status, stop: Some(stop), mounts: now.mounts, ..Now::default() };
        (Run { drive: self.clone(), id: now.run }, stopped)
    }

    pub fn status(&self) -> Status {
        self.now().status.clone()
    }

    /// A handle for finding items in the drive from background work.
    pub fn paths(&self) -> Paths {
        Paths(self.clone())
    }

    /// Whether the mounted drive is save-only, as the administrator set it.
    pub fn save_only(&self) -> Option<bool> {
        self.now().save_only
    }

    pub fn start(&self, client: &Client, ctx: egui::Context) {
        let (run, stopped) = self.begin(Status::Starting);
        let (client, thread_run) = (client.clone(), run.clone());
        let spawned = std::thread::Builder::new().name("cloud-drive".into()).spawn(move || {
            serve(client, &thread_run, &stopped);
            ctx.request_repaint();
        });
        if let Err(err) = spawned {
            run.set(Status::Failed(err.to_string()));
        }
    }

    /// Have the drive send what it holds and unmount, without waiting for it.
    pub fn stop(&self) {
        self.begin(Status::Off);
    }

    /// Wait until every stopped drive is unmounted, but no longer than `limit`: a thread
    /// cannot be joined with a time limit, so each mount is counted instead.
    /// False when time ran out.
    pub fn wait_unmounted(&self, limit: Duration) -> bool {
        let waited = self.0.1.wait_timeout_while(self.now(), limit, |now| now.mounts > 0);
        !waited.unwrap_or_else(|e| e.into_inner()).1.timed_out()
    }
}

/// Why an item has no path in the drive.
pub enum NoPath {
    NotConnected,
    /// Its name or a folder's cannot be used on this computer, so the drive does not show it.
    Name,
}

/// Finds items inside the mounted drive; cheap to clone and send.
#[derive(Clone)]
pub struct Paths(Drive);

impl Paths {
    /// The mounted drive's core, while there is one.
    pub fn core(&self) -> Option<Arc<tma_drive::Core>> {
        self.0.now().core.clone()
    }

    /// An item's path in the mounted drive, from its server folder names and name.
    /// Other apps may read it for `time` even in save-only mode: the user opened or
    /// copied it from TMA Cloud on purpose.
    pub fn local_path(&self, folders: &[String], name: &str, time: Duration) -> Result<std::path::PathBuf, NoPath> {
        let Status::Mounted(point) = self.0.status() else {
            return Err(NoPath::NotConnected);
        };
        let core = self.core().ok_or(NoPath::NotConnected)?;
        let rel = core.local_path(folders, name).ok_or(NoPath::Name)?;
        core.allow_read(&rel, time);
        let mut path = std::path::PathBuf::from(crate::host::drive_root(&point));
        path.extend(rel.split('\\').filter(|p| !p.is_empty()));
        Ok(path)
    }

    /// Where the item `reveal` looked for at `path` really is, or None if it is not
    /// there. Windows: a file the server renamed keeps its old name in the drive while
    /// a program holds it open, so it is found by `id`, and other apps may read it for `time`.
    #[cfg_attr(not(windows), expect(unused_variables, reason = "only Cloud Files can lag behind a rename"))]
    pub fn locate(&self, path: &std::path::Path, id: &str, time: Duration) -> Option<std::path::PathBuf> {
        if path.exists() {
            return Some(path.to_path_buf());
        }
        #[cfg(windows)]
        {
            let found = tma_drive::cloud_files::find(path.parent()?, id)?;
            let Status::Mounted(point) = self.0.status() else {
                return None;
            };
            let rest = found.strip_prefix(crate::host::drive_root(&point)).ok()?;
            let rel: Vec<String> = rest.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            self.core()?.allow_read(&format!("\\{}", rel.join("\\")), time);
            Some(found)
        }
        #[cfg(not(windows))]
        None
    }

    /// Make sure `path` is there for other programs. A folder's items appear only once
    /// it is listed, so a file in a folder never browsed cannot be opened or copied yet:
    /// list each folder on the way. Cloud Files never lists for this app's own process,
    /// so there the drive fills them in itself. Blocking; the listings come from the server.
    pub fn reveal(&self, path: &std::path::Path) {
        let Status::Mounted(point) = self.0.status() else { return };
        let Ok(rest) = path.strip_prefix(crate::host::drive_root(&point)) else { return };
        if let Some(core) = self.core() {
            let parts: Vec<String> = rest
                .parent()
                .into_iter()
                .flat_map(|p| p.components())
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            core.populate(&format!("\\{}", parts.join("\\")));
        }
        let mut dir = std::path::PathBuf::from(crate::host::drive_root(&point));
        for part in rest.parent().into_iter().flat_map(|p| p.components()) {
            dir.push(part);
            if let Ok(items) = std::fs::read_dir(&dir) {
                items.for_each(drop);
            }
        }
    }
}

/// `tma-cloud --forget-drive`, run by the uninstaller: unregister the Cloud Files
/// folder so no placeholders are left that can never open again.
/// In the demo profile only the demo folder goes, so a real drive stays connected.
#[cfg(windows)]
pub fn forget() {
    let result = match crate::profile::drive_folder() {
        Some(folder) => tma_drive::cloud_files::forget_folder(std::path::Path::new(&folder)),
        None => tma_drive::cloud_files::forget_all(),
    };
    if let Err(err) = result {
        log::warn!("Cloud Drive forget: {err}");
    }
}

/// Mounts elsewhere end with the app; there is nothing to clean up.
#[cfg(not(windows))]
pub fn forget() {}

/// A mounted drive of whichever adapter this system uses; dropping it unmounts.
type Guard = Box<dyn std::any::Any>;

/// Windows: a Cloud Files folder, built in since Windows 10 1709.
#[cfg(windows)]
fn mount(core: Arc<tma_drive::Core>) -> Result<(String, Guard), Status> {
    if !tma_drive::is_available() {
        return Err(Status::Unavailable("Cloud Drive needs Windows 10 version 1709 or later.".into()));
    }
    let m = tma_drive::mount(core, crate::profile::name(), crate::profile::drive_folder().as_deref())
        .map_err(Status::Failed)?;
    Ok((m.mount_point.clone(), Box::new(m)))
}

/// macOS mounts a local NFS share with its built-in client; Linux uses FUSE.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn mount(core: Arc<tma_drive::Core>) -> Result<(String, Guard), Status> {
    if !tma_drive::is_available() {
        let hint = if cfg!(target_os = "macos") {
            "Cloud Drive needs the system NFS client."
        } else {
            "Install FUSE (the fuse3 package) to use Cloud Drive."
        };
        return Err(Status::Unavailable(hint.into()));
    }
    let m = tma_drive::mount(core, crate::profile::name(), crate::profile::drive_folder().as_deref())
        .map_err(Status::Failed)?;
    Ok((m.mount_point.clone(), Box::new(m)))
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn serve(client: Client, run: &Run, stopped: &Receiver<()>) {
    // FUSE and NFS keep open files here; Cloud Files streams and never uses it.
    let Some(staging) = dirs::cache_dir().map(|d| d.join(crate::profile::name()).join("drive")) else {
        run.set(Status::Failed("No folder for the drive's open files".into()));
        return;
    };
    let backend: Arc<dyn tma_drive::Backend> = Arc::new(tma_drive::ClientBackend::new(client.clone()));
    // Windows refuses some characters in names; they map to look-alikes and back.
    let core = match tma_drive::Core::new(backend.clone(), staging, cfg!(windows)) {
        // The system may empty the cache folder, and a kept save can be the only copy there is.
        Ok(core) => Arc::new(match dirs::data_local_dir() {
            Some(data) => core.keep_in(data.join(crate::profile::name()).join("unsaved")),
            None => core,
        }),
        Err(err) => {
            run.set(Status::Failed(err.to_string()));
            return;
        }
    };
    // Until the server answers, the drive stays save-only: the safer of the two modes.
    let save_only = backend.save_only();
    core.deny_read.store(save_only.as_ref().copied().unwrap_or(true), Ordering::Relaxed);
    if let Ok(save_only) = save_only {
        run.update(|now| now.save_only = Some(save_only));
    }
    // Signed out or closed while the server was slow to answer: nothing to mount any more.
    let Some(counted) = run.mounting() else { return };
    let (point, mounted) = match mount(core.clone()) {
        Ok(m) => m,
        Err(err) => {
            run.set(err);
            return;
        }
    };
    log::info!("Cloud Drive mounted at {point}");
    run.update(|now| {
        now.core = Some(core.clone());
        now.status = Status::Mounted(point);
    });
    let events_core = core.clone();
    // A change made anywhere (web, another device) shows up in the drive at once.
    let _events = tma_client::events::subscribe(&client, Arc::new(move |_| events_core.changed_elsewhere()));
    let polling = Arc::new(AtomicBool::new(true));
    let (poll_core, poll_flag, poll_run) = (core.clone(), polling.clone(), run.clone());
    let _ = std::thread::Builder::new().name("drive-mode".into()).spawn(move || {
        while poll_flag.load(Ordering::Relaxed) {
            for _ in 0..60 {
                if !poll_flag.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            if let Ok(save_only) = poll_core.backend().save_only() {
                poll_core.deny_read.store(save_only, Ordering::Relaxed);
                poll_run.update(|now| now.save_only = Some(save_only));
            }
        }
    });
    // Ends when the start's other end is dropped.
    let _ = stopped.recv();
    polling.store(false, Ordering::Relaxed);
    drop(mounted);
    drop(counted);
    log::info!("Cloud Drive unmounted");
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn serve(_client: Client, run: &Run, _stopped: &Receiver<()>) {
    run.set(Status::Unavailable("Cloud Drive is not available on this system.".into()));
}

#[cfg(test)]
impl Drive {
    /// A mount that lasts until the returned guard drops.
    pub fn mounted_for_test(&self) -> impl Send + use<> {
        self.begin(Status::Starting).0.mounting()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Signed out while the first drive was still mounting, then signed in again.
    #[test]
    fn an_older_start_changes_nothing() {
        let drive = Drive::default();
        let (old, stopped) = drive.begin(Status::Starting);
        drive.stop();
        assert!(stopped.recv().is_err(), "the thread is told to stop");
        old.set(Status::Mounted("old".into()));
        assert_eq!(drive.status(), Status::Off);
        assert!(old.mounting().is_none(), "nothing is mounted for someone who left");

        let (new, _stopped) = drive.begin(Status::Starting);
        old.set(Status::Failed("old".into()));
        assert_eq!(drive.status(), Status::Starting);
        new.set(Status::Mounted("new".into()));
        new.update(|now| now.save_only = Some(true));
        old.update(|now| *now = Now::default());
        assert_eq!((drive.status(), drive.save_only()), (Status::Mounted("new".into()), Some(true)));
    }

    #[test]
    fn closing_waits_for_every_mount_but_not_for_ever() {
        let drive = Drive::default();
        let short = Duration::from_millis(20);
        assert!(drive.wait_unmounted(Duration::ZERO), "no drive, no wait");
        let first = drive.begin(Status::Starting).0.mounting();
        // Signing in again does not forget the drive that is still sending its files.
        let second = drive.begin(Status::Starting).0.mounting();
        drive.stop();
        drop(second);
        assert!(!drive.wait_unmounted(short));
        let unmounting = std::thread::spawn(move || {
            std::thread::sleep(short);
            drop(first);
        });
        assert!(drive.wait_unmounted(Duration::from_secs(30)));
        assert!(unmounting.join().is_ok());
    }
}
