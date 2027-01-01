//! Mounting the drive, and closing it.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fuser::{Config, MountOption};

use super::files::Files;
use super::{CloudFuse, Drive};
use crate::core::Core;
use crate::ids::IdTable;

/// Whether FUSE is usable here (the device and the mount helper exist).
pub fn is_available() -> bool {
    Path::new("/dev/fuse").exists()
}

/// A mounted drive; dropping it unmounts, and keeps what programs had not saved yet.
pub struct Mounted {
    session: Option<fuser::BackgroundSession>,
    drive: Arc<Drive>,
    pub mount_point: String,
    pub core: Arc<Core>,
}

impl Drop for Mounted {
    fn drop(&mut self) {
        // Programs that save right now get a few seconds; what is still open then stays
        // open to them, but gives errors.
        drop(self.session.take());
        self.core.keep_all(self.drive.files.shut());
    }
}

/// The folder the drive appears at: "TMA Cloud" in the home folder.
pub fn default_mount_point() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("TMA Cloud"))
}

/// A crash leaves a mount nothing answers for, which takes up the drive's folder.
fn clear_dead_mount(point: &Path) {
    if !std::fs::metadata(point).is_err_and(|e| e.raw_os_error() == Some(libc::ENOTCONN)) {
        return;
    }
    log::warn!("[drive] unmounting what a crash left at {}", point.display());
    for helper in ["fusermount3", "fusermount"] {
        let unmounted = std::process::Command::new(helper).args(["-u", "-z", "--"]).arg(point).output();
        if unmounted.is_ok_and(|out| out.status.success()) {
            return;
        }
    }
}

pub fn mount(core: Arc<Core>, label: &str, at: Option<&str>) -> Result<Mounted, String> {
    let point = match at {
        Some(p) => PathBuf::from(p),
        None => default_mount_point().ok_or("No home folder to mount TMA Cloud in")?,
    };
    clear_dead_mount(&point);
    std::fs::create_dir_all(&point).map_err(|e| format!("Cannot create {}: {e}", point.display()))?;
    let meta = std::fs::metadata(&point).map_err(|e| e.to_string())?;
    let drive = Arc::new(Drive {
        core: core.clone(),
        inodes: Mutex::new(IdTable::default()),
        files: Files::default(),
        uid: meta.uid(),
        gid: meta.gid(),
    });
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("tma-cloud".into()),
        MountOption::Subtype(label.to_lowercase().replace(' ', "-")),
        MountOption::DefaultPermissions,
    ];
    let session = fuser::spawn_mount(CloudFuse(drive.clone()), &point, &config)
        .map_err(|e| format!("Cannot mount at {}: {e}", point.display()))?;
    core.keep_retrying();
    Ok(Mounted { session: Some(session), drive, mount_point: point.display().to_string(), core })
}
