//! Working with files: the same steps in both apps, and how each opens a file.

use egui::{Key, Modifiers};
use serde_json::json;
use tma_ui::HostKind;

use crate::server::{Server, item};
use crate::window::Window;

const BOTH: [HostKind; 2] = [HostKind::Web, HostKind::Desktop];

#[test]
fn folders_open_and_go_back() {
    for kind in BOTH {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.double_click("Projects");
        window.see("Plan.docx");
        assert!(!window.shows("Budget.xlsx"));
        window.key(Modifiers::NONE, Key::Backspace);
        window.see("Budget.xlsx");
        window.key(Modifiers::COMMAND, Key::K);
        window.type_text("plan");
        window.key(Modifiers::NONE, Key::Enter);
        window.see("Plan.docx");
        window.right_click("Plan.docx");
        window.click("Show in folder");
        window.until("the folder and its name", |w| w.shows("Projects") && w.shows("Plan.docx"));
        assert!(server.asked("GET /api/files/inner/info"));
    }
}

#[test]
fn folders_are_made_and_items_renamed() {
    for kind in BOTH {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.double_click("Projects");
        window.see("Plan.docx");
        window.click(tma_ui::icons::ph::FOLDER_PLUS);
        window.key(Modifiers::COMMAND, Key::A);
        window.type_text("a/b");
        window.key(Modifiers::NONE, Key::Enter);
        assert!(!server.asked("POST /api/files/folder"), "a name the server would refuse is not sent");
        window.key(Modifiers::COMMAND, Key::A);
        window.type_text("Drafts");
        window.key(Modifiers::NONE, Key::Enter);
        // The name is on screen in the dialog too, until the server has answered.
        window.see_gone("Cancel");
        window.see("Drafts");
        assert_eq!(server.sent("POST /api/files/folder"), [json!({ "name": "Drafts", "parentId": "folder" })]);

        window.click("Plan.docx");
        window.key(Modifiers::NONE, Key::F2);
        // The extension stays out of the selection, so typing keeps it.
        window.type_text("Scheme");
        window.key(Modifiers::NONE, Key::Enter);
        window.see_gone("Cancel");
        window.see("Scheme.docx");
        assert_eq!(server.sent("POST /api/files/rename"), [json!({ "id": "inner", "name": "Scheme.docx" })]);
    }
}

#[test]
fn shift_and_arrows_select_a_range() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Projects");
    for _ in 0..3 {
        window.key(Modifiers::SHIFT, Key::ArrowDown);
    }
    window.see("4 selected");
    window.key(Modifiers::SHIFT, Key::ArrowUp);
    window.see("3 selected");
    // Without Shift the selection moves on from the end just reached.
    window.key(Modifiers::NONE, Key::ArrowDown);
    window.see("1 selected");
    window.key(Modifiers::NONE, Key::F2);
    window.see("Backup.zip");
    window.type_text("Archive");
    window.key(Modifiers::NONE, Key::Enter);
    window.until("the rename", |_| server.asked("POST /api/files/rename"));
    assert_eq!(server.sent("POST /api/files/rename"), [json!({ "id": "zip", "name": "Archive.zip" })]);
}

#[test]
fn the_trash_asks_first_and_gives_back() {
    for kind in BOTH {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.click("Backup.zip");
        window.key(Modifiers::NONE, Key::Delete);
        window.see("Move to trash?");
        window.key(Modifiers::NONE, Key::Escape);
        window.see_gone("Move to trash?");
        assert!(!server.asked("POST /api/files/delete"), "Escape changes nothing");
        window.key(Modifiers::NONE, Key::Delete);
        window.see("Move to trash?");
        window.click("Move to trash");
        window.until("the deletion", |_| server.sent("POST /api/files/delete") == [json!({ "ids": ["zip"] })]);

        window.click("Trash");
        window.right_click("Backup.zip");
        window.click("Restore");
        window.until("the restore", |_| server.asked("POST /api/files/trash/restore"));
        window.click("My Files");
        window.see("Backup.zip");
    }
}

