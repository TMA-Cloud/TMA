//! What a sub-user is offered. The server refuses the rest anyway, but an app
//! that shows a button which always fails is wrong too.

use tma_core::api::FileLock;
use tma_ui::HostKind;

use crate::server::{Server, item};
use crate::window::Window;

fn with_permissions(kind: HostKind, permissions: &[&str]) -> (Server, Window) {
    let server = Server::start();
    {
        let mut state = server.state();
        state.first_user = false;
        state.user.is_sub_user = true;
        state.user.permissions = permissions.iter().map(|p| p.to_string()).collect();
        let mut binned = item("binned", "Binned.txt", None);
        binned.deleted_at = Some(binned.modified);
        state.files.push(binned);
        state.files.push(item("letter", "Letter.docx", None));
    }
    let window = Window::signed_in(kind, &server);
    (server, window)
}

/// Every row an item's menu can have, in My Files and in the trash.
const ROWS: [&str; 9] =
    ["Share", "Download", "Add to Starred", "Copy", "Cut", "Get info", "Rename", "Delete", "Preview"];
const TRASH_ROWS: [&str; 2] = ["Restore", "Delete forever"];

fn offered(window: &mut Window, name: &str, rows: &[&'static str]) -> Vec<&'static str> {
    window.right_click(name);
    window.see("1 item selected");
    let shown = rows.iter().copied().filter(|row| window.shows_line(row)).collect();
    window.key(egui::Modifiers::NONE, egui::Key::Escape);
    window.see_gone("1 item selected");
    shown
}

#[test]
fn menus_offer_what_was_granted() {
    // The web app copies on the server only; the desktop app's Copy also fills the system clipboard.
    let cases: [(&str, &[&str], &[&str]); 7] = [
        ("files.download", &["Download", "Get info"], &["Download", "Copy", "Get info", "Preview"]),
        ("files.upload", &["Copy", "Get info"], &["Copy", "Get info"]),
        (
            "files.edit",
            &["Add to Starred", "Cut", "Get info", "Rename"],
            &["Add to Starred", "Cut", "Get info", "Rename"],
        ),
        ("files.share", &["Share", "Get info"], &["Share", "Get info"]),
        ("files.delete", &["Get info", "Delete"], &["Get info", "Delete"]),
        ("files.restore", &["Get info"], &["Get info"]),
        ("files.purge", &["Get info"], &["Get info"]),
    ];
    for (permission, web, desktop) in cases {
        for (kind, expected) in [(HostKind::Web, web), (HostKind::Desktop, desktop)] {
            let (_server, mut window) = with_permissions(kind, &[permission]);
            assert_eq!(offered(&mut window, "Holiday.png", &ROWS), expected, "{permission} on {kind:?}");
            assert_eq!(window.shows_line("Upload"), permission == "files.upload", "{permission} on {kind:?}");
            window.click("Trash");
            window.see("Binned.txt");
            let expected: &[&str] = match permission {
                "files.restore" => &["Restore"],
                "files.purge" => &["Delete forever"],
                _ => &[],
            };
            assert_eq!(offered(&mut window, "Binned.txt", &TRASH_ROWS), expected, "{permission} on {kind:?}");
        }
    }
    let covered: Vec<String> = cases.iter().map(|c| c.0.to_string()).collect();
    for key in tma_core::permissions::all_keys() {
        assert!(covered.contains(&key), "say here what {key} offers");
    }
}

#[test]
fn opening_needs_download() {
    for kind in [HostKind::Web, HostKind::Desktop] {
        let (_server, mut window) = with_permissions(kind, &["files.edit"]);
        window.double_click("Letter.docx");
        window.see("You don't have permission to open files.");
        assert!(window.computer.lock().unwrap().edited.is_empty());
        assert!(window.computer.lock().unwrap().opened_urls.is_empty());
    }
}

/// Without Edit, or while someone else edits, the browser gets the viewer, which has no editor in it.
#[test]
fn documents_open_in_the_viewer_when_they_may_not_be_changed() {
    let viewer = |server: &Server, mut window: Window| {
        window.double_click("Letter.docx");
        let view = format!("{}/office/word/view/?file=letter", server.base);
        window.until("the viewer", |w| w.computer.lock().unwrap().opened_urls == [view.clone()]);
        window
    };
    let (server, window) = with_permissions(HostKind::Web, &["files.download"]);
    viewer(&server, window);

    let server = Server::start();
    let mut letter = item("letter", "Letter.docx", None);
    let expires_at = jiff::Timestamp::now() + std::time::Duration::from_secs(60);
    letter.lock = Some(FileLock { user_id: "sam".into(), name: "Sam".into(), expires_at, ..FileLock::default() });
    server.state().files.push(letter);
    let window = viewer(&server, Window::signed_in(HostKind::Web, &server));
    assert!(window.shows("Sam is editing Letter.docx, so it opens read-only"));
}

/// A shortcut must not start what the menu would not offer.
#[test]
fn shortcuts_need_the_permission_too() {
    let (server, mut window) = with_permissions(HostKind::Web, &["files.download"]);
    window.click("Backup.zip");
    for (key, dialog) in [(egui::Key::Delete, "Move to trash?"), (egui::Key::F2, "Rename")] {
        window.key(egui::Modifiers::NONE, key);
        window.frames(10);
        assert!(!window.shows(dialog), "{key:?} opened {dialog:?}");
    }
    window.key(egui::Modifiers::COMMAND, egui::Key::X);
    window.double_click("Projects");
    window.see("Plan.docx");
    window.key(egui::Modifiers::COMMAND, egui::Key::V);
    window.frames(20);
    assert!(!server.asked("POST /api/files/move"));
}
