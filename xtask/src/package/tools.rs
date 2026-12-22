//! The packaging tools a system does not come with. Each is one release, checked against
//! its checksum: a tool that changes by itself breaks a release on the day it is made.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Build, Result, create_dir, run};

pub struct Tool {
    file: &'static str,
    url: &'static str,
    sha256: &'static str,
}

pub const NSIS: Tool = Tool {
    file: "nsis-3.13.zip",
    url: "https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.13/nsis-3.13.zip",
    sha256: "ba63dffc4410ee89193e1cb5a41989991bd77c61068da17e3156d136b7b0b3d8",
};

pub const APPIMAGETOOL: Tool = Tool {
    file: "appimagetool-1.9.1-x86_64.AppImage",
    url: "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage",
    sha256: "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0",
};

/// The start of every AppImage, which mounts the rest and runs it.
pub const APPIMAGE_RUNTIME: Tool = Tool {
    file: "appimage-runtime-20251108-x86_64",
    url: "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64",
    sha256: "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d",
};

/// The tool's file, downloaded unless this checkout already has it. The checksum is
/// compared every time, so a file changed since is refused too.
pub fn fetch(build: &Build, tool: &Tool) -> Result<PathBuf> {
    let folder = build.root.join("target/package-tools");
    create_dir(&folder)?;
    let file = folder.join(tool.file);
    if !file.exists() {
        let partial = folder.join(format!("{}.partial", tool.file));
        run(Command::new("curl").args(["-fsSL", "--retry", "3", "-o"]).arg(&partial).arg(tool.url))?;
        std::fs::rename(&partial, &file).map_err(|e| format!("cannot keep {}: {e}", file.display()))?;
    }
    let found = sha256(&file)?;
    if found != tool.sha256 {
        let _ = std::fs::remove_file(&file);
        return Err(format!("{} has the checksum {found}, not {}", tool.url, tool.sha256));
    }
    Ok(file)
}

/// The file's SHA-256, from the program each system has for it.
fn sha256(file: &Path) -> Result<String> {
    let mut command = match std::env::consts::OS {
        "windows" => Command::new("certutil"),
        "macos" => Command::new("shasum"),
        _ => Command::new("sha256sum"),
    };
    match std::env::consts::OS {
        "windows" => command.arg("-hashfile").arg(file).arg("SHA256"),
        "macos" => command.args(["-a", "256"]).arg(file),
        _ => command.arg(file),
    };
    let output = command.output().map_err(|e| format!("cannot check {}: {e}", file.display()))?;
    find_sha256(&String::from_utf8_lossy(&output.stdout))
        .ok_or_else(|| format!("no checksum for {}: {}", file.display(), String::from_utf8_lossy(&output.stderr)))
}

/// certutil puts the checksum on a line of its own, the others before the file name.
fn find_sha256(output: &str) -> Option<String> {
    let is_sum = |word: &&str| word.len() == 64 && word.bytes().all(|b| b.is_ascii_hexdigit());
    output.split_whitespace().find(is_sum).map(str::to_lowercase)
}

#[cfg(test)]
mod tests {
    use super::find_sha256;

    #[test]
    fn reads_the_checksum_each_system_prints() {
        let sum = "ba63dffc4410ee89193e1cb5a41989991bd77c61068da17e3156d136b7b0b3d8";
        let windows =
            format!("SHA256 hash of a b.zip:\r\n{}\r\nCertUtil: -hashfile completed.\r\n", sum.to_uppercase());
        assert_eq!(find_sha256(&windows).as_deref(), Some(sum));
        assert_eq!(find_sha256(&format!("{sum}  a b.zip\n")).as_deref(), Some(sum));
        assert_eq!(find_sha256("CertUtil: The system cannot find the file specified."), None);
    }
}