#[test]
fn deleting_forever_says_so_first() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Backup.zip");
    window.key(Modifiers::NONE, Key::Delete);
    window.click("Move to trash");
    window.until("the deletion", |_| server.asked("POST /api/files/delete"));
    window.click("Trash");
    window.right_click("Backup.zip");
    window.click("Delete forever");
    window.see("This cannot be undone.");
    assert!(!server.asked("POST /api/files/trash/delete"));
    window.click("Delete");
    window.until("the deletion", |_| server.sent("POST /api/files/trash/delete") == [json!({ "ids": ["zip"] })]);
}

/// Cut moves, Copy copies, and both go to the folder that is open when pasting.
#[test]
fn cut_and_copy_paste_into_the_open_folder() {
    for kind in BOTH {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.click("Backup.zip");
        window.key(Modifiers::COMMAND, Key::C);
        window.double_click("Projects");
        window.see("Plan.docx");
        window.key(Modifiers::COMMAND, Key::V);
        let expected = json!({ "ids": ["zip"], "parentId": "folder" });
        window.until("the copy", |_| server.sent("POST /api/files/copy") == [expected.clone()]);
        assert!(!server.asked("POST /api/files/move"));

        window.key(Modifiers::NONE, Key::Backspace);
        window.see("Backup.zip");
        window.click("Backup.zip");
        window.key(Modifiers::COMMAND, Key::X);
        window.double_click("Projects");
        window.see("Plan.docx");
        window.key(Modifiers::COMMAND, Key::V);
        window.until("the move", |_| server.sent("POST /api/files/move") == [expected.clone()]);
        window.see("Backup.zip");
    }
}

#[test]
fn the_desktop_app_pastes_files_from_other_apps() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Desktop, &server);
    let path = std::env::temp_dir().join(format!("tma-ui-{}.txt", std::process::id()));
    std::fs::write(&path, "from another app").unwrap();
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    window.click("Backup.zip");
    window.key(Modifiers::COMMAND, Key::C);
    // Copied elsewhere after the copy in TMA Cloud, so this one is meant.
    window.computer.lock().unwrap().clipboard = (vec![path.clone()], 1);
    window.key(Modifiers::COMMAND, Key::V);
    window.until("the upload", |_| server.asked("POST /api/files/upload/bulk"));
    window.see(&name);
    let sent = server.sent("POST /api/files/upload/bulk");
    assert!(sent[0].as_str().unwrap().contains("from another app"));
    assert!(!server.asked("POST /api/files/copy"));
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_paste_that_cannot_be_read_says_so() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Desktop, &server);
    window.computer.lock().unwrap().unreadable = Some("The copied files are larger than 500 MB".into());
    window.key(Modifiers::COMMAND, Key::V);
    window.see("Nothing was pasted. The copied files are larger than 500 MB");
}

#[test]
fn a_batch_ends_by_listing_what_the_desktop_app_left_out() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Desktop, &server);
    let here = std::env::temp_dir().join(format!("tma-ui-left-out-{}.txt", std::process::id()));
    std::fs::write(&here, "still here").unwrap();
    let gone = here.with_extension("gone");
    let name = gone.file_name().unwrap().to_string_lossy().to_string();

    window.computer.lock().unwrap().clipboard = (vec![here.clone(), gone.clone()], 1);
    window.key(Modifiers::COMMAND, Key::V);
    window.see("1 item not uploaded");
    assert!(window.shows("The file could not be read") && window.shows(&name));
    assert_eq!(server.sent("POST /api/files/upload/bulk").len(), 1);
    window.click("OK");
    window.see_gone("1 item not uploaded");

    // Dropped files wait in the dialog, which already says that some will be missing.
    window.drop_files(&[here.clone(), gone.clone()]);
    window.see("1 item will be left out");
    window.click("Cancel");
    window.frames(3);
    assert!(!window.shows("not uploaded"), "a cancelled upload has nothing to report");

    // Nothing to send: the reasons come at once.
    window.drop_files(&[gone]);
    window.see("1 item not uploaded");
    let _ = std::fs::remove_file(here);
}

