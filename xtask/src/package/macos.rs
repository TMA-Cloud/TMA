//! macOS: the app bundle, on a disk image beside a link to Applications.

use std::process::Command;

use super::{Build, Result, copy, create_dir, read, run, write};

pub fn package(build: &Build) -> Result {
    let image = build.work.join("image");
    let contents = image.join("TMA Cloud.app/Contents");
    copy(&build.binary(), &contents.join("MacOS/tma-cloud"))?;
    create_dir(&contents.join("Resources"))?;
    copy(&build.icon("icon.icns"), &contents.join("Resources/icon.icns"))?;
    copy(&build.root.join("LICENSE"), &contents.join("Resources/LICENSE"))?;
    let plist = read(&build.root.join("packaging/macos/Info.plist"))?;
    write(&contents.join("Info.plist"), &plist.replace("@VERSION@", build.version))?;

    // No Apple certificate, so the signature names nobody; without one over the whole bundle
    // macOS calls the app damaged instead of asking about its developer.
    let app = image.join("TMA Cloud.app");
    run(Command::new("codesign").args(["--force", "--sign", "-"]).arg(&app))?;
    run(Command::new("codesign").args(["--verify", "--strict", "--deep"]).arg(&app))?;

    run(Command::new("ln").args(["-s", "/Applications"]).arg(image.join("Applications")))?;
    let dmg = build.installer(&format!("{}.dmg", std::env::consts::ARCH));
    // hdiutil now and then finds its own device busy on CI machines.
    let mut last = Ok(());
    for wait in [0, 10, 20, 30] {
        std::thread::sleep(std::time::Duration::from_secs(wait));
        let mut hdiutil = Command::new("hdiutil");
        hdiutil.args(["create", "-ov", "-volname", "TMA Cloud", "-fs", "HFS+", "-format", "UDZO", "-srcfolder"]);
        last = run(hdiutil.arg(&image).arg(&dmg));
        if last.is_ok() {
            break;
        }
    }
    last
}
