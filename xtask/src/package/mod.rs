//! `cargo xtask package`: the desktop installers for this system, written to
//! `target/packages`. Each system's own tools do the work (NSIS, `hdiutil`, `dpkg-deb`,
//! `appimagetool`) on the files in `packaging/`; what has to be downloaded has a fixed
//! version and checksum (see `tools.rs`), so a release builds the way its tests did.
//!
//! The app's updater asks for the file names used here (`apps/tma-cloud/src/update/target.rs`).

mod linux;
mod macos;
mod tools;
mod windows;

use std::path::{Path, PathBuf};
use std::process::Command;

/// Why packaging stopped, for the person running it.
type Result<T = ()> = std::result::Result<T, String>;

/// What every system's package is made from.
struct Build {
    version: &'static str,
    /// The checkout.
    root: PathBuf,
    /// Where the finished installers go.
    out: PathBuf,
    /// Scratch space, emptied for every run.
    work: PathBuf,
}

impl Build {
    /// The app itself, built in release mode.
    fn binary(&self) -> PathBuf {
        self.root.join("target/release").join(format!("tma-cloud{}", std::env::consts::EXE_SUFFIX))
    }

    fn icon(&self, name: &str) -> PathBuf {
        self.root.join("apps/tma-cloud/assets/icons").join(name)
    }

    /// The finished file `tma-cloud_<version>_<rest>`.
    fn installer(&self, rest: &str) -> PathBuf {
        self.out.join(format!("tma-cloud_{}_{rest}", self.version))
    }
}

pub fn package() -> bool {
    match build() {
        Ok(()) => true,
        Err(why) => {
            eprintln!("error: {why}");
            false
        }
    }
}

fn build() -> Result {
    let root = std::path::absolute(".").map_err(|e| e.to_string())?;
    let out = root.join("target/packages");
    let build = Build { version: env!("CARGO_PKG_VERSION"), work: out.join("work"), out, root };
    run(Command::new("cargo").args(["build", "--release", "--locked", "-p", "tma-cloud"]))?;
    if build.out.exists() {
        std::fs::remove_dir_all(&build.out).map_err(|e| format!("cannot empty {}: {e}", build.out.display()))?;
    }
    create_dir(&build.work)?;
    match std::env::consts::OS {
        "windows" => windows::package(&build),
        "macos" => macos::package(&build),
        "linux" => linux::package(&build),
        other => Err(format!("there is no installer for {other}")),
    }
}

/// Run a command, showing it, and fail with its name when it does.
fn run(command: &mut Command) -> Result {
    println!("$ {command:?}");
    let name = command.get_program().to_string_lossy().into_owned();
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{name} failed ({status})")),
        Err(e) => Err(format!("cannot run {name}: {e}")),
    }
}

fn create_dir(path: &Path) -> Result {
    std::fs::create_dir_all(path).map_err(|e| format!("cannot create {}: {e}", path.display()))
}

/// Copy a file, creating the folder it goes in.
fn copy(from: &Path, to: &Path) -> Result {
    if let Some(parent) = to.parent() {
        create_dir(parent)?;
    }
    std::fs::copy(from, to).map(drop).map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn write(path: &Path, text: &str) -> Result {
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn size_kb(path: &Path) -> Result<u64> {
    let bytes = std::fs::metadata(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?.len();
    Ok(bytes.div_ceil(1024))
}
