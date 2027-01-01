//! Dialogs on a phone, upright and on its side: every button can be reached and does what it says,
//! and what a dialog is about can be read.

use egui::pos2;
use tma_ui::HostKind;
use tma_ui::icons::ph;

use crate::dialogs::share_until;
use crate::feel::{controls, press, press_control, reaches};
use crate::server::{Server, item};
use crate::window::Window;

/// Phones of 360 and 390 with the largest text, then with the normal one, and a wide one.
const WIDTHS: [f32; 5] = [277.0, 300.0, 360.0, 390.0, 430.0];

/// Each of `names` is a control of the open dialog, whole on the screen and under no other.
fn all_reachable(window: &mut Window, width: f32, names: &[&str]) {
    window.frames(20);
    let mut areas: Vec<(&str, egui::Rect)> = Vec::new();
    for name in names {
        window.until(&format!("a control called {name:?}"), |w| controls(w).iter().any(|c| c.name.contains(name)));
        let all = controls(window);
        let shown: Vec<&str> = all.iter().map(|c| c.name.as_str()).collect();
        // The page behind the dialog may hold one of the same name, out of reach.
        let mut named: Vec<_> = all.iter().filter(|c| c.name == *name).collect();
        if named.is_empty() {
            named = all.iter().filter(|c| c.name.contains(name)).collect();
        }
        assert!(!named.is_empty(), "no {name:?} in {shown:?}");
        let mut on_top = named.iter().find(|c| reaches(window, c));
        if on_top.is_none() {
            // A notice may lie over it for a while.
            window.frames(180);
            on_top = named.iter().find(|c| reaches(window, c));
        }
        let area = on_top.unwrap_or_else(|| panic!("{width} wide: {name:?} lies under something else")).whole;
        assert!(area.left() >= 0.0 && area.right() <= width, "{width} wide: {name:?} runs off the side: {area:?}");
        if let Some((other, _)) = areas.iter().find(|(_, a)| a.expand(3.0).intersects(area)) {
            panic!("{width} wide: {name:?} and {other:?} touch");
        }
        areas.push((name, area));
    }
}

fn settings(window: &mut Window, page: &str, opens: &str) {
    window.resize(1280.0, 1600.0);
    window.click("Settings");
    // It moves the pages below it down when it comes.
    window.see("Administration");
    window.click(page);
    if page == "Storage" {
        // A card does not open before its setting is there: what it says of the bucket, and the largest upload.
        window.until("the settings", |w| w.shows("Not set up") && w.places("1 MB").len() == 2);
    }
    window.frames(20);
    press(window, opens);
    window.loaded();
    window.frames(20);
}