#[test]
fn sharing_shows_the_link_and_can_stop() {
    for kind in BOTH {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.right_click("Budget.xlsx");
        window.click("Share");
        window.click("30 days");
        window.click("Share");
        window.see("http://share.test/s/sheet");
        let asked = json!({ "ids": ["sheet"], "shared": true, "expiry": "30d" });
        assert_eq!(server.sent("POST /api/files/share"), [asked]);
        window.click("Stop sharing");
        window.until("the end of the share", |_| server.sent("POST /api/files/share").len() == 2);
        assert_eq!(server.sent("POST /api/files/share")[1]["shared"], false);
    }
}

#[test]
fn starring_reaches_the_starred_list() {
    for kind in BOTH {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.right_click("Holiday.png");
        window.click("Add to Starred");
        window.until("the star", |_| server.asked("POST /api/files/star"));
        window.click("Starred");
        window.see_gone("Budget.xlsx");
        window.see("Holiday.png");
        window.right_click("Holiday.png");
        window.click("Remove from Starred");
        window.see_gone("Holiday.png");
    }
}

/// The desktop app hands every file to the computer; the browser shows what it can.
#[test]
fn each_app_opens_files_its_own_way() {
    let server = Server::start();
    server.state().files.push(item("letter", "Letter.docx", None));
    let mut desktop = Window::signed_in(HostKind::Desktop, &server);
    for name in ["Letter.docx", "Budget.xlsx", "Holiday.png", "Backup.zip"] {
        desktop.double_click(name);
        assert_eq!(desktop.computer.lock().unwrap().edited.last().unwrap(), name);
        // Nothing else opens for the rest of this double-click's time.
        desktop.frames(20);
    }
    assert!(desktop.computer.lock().unwrap().opened_urls.is_empty());

    let mut web = Window::signed_in(HostKind::Web, &server);
    web.double_click("Backup.zip");
    web.see("No preview for .zip files. Use Download.");
    web.frames(20);
    let mut opened = Vec::new();
    for (name, page) in [("Letter.docx", "word/edit/?file=letter"), ("Budget.xlsx", "excel/?file=sheet")] {
        web.double_click(name);
        opened.push(format!("{}/office/{page}", server.base));
        web.until("the editor", |w| w.computer.lock().unwrap().opened_urls == opened);
        web.frames(20);
    }
    web.double_click("Holiday.png");
    web.until("the picture", |_| {
        server.state().requests.iter().any(|(r, _)| r.starts_with("GET /api/files/photo/download"))
    });
    assert!(web.computer.lock().unwrap().edited.is_empty());
}

/// On a phone neither a long name nor who opened the file is cut in the middle of a letter.
#[test]
fn recent_files_fit_a_phone() {
    let server = Server::start();
    for file in &mut server.state().files {
        file.accessed_at = Some(file.modified);
        file.opened_by = Some(tma_core::api::Opener { id: "sam".into(), name: "Samantha Rivera-Castellanos".into() });
        if file.id == "photo" {
            file.name = "Holiday by the lake, the whole family on the last evening.png".into();
        }
    }
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.resize(390.0, 1400.0);
    window.click("Home");
    window.see("Rivera-Castellanos");
    assert_eq!(window.cut_off(), Vec::<String>::new());
}

/// The marks after a name say more than its last letters, so a long name leaves room for them.
#[test]
fn long_names_end_before_their_marks() {
    let server = Server::start();
    for file in &mut server.state().files {
        if file.id == "photo" {
            file.name = "Holiday by the lake, the whole family on the last evening.png".into();
            (file.starred, file.shared) = (true, true);
        }
    }
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.resize(390.0, 880.0);
    window.see("Holiday");
    assert_eq!(window.cut_off(), Vec::<String>::new());
    assert!(window.shows(tma_ui::icons::ph::LINK), "the shared mark is on screen");
}

