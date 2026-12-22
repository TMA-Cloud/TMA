//! Windows: `packaging/windows/installer.nsi`, compiled by NSIS.

use std::path::PathBuf;
use std::process::Command;

use super::{Build, Result, run, size_kb, tools};

pub fn package(build: &Build) -> Result {
    let zip = tools::fetch(build, &tools::NSIS)?;
    // Windows' own tar reads zip files; the one Git Bash puts first in PATH does not.
    let tar = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_default().join("System32/tar.exe");
    run(Command::new(tar).arg("-xf").arg(zip).arg("-C").arg(&build.work))?;
    let nsis = std::fs::read_dir(&build.work)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|entry| entry.path().join("makensis.exe"))
        .find(|path| path.is_file())
        .ok_or("the NSIS download has no makensis.exe")?;

    let exe = build.binary();
    let mut command = Command::new(nsis);
    command.args(["/V3", "/WX", "/INPUTCHARSET", "UTF8"]);
    for (name, value) in [
        ("VERSION", build.version.to_string()),
        ("VERSION_NUMBERS", numbers(build.version).to_string()),
        ("SIZE_KB", size_kb(&exe)?.to_string()),
        ("EXE", exe.display().to_string()),
        ("ROOT", build.root.display().to_string()),
        ("OUTFILE", build.installer("x64-setup.exe").display().to_string()),
    ] {
        command.arg(format!("/D{name}={value}"));
    }
    run(command.arg(build.root.join("packaging/windows/installer.nsi")))
}

/// `4.1.0` of `4.1.0-rc.1`: a Windows file version holds numbers only.
fn numbers(version: &str) -> &str {
    version.split(['-', '+']).next().unwrap_or(version)
}

#[cfg(test)]
mod tests {
    use super::numbers;

    #[test]
    fn a_file_version_leaves_the_pre_release_out() {
        assert_eq!(numbers("4.1.0"), "4.1.0");
        assert_eq!(numbers("4.1.0-rc.1"), "4.1.0");
    }
}
