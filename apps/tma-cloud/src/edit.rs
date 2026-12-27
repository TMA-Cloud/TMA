//! Edit in a desktop app: open the file where it already is, in the Cloud Drive
//! folder. Windows downloads it when the app opens it, and the drive uploads
//! every save (and any Save As copy beside it), so no other copy is kept.

use std::time::Duration;

use tma_client::Client;
use tma_core::api::FileItem;

use crate::drive::{NoPath, Paths};
use crate::notify_ui::Notifier;

/// How long an opened file stays readable in save-only mode: a working session.
const EDIT_WINDOW: Duration = Duration::from_secs(12 * 3600);

/// Types that run code, install something or change settings when opened, so a file someone
/// else put in the cloud never does on a double click. From the attachments Outlook blocks,
/// with those of macOS and Linux; Access databases and certificates stay openable.
const BLOCKED_EXTS: &[&str] = &[
    // Programs and installers.
    "exe",
    "com",
    "pif",
    "scr",
    "cpl",
    "dll",
    "ocx",
    "sys",
    "jar",
    "jnlp",
    "msi",
    "msp",
    "mst",
    "msu",
    "msix",
    "msixbundle",
    "appx",
    "appxbundle",
    "appinstaller",
    "application",
    "appref-ms",
    "xbap",
    "gadget",
    "vsix",
    "app",
    "pkg",
    "mpkg",
    "dmg",
    "deb",
    "rpm",
    "appimage",
    "run",
    "flatpakref",
    "snap",
    // Scripts.
    "bat",
    "cmd",
    "vb",
    "vbe",
    "vbs",
    "js",
    "jse",
    "ws",
    "wsc",
    "wsf",
    "wsh",
    "hta",
    "sct",
    "shb",
    "shs",
    "ps1",
    "ps1xml",
    "ps2",
    "ps2xml",
    "psc1",
    "psc2",
    "psd1",
    "psm1",
    "pssc",
    "cdxml",
    "msh",
    "msh1",
    "msh2",
    "mshxml",
    "msh1xml",
    "msh2xml",
    "py",
    "pyc",
    "pyo",
    "pyw",
    "pyz",
    "pyzw",
    "pl",
    "rb",
    "sh",
    "bash",
    "zsh",
    "fish",
    "csh",
    "ksh",
    "command",
    "tool",
    "terminal",
    "scpt",
    "scptd",
    "applescript",
    "workflow",
    "action",
    "bas",
    "xll",
    "wll",
    // Shortcuts, settings and what opens something else.
    "lnk",
    "url",
    "website",
    "webloc",
    "inetloc",
    "fileloc",
    "desktop",
    "scf",
    "library-ms",
    "search-ms",
    "searchconnector-ms",
    "settingcontent-ms",
    "appcontent-ms",
    "theme",
    "themepack",
    "deskthemepack",
    "reg",
    "inf",
    "ins",
    "isp",
    "its",
    "msc",
    "osd",
    "grp",
    "job",
    "rdp",
    "wsb",
    "webpnp",
    "printerexport",
    "diagcab",
    "diagpkg",
    "mobileconfig",
    "udl",
    "chm",
    "hlp",
    "ade",
    "adp",
    "mde",
    "accde",
    "mad",
    "maf",
    "mag",
    "mam",
    "maq",
    "mar",
    "mas",
    "mau",
    "mav",
    "maw",
    "mda",
    "mdt",
    "mdw",
    "mdz",
    "mcf",
    // Disk images: what is inside loses the mark that it came from elsewhere.
    "iso",
    "img",
    "vhd",
    "vhdx",
];

const BLOCKED: &str = "Programs and scripts can't be opened from the cloud. Download the file to run it.";

fn blocked(name: &str) -> bool {
    // The system ignores dots and spaces at the end when it picks what runs a file.
    BLOCKED_EXTS.contains(&tma_core::names::extension_of(name.trim_end_matches(['.', ' '])).as_str())
}

