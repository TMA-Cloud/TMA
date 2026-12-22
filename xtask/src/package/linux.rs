//! Linux: a .deb and an AppImage, from one tree of files. Build them on the oldest system
//! they should run on: a program needs the C library it was built with, or a newer one.

use std::path::Path;
use std::process::Command;

use super::{Build, Result, create_dir, run, size_kb, tools, write};

const ICONS: [&str; 4] = ["32x32", "128x128", "256x256", "512x512"];

pub fn package(build: &Build) -> Result {
    if std::env::consts::ARCH != "x86_64" {
        return Err(format!("the Linux packages are for x86_64, not {}", std::env::consts::ARCH));
    }
    deb(build)?;
    appimage(build)
}

/// The files both packages hold. `install` sets each one's mode, whatever the checkout and
/// this shell's umask say: everyone must be able to read them.
fn files(build: &Build, root: &Path) -> Result {
    let share = root.join("usr/share");
    let put =
        |mode: &str, from: &Path, to: &Path| run(Command::new("install").args(["-D", "-m", mode]).arg(from).arg(to));
    put("755", &build.binary(), &root.join("usr/bin/tma-cloud"))?;
    put("644", &build.root.join("packaging/linux/tma-cloud.desktop"), &share.join("applications/tma-cloud.desktop"))?;
    for size in ICONS {
        let icon = share.join(format!("icons/hicolor/{size}/apps/tma-cloud.png"));
        put("644", &build.icon(&format!("{size}.png")), &icon)?;
    }
    put("644", &build.root.join("LICENSE"), &share.join("doc/tma-cloud/copyright"))
}

fn deb(build: &Build) -> Result {
    let root = build.work.join("deb");
    files(build, &root)?;
    create_dir(&root.join("DEBIAN"))?;
    let control = control(build.version, size_kb(&build.binary())?, &glibc()?);
    write(&root.join("DEBIAN/control"), &control)?;
    // xz, since dpkg on Debian 11 cannot read the zstd that Ubuntu's writes by default.
    let mut dpkg = Command::new("dpkg-deb");
    run(dpkg.args(["--root-owner-group", "-Zxz", "--build"]).arg(&root).arg(build.installer("amd64.deb")))
}

/// The app opens most of these libraries while it runs, so tools that read the program do not
/// list them: the window (X11 and Wayland), OpenGL, D-Bus for the saved sign-in, and FUSE for
/// Cloud Drive. Vulkan is the faster way to draw.
fn control(version: &str, size_kb: u64, glibc: &str) -> String {
    // dpkg sorts `~` before nothing, so 4.1.0 replaces 4.1.0~rc.1.
    let version = version.replacen('-', "~", 1);
    format!(
        "Package: tma-cloud
Version: {version}
Architecture: amd64
Maintainer: TMA Cloud <https://github.com/TMA-Cloud/TMA>
Installed-Size: {size_kb}
Depends: libc6 (>= {glibc}), libgcc-s1, libdbus-1-3, fuse3, libegl1, libwayland-client0, libwayland-egl1, \
libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0
Recommends: libvulkan1, mesa-vulkan-drivers
Section: net
Priority: optional
Homepage: https://tma-cloud.github.io/Wiki
Description: TMA Cloud desktop app
 Your TMA Cloud files on the desktop: browse, upload and share, edit files in
 the computer's own apps, and Cloud Drive, which opens the store as a folder in
 every app's Open and Save dialogs.
"
    )
}

/// This system's C library version, which the packaged app needs at least.
fn glibc() -> Result<String> {
    let output = Command::new("getconf").arg("GNU_LIBC_VERSION").output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().last().map(str::to_string).ok_or_else(|| "getconf names no C library version".into())
}

fn appimage(build: &Build) -> Result {
    let root = build.work.join("TMA Cloud.AppDir");
    files(build, &root)?;
    let link = |target: &str, name: &str| run(Command::new("ln").args(["-s", target]).arg(root.join(name)));
    link("usr/bin/tma-cloud", "AppRun")?;
    link("usr/share/applications/tma-cloud.desktop", "tma-cloud.desktop")?;
    link("usr/share/icons/hicolor/256x256/apps/tma-cloud.png", "tma-cloud.png")?;
    link("tma-cloud.png", ".DirIcon")?;

    let tool = tools::fetch(build, &tools::APPIMAGETOOL)?;
    let runtime = tools::fetch(build, &tools::APPIMAGE_RUNTIME)?;
    run(Command::new("chmod").arg("755").arg(&tool))?;
    let out = build.installer("x86_64.AppImage");
    // It unpacks itself, as a container has no FUSE to mount it with.
    let mut pack = Command::new(&tool);
    pack.env("ARCH", "x86_64").args(["--appimage-extract-and-run", "--no-appstream", "--runtime-file"]);
    run(pack.arg(&runtime).arg(&root).arg(&out))?;
    run(Command::new("chmod").arg("755").arg(&out))
}

#[cfg(test)]
mod tests {
    use super::control;

    #[test]
    fn a_release_replaces_its_pre_release() {
        assert!(control("4.1.0-rc.1", 1, "2.35").contains("\nVersion: 4.1.0~rc.1\n"));
        assert!(control("4.1.0", 1, "2.35").contains("\nVersion: 4.1.0\n"));
    }
}