#[test]
fn a_long_account_name_fits_its_button() {
    let server = Server::start();
    server.state().user.name = Some("Samantha Alexandra Rivera-Castellanos de la Fuente".into());
    server.state().user.email = "samantha.rivera-castellanos@studio.example.test".into();
    let window = Window::signed_in(HostKind::Web, &server);
    assert!(window.shows("Samantha Alexandra"));
    assert_eq!(window.cut_off(), Vec::<String>::new());
}

/// Two sets of files whose names are taken: the second must not push the first out unseen.
#[test]
fn files_dropped_on_a_question_about_others_are_turned_away() {
    let folder = std::env::temp_dir().join(format!("tma-ui-twice-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let [first, second] = ["Budget.xlsx", "Holiday.png"].map(|name| folder.join(name));
    for path in [&first, &second] {
        std::fs::write(path, "newer").unwrap();
    }
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.see("Budget.xlsx");
    window.drop_files(&[first]);
    window.click("Upload 1 file");
    window.see("already exists");
    window.drop_files(&[second]);
    window.see("Close the open dialog first");
    assert!(window.shows("already exists") && !window.shows("Upload 1 file"));
    let _ = std::fs::remove_dir_all(folder);
}

fn tab_to(window: &mut Window, name: &str) {
    let on = |w: &Window| w.context().memory(|m| m.focused()).is_some_and(|id| w.name(id).contains(name));
    for _ in 0..60 {
        window.key(egui::Modifiers::NONE, egui::Key::Tab);
        if on(window) {
            return;
        }
    }
    panic!("Tab never reached {name}");
}

/// The key that asked for it, held a moment too long, does not also say yes.
#[test]
fn a_held_enter_does_not_confirm() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Budget.xlsx");
    tab_to(&mut window, "Move to trash");
    window.hold_key(egui::Key::Enter);
    window.see("Move to trash?");
    assert!(!server.asked("POST /api/files/delete"), "it is still held from before the question");
    window.key(egui::Modifiers::NONE, egui::Key::Enter);
    window.until("the delete", |_| server.asked("POST /api/files/delete"));
}

/// The clean-up asks on the very button that was pressed, so the same press must not answer.
#[test]
fn one_press_does_not_delete_orphaned_files() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.resize(1280.0, 1600.0);
    window.click("Settings");
    window.click("Administration");
    window.click("Review orphans");
    window.see("lost-object");
    window.click("Select all 1 shown");
    let deleted = || server.asked("POST /api/user/orphans/delete");
    tab_to(&mut window, "Delete 1 selected");
    window.hold_key(egui::Key::Enter);
    window.see("Confirm delete 1");
    assert!(!deleted(), "the key was held");
    window.click("Clear selection");
    window.click("Select all 1 shown");
    window.double_click("Delete 1 selected");
    window.see("Confirm delete 1");
    assert!(!deleted(), "it was the second half of a double-click");
    window.frames(20);
    window.click("Confirm delete 1");
    window.until("the delete", |_| deleted());
}

/// Enter on New folder, held or not, leaves the time to type a name.
#[test]
fn the_enter_that_asks_for_a_folder_does_not_name_it() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    for held in [false, true] {
        tab_to(&mut window, "New folder");
        if held {
            window.hold_key(egui::Key::Enter);
        } else {
            window.key(egui::Modifiers::NONE, egui::Key::Enter);
        }
        window.see("Create");
        window.frames(20);
        assert!(!server.asked("POST /api/files/folder"), "held: {held}");
        if !held {
            window.key(egui::Modifiers::NONE, egui::Key::Escape);
            window.see_gone("Create");
        }
    }
    window.key(egui::Modifiers::NONE, egui::Key::Enter);
    window.until("the folder", |_| server.asked("POST /api/files/folder"));
}

/// An item that is on a link only through its folder has no address of its own to copy.
#[test]
fn a_link_that_cannot_be_copied_is_explained() {
    let server = Server::start();
    crate::dialogs::share_forever(&server, "sheet");
    let mut window = Window::signed_in(HostKind::Web, &server);
    server.state().files.iter_mut().for_each(|f| f.shared = false);
    window.right_click("Budget.xlsx");
    window.click("Copy link");
    window.see("No link of its own");
}