#[test]
fn clearing_picked_files_on_a_phone_does_not_send_them() {
    let folder = std::env::temp_dir().join(format!("tma-ui-phone-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (small, large) = (folder.join("small.txt"), folder.join("large.bin"));
    std::fs::write(&small, b"hello").unwrap();
    // One byte over what the stand-in server takes.
    std::fs::write(&large, vec![0; (1 << 20) + 1]).unwrap();
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    for width in WIDTHS {
        window.resize(width, 760.0);
        press(&mut window, "Upload");
        window.frames(20);
        let all = controls(&window);
        let [files, folder] = [ph::FILE, ph::FOLDER]
            .map(|icon| all.iter().rfind(|c| c.name.starts_with(&format!("{icon}  "))).unwrap().whole);
        let middle = (files.left() + folder.right()) / 2.0;
        assert!((middle - width / 2.0).abs() < 1.0, "{width} wide: the two buttons are off centre: {middle}");
        window.click("Cancel");
        window.frames(10);
        window.drop_files(&[small.clone(), large.clone()]);
        window.see("1 too large");
        all_reachable(&mut window, width, &["Clear", "Cancel", "Upload 1 file"]);
        let add = window.lines().iter().rfind(|(text, _)| text.ends_with("  Add")).map(|(_, at)| at.right());
        assert!(add.is_some() || width <= 300.0, "{width} wide: nothing says what the buttons do");
        let files = controls(&window).into_iter().rfind(|c| c.name.ends_with("  Files")).unwrap().whole;
        assert!(add.is_none_or(|end| end < files.left()), "{width} wide: the words end at {add:?} under {files:?}");
        window.click("Clear");
        window.see_gone("small.txt");
        assert!(window.shows("Cancel"), "the dialog stays open");
        window.click("Cancel");
        window.frames(10);
    }
    assert!(server.sent("POST /api/files/upload/bulk").is_empty(), "nothing was to be sent");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_phone_shows_whose_limit_is_edited() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    settings(&mut window, "Administration", "Show all users");
    for width in WIDTHS {
        window.resize(width, 760.0);
        window.frames(20);
        // Behind the dialog the header may name the account too; the row's is the last drawn.
        let email = window.places("ada@example.test").last().copied().unwrap();
        assert!(email.width() > 90.0, "{width} wide: only {:.0} points of the address are left", email.width());
        all_reachable(&mut window, width, &["Default", "Refresh", "Done"]);
        press(&mut window, "Default");
        window.see("Storage limit");
        all_reachable(&mut window, width, &["Unit", "Save", "Use default", "Cancel"]);
        press(&mut window, "Cancel");
        window.see_gone("Use default");
    }
}

#[test]
fn the_limit_editor_opens_in_view() {
    let server = Server::start();
    server.state().other_users = 6;
    let mut window = Window::signed_in(HostKind::Web, &server);
    settings(&mut window, "Administration", "Show all users");
    for height in [500.0, 760.0, 1000.0] {
        window.resize(360.0, height);
        window.frames(20);
        // The last account whose limit can be pressed as the list stands.
        let all = controls(&window);
        let last = all.iter().rfind(|c| c.name.contains("Default")).unwrap();
        press_control(&mut window, last);
        window.frames(40);
        let list = window.places("Done")[0].top();
        let save = window.places("Use default")[0];
        assert!(save.bottom() < list, "{height} high: its buttons are at {save:?}, below the list");
        let all = controls(&window);
        let [unit, save] = ["Unit", "Save"].map(|name| all.iter().rfind(|c| c.name.contains(name)).unwrap().whole);
        assert!(
            save.top() >= unit.bottom() + 6.0,
            "{height} high: the buttons at {save:?} touch the fields at {unit:?}"
        );
        press(&mut window, "Cancel");
        window.see_gone("Use default");
    }
}

#[test]
fn a_phone_holds_the_storage_clean_up() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    settings(&mut window, "Administration", "Review orphans");
    window.see("lost-object");
    press(&mut window, "Select all 1 shown");
    for width in WIDTHS {
        window.resize(width, 1000.0);
        let names = [
            "Ignore anything newer than",
            "Rescan",
            "In storage, no record",
            "Record, no file",
            "Clear selection",
            "Close",
        ];
        all_reachable(&mut window, width, &names);
        all_reachable(&mut window, width, &["Delete 1 selected"]);
    }
}

#[test]
fn a_phone_holds_the_two_factor_dialogs() {
    let server = Server::start();
    server.state().mfa = true;
    server.state().user.mfa_enabled = true;
    let mut window = Window::signed_in(HostKind::Web, &server);
    settings(&mut window, "Security", "Manage");
    for width in WIDTHS {
        window.resize(width, 760.0);
        all_reachable(&mut window, width, &["Regenerate backup codes", "Turn off"]);
    }
    press(&mut window, "Regenerate backup codes");
    window.click("000000 or ABCD-EFGH");
    window.type_text("123456");
    press(&mut window, "Regenerate");
    window.see("NEWC-ODES");
    // The notice about it lies over the dialog for a while.
    window.frames(300);
    for width in WIDTHS {
        window.resize(width, 760.0);
        all_reachable(&mut window, width, &["Copy all", "Save as file", "Done"]);
    }
}

#[test]
fn a_dialog_taller_than_the_screen_scrolls_to_its_buttons() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    settings(&mut window, "Security", "Manage");
    press(&mut window, "Turn on");
    window.see("Verify and turn on");
    window.resize(760.0, 360.0);
    window.frames(20);
    let bottom = |window: &Window| {
        let all = controls(window);
        all.iter().find(|c| c.name.contains("Cancel")).map(|c| c.whole.bottom())
    };
    window.point(pos2(380.0, 180.0));
    window.scroll(2000.0);
    window.frames(40);
    assert!(bottom(&window).is_none_or(|b| b > 360.0), "it is not taller than the screen");
    window.scroll(-2000.0);
    window.frames(40);
    assert!(bottom(&window).is_some_and(|b| b <= 360.0), "its buttons stay out of reach: {:?}", bottom(&window));
}

