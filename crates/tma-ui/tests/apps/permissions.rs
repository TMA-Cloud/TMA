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

#[test]
fn dragging_onto_a_folder_needs_edit() {
    for (permission, moves) in [("files.edit", true), ("files.download", false)] {
        let (_server, mut window) = with_permissions(HostKind::Web, &[permission]);
        window.drag("Backup.zip", "Projects");
        window.frames(10);
        assert_eq!(window.shows("Move item?"), moves, "{permission}");
    }
}

#[test]
fn dropping_files_needs_upload() {
    for (permission, may) in [("files.upload", true), ("files.edit", false)] {
        let (server, mut window) = with_permissions(HostKind::Web, &[permission]);
        window.files_over = true;
        window.frames(2);
        assert_eq!(window.shows("Drop to upload"), may, "{permission}");
        window.files_over = false;
        let path = std::env::temp_dir().join(format!("tma-ui-drop-{}-{may}.txt", std::process::id()));
        std::fs::write(&path, "dropped").unwrap();
        window.drop_files(std::slice::from_ref(&path));
        window.see(if may { "Upload 1 file" } else { "You don't have permission to upload files." });
        assert_eq!(window.shows("Upload 1 file"), may, "{permission}");
        let _ = std::fs::remove_file(path);

        window.key(egui::Modifiers::NONE, egui::Key::Escape);
        server.state().files.retain(|f| f.id != "inner");
        window.double_click("Projects");
        window.see("This folder is empty");
        assert_eq!(window.shows("Drop files here"), may, "{permission}");
    }
}

/// Files another app copied after a Cut are an upload, which Edit alone does not allow.
#[test]
fn pasting_needs_what_it_does() {
    let (server, mut window) = with_permissions(HostKind::Desktop, &["files.edit"]);
    window.right_click_beside_files();
    window.see("Refresh");
    assert!(!window.shows_line("Paste"), "nothing was cut");
    window.key(egui::Modifiers::NONE, egui::Key::Escape);
    window.click("Backup.zip");
    window.key(egui::Modifiers::COMMAND, egui::Key::X);
    window.computer.lock().unwrap().clipboard = (vec!["copied-later.txt".into()], 1);
    window.key(egui::Modifiers::COMMAND, egui::Key::V);
    window.see("You don't have permission to upload files.");
    window.computer.lock().unwrap().clipboard = (Vec::new(), 1);
    window.double_click("Projects");
    window.see("Plan.docx");
    window.right_click_beside_files();
    window.see("Refresh");
    assert!(!window.shows_line("New folder"));
    window.click("Paste");
    window.until("the move", |_| server.asked("POST /api/files/move"));
}

#[test]
fn replacing_an_uploaded_file_needs_edit() {
    let path = std::env::temp_dir().join(format!("tma-ui-replace-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    let file = path.join("Backup.zip");
    std::fs::write(&file, "newer").unwrap();
    for (permissions, may) in [(&["files.upload", "files.edit"][..], true), (&["files.upload"][..], false)] {
        let (server, mut window) = with_permissions(HostKind::Web, permissions);
        window.drop_files(std::slice::from_ref(&file));
        window.click("Upload 1 file");
        window.see("A file with this name already exists");
        assert_eq!(window.shows_line("Replace"), may, "{permissions:?}");
        assert_eq!(window.shows("You don't have permission to replace files"), !may, "{permissions:?}");
        window.click("Upload");
        window.until("the upload", |_| server.asked("POST /api/files/upload/bulk"));
    }
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn recent_files_offer_download_to_those_who_may() {
    for (permission, may) in [("files.download", true), ("files.edit", false)] {
        let (_server, mut window) = with_permissions(HostKind::Web, &[permission]);
        window.click("Dashboard");
        window.right_click("Budget.xlsx");
        window.see("Show in folder");
        assert_eq!(window.shows_line("Download"), may, "{permission}");
    }
}