pub fn open(paths: Paths, client: Client, file: FileItem, notifier: Notifier) {
    if blocked(&file.name) {
        notifier.opened(&file.id);
        notifier.error(BLOCKED);
        return;
    }
    tma_client::rt::spawn(async move {
        let info = match client.info(&file.id).await {
            Ok(info) => info,
            Err(err) => {
                notifier.opened(&file.id);
                notifier.error(format!("Cannot open {}: {}", file.name, err.message));
                return;
            }
        };
        let path = match paths.local_path(&info.location_path, &info.name, EDIT_WINDOW) {
            Ok(path) => path,
            Err(why) => {
                notifier.opened(&file.id);
                notifier.error(match why {
                    NoPath::NotConnected => format!(
                        "Cannot open {} in a desktop app because Cloud Drive is not connected. See Settings → Desktop app.",
                        file.name
                    ),
                    NoPath::Name => format!(
                        "Cannot open {} in a desktop app: its name or its folder's can't be used on this computer.",
                        file.name
                    ),
                });
                return;
            }
        };
        // Opening by path can block while Windows downloads the file; keep it off the async workers.
        let _ = std::thread::Builder::new().name("open-in-app".into()).spawn(move || {
            paths.reveal(&path);
            // The launcher reports nothing back, so a path that is not there would only spin the ring.
            let Some(path) = paths.locate(&path, &file.id, EDIT_WINDOW) else {
                notifier.opened(&file.id);
                notifier.error(format!(
                    "Cannot open {}: Cloud Drive has not caught up with it yet. Try again in a moment.",
                    file.name
                ));
                return;
            };
            // Its name when the click came may not be the one it has by now.
            if path.file_name().is_none_or(|n| blocked(&n.to_string_lossy())) {
                notifier.opened(&file.id);
                notifier.error(BLOCKED);
                return;
            }
            let opened = launch(&path, &file.name, &notifier);
            // Its name in the drive, which the program shows: the old one until a rename catches up.
            #[cfg(windows)]
            let shown_as = path.file_name().map_or_else(|| file.name.clone(), |n| n.to_string_lossy().into_owned());
            // The ring turns until the program shows the file: a program that takes seconds
            // to start must not look as if the click did nothing, or people click again.
            #[cfg(windows)]
            let shown = opened && wait_until_shown(&shown_as);
            notifier.opened(&file.id);
            #[cfg(windows)]
            if shown {
                hold_while_shown(&paths, &file.id, &shown_as);
            }
            #[cfg(not(windows))]
            let _ = opened;
        });
    });
}

/// How long a program gets to show the file in a window title; the opening ring stops then
/// even for a program whose title never names its file.
#[cfg(windows)]
const APPEAR: Duration = Duration::from_secs(15);
/// How long the title may stop naming the file (a dialog, another tab) before the file counts as closed.
#[cfg(windows)]
const GONE: Duration = Duration::from_secs(15);

/// Wait until a window names the file; false if none does within `APPEAR`.
#[cfg(windows)]
fn wait_until_shown(name: &str) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < APPEAR {
        if crate::app_windows::titles().iter().any(|t| tma_drive::editing::window_shows(t, name)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    false
}

/// Keep the file's edit lock while a window names it, so others get it read-only
/// meanwhile. Programs are often already running or start through a launcher, so
/// their process says nothing; their title does. Office and LibreOffice track each
/// document themselves.
#[cfg(windows)]
fn hold_while_shown(paths: &Paths, id: &str, name: &str) {
    if tma_drive::editing::has_owner_files(name) {
        return;
    }
    let Some(core) = paths.core() else { return };
    // Someone else is editing: the drive already made it read-only and the app said so.
    if core.leases().hold(id).is_some() {
        return;
    }
    // Called once a window shows the file.
    let mut seen = std::time::Instant::now();
    while seen.elapsed() <= GONE {
        std::thread::sleep(Duration::from_secs(1));
        if crate::app_windows::titles().iter().any(|t| tma_drive::editing::window_shows(t, name)) {
            seen = std::time::Instant::now();
        }
    }
    core.leases().let_go(id);
}

/// Open a file in its app; Windows asks which app when none is set for the type.
fn launch(path: &std::path::Path, name: &str, notifier: &Notifier) -> bool {
    if open::that_detached(path).is_ok() {
        return true;
    }
    #[cfg(windows)]
    if std::process::Command::new("rundll32.exe").arg("shell32.dll,OpenAs_RunDLL").arg(path).spawn().is_ok() {
        return true;
    }
    notifier.error(format!("No app opens {name}"));
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_runs_on_opening_is_blocked() {
        for name in ["setup.EXE", "invoice.pdf.lnk", "run.bat.", "run.bat ", "office.rdp", "disk.iso", "a.command"] {
            assert!(blocked(name), "{name}");
        }
        for name in ["report.docx", "exe", ".sh", "notes.exe.txt", "sales.mdb", "photo.jpg"] {
            assert!(!blocked(name), "{name}");
        }
    }
}