/// Files whose names are taken: what to do about each is asked, whatever the phone and which way it is held.
#[test]
fn a_phone_holds_the_question_about_taken_names() {
    let folder = std::env::temp_dir().join(format!("tma-ui-taken-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let server = Server::start();
    let mut paths = Vec::new();
    for n in 0..8 {
        let name = format!("{n} A long summer holiday with the whole family.txt");
        server.state().files.push(item(&format!("taken{n}"), &name, None));
        paths.push(folder.join(&name));
        std::fs::write(&paths[n], "newer").unwrap();
    }
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.see("0 A long");
    window.drop_files(&paths);
    window.click("Upload 8 files");
    window.see("8 files with these names already exist");
    let mut found = std::collections::BTreeSet::new();
    for width in WIDTHS {
        window.resize(width, 760.0);
        crate::neat::look(&mut window, width, "taken names", &mut found);
        all_reachable(&mut window, width, &["Replace all", "Upload", "Cancel"]);
    }
    crate::neat::report(&found);
    for (width, height) in [(649.0, 300.0), (667.0, 375.0), (740.0, 360.0), (844.0, 390.0)] {
        window.resize(width, height);
        window.frames(20);
        // Over the words, not over the list, which scrolls by itself.
        window.point(window.place("8 files with these names already exist"));
        window.scroll(-2000.0);
        let all = controls(&window);
        let cancel = all.iter().rfind(|c| c.name == "Cancel").map(|c| c.whole.bottom());
        assert!(cancel.is_some_and(|b| b <= height), "{width}x{height}: Cancel is at {cancel:?}");
        window.scroll(2000.0);
    }
    window.click("Cancel");
    window.see_gone("8 files with these names already exist");
    let _ = std::fs::remove_dir_all(folder);
}

/// Buttons that do not fit beside the others go on a row of their own.
#[test]
fn a_phone_holds_the_buttons_of_every_form() {
    let server = Server::start();
    server.state().people = true;
    let mut window = Window::signed_in(HostKind::Web, &server);
    for (page, opens, names) in [
        ("Storage", "Storage bucket", &["Save", "Test connection", "Cancel"][..]),
        ("Storage", "Maximum upload size", &["Save", "Cancel"]),
        ("Sub-users", "3/7", &["Clear all", "Select all", "Save permissions", "Cancel"]),
        ("Sub-users", "Add sub-user", &["Create sub-user"]),
        ("Sub-users", "Remove bartholomew", &["Yes, remove", "Cancel"]),
        ("Security", "View sessions", &["Sign out all other devices", "Done", "Sign out"]),
    ] {
        settings(&mut window, page, opens);
        for width in WIDTHS {
            // All of it is in view, so make room for the scroll bar a phone shows.
            window.resize(width - 15.0, 3000.0);
            all_reachable(&mut window, width - 15.0, names);
        }
        window.key(egui::Modifiers::NONE, egui::Key::Escape);
    }
}

#[test]
fn stop_sharing_stays_apart_from_the_main_button() {
    let server = Server::start();
    share_until(&server, "photo", Some(-50));
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.right_click("Holiday.png");
    window.click("Share");
    window.see("Share again");
    for width in [262.0, 277.0, 360.0, 1280.0] {
        window.resize(width, 760.0);
        window.frames(20);
        let place = |name: &str| controls(&window).into_iter().find(|c| c.name.contains(name)).unwrap().whole;
        let (stop, again) = (place("Stop sharing"), place("Share again"));
        assert!(!stop.expand(7.0).intersects(again), "{width} wide: {stop:?} {again:?}");
        assert!(stop.left() >= 0.0 && again.right() <= width, "{width} wide: {stop:?} {again:?}");
    }
}

#[test]
fn a_long_notice_fits_a_phone() {
    let server = Server::start();
    let words = "For your security, please log in again before turning on two-factor authentication.";
    for width in WIDTHS {
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.resize(width, 760.0);
        window.app.toasts.error(words);
        window.frames(20);
        let icon = window.places(ph::WARNING_CIRCLE)[0];
        let cross = window.places(ph::X)[0];
        let place = window.places(words)[0];
        assert!(icon.left() >= 10.0 && icon.right() < place.left(), "{width} wide: {icon:?} {place:?}");
        assert!(place.right() < cross.left() && cross.right() <= width - 10.0, "{width} wide: {place:?} {cross:?}");
    }
}

#[test]
fn a_long_picture_name_stays_off_the_buttons() {
    let server = Server::start();
    let name = format!("{}.png", "A long summer holiday ".repeat(5));
    server.state().files.push(item("long", &name, None));
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.double_click(&name);
    for width in [277.0, 360.0] {
        window.resize(width, 760.0);
        window.frames(20);
        let buttons = controls(&window).into_iter().filter(|c| c.name.starts_with("Zoom"));
        let first = buttons.map(|c| c.whole.left()).fold(f32::MAX, f32::min);
        let shown = window.places(&name).last().copied().unwrap();
        assert!(shown.right() <= first, "{width} wide: the name ends at {} over {first}", shown.right());
    }
}

#[test]
fn a_folder_that_failed_to_load_is_not_called_empty() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    server.state().refused = vec!["GET /api/files"];
    window.double_click("Projects");
    window.see("Could not load this folder");
    server.state().refused.clear();
    server.state().held = vec!["GET /api/files"];
    press(&mut window, "Try again");
    window.frames(5);
    assert!(!window.shows("This folder is empty"), "nothing is known about it yet");
    server.state().held.clear();
    window.see("Plan.docx");
}

#[test]
fn recent_files_that_do_not_come_are_not_called_none() {
    let server = Server::start();
    server.state().refused = vec!["GET /api/files/recent"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.resize(1280.0, 800.0);
    window.click("Dashboard");
    window.see("Could not load your recent files");
    assert!(!window.shows("Files you open appear here."));
}
