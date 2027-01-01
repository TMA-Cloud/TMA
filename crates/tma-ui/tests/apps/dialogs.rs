//! Dialogs that wait for the server: what they show meanwhile, and when it says no.

use egui::{Key, Modifiers};
use serde_json::json;
use tma_core::format::share_remaining;
use tma_ui::HostKind;

use crate::feel::press;
use crate::server::{REFUSAL, Server};
use crate::window::Window;

const NONE: Modifiers = Modifiers::NONE;

pub fn share_forever(server: &Server, id: &str) {
    share_until(server, id, None);
}

/// Shared, for `hours` more; a time gone by is a link that has expired.
pub fn share_until(server: &Server, id: &str, hours: Option<i64>) {
    let ends = hours.map(|h| jiff::Timestamp::now() + jiff::SignedDuration::from_hours(h));
    for file in server.state().files.iter_mut().filter(|f| f.id == id) {
        (file.shared, file.expires_at) = (true, ends);
    }
}

/// Sharing again would replace the expiry of a link that is already out there.
#[test]
fn a_shared_file_waits_for_its_link() {
    let server = Server::start();
    share_forever(&server, "sheet");
    server.state().held = vec!["POST /api/files/share/links"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.right_click("Budget.xlsx");
    window.click("Share");
    window.until("the question", |_| server.asked("POST /api/files/share/links"));
    window.frames(10);
    assert!(!window.shows("Choose how long"), "it is shared already");
    server.state().held.clear();
    window.see("http://share.test/s/sheet");
    assert!(window.shows("Never expires"));
    window.click("Done");

    server.state().refused = vec!["POST /api/files/share/links"];
    window.right_click("Budget.xlsx");
    window.click("Share");
    window.see(REFUSAL);
    assert!(!window.shows("Choose how long"));
    server.state().refused.clear();
    window.click("Try again");
    window.see("http://share.test/s/sheet");
    assert!(!server.asked("POST /api/files/share"));
}

/// A file in a shared folder counts as shared until the folder's link ends, but has no link of its own.
#[test]
fn a_new_link_shows_the_expiry_just_chosen() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    let ends = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(50);
    for file in server.state().files.iter_mut().filter(|f| f.id == "inner") {
        (file.shared, file.expires_at) = (true, Some(ends));
    }
    window.double_click("Projects");
    window.see("Plan.docx");
    server.state().files.iter_mut().for_each(|f| f.shared = false);
    window.right_click("Plan.docx");
    window.click("Share");
    window.click("No expiration");
    window.click("Share");
    window.see("http://share.test/s/inner");
    assert!(window.shows("Never expires"));
    assert!(!window.shows(&share_remaining(Some(ends), jiff::Timestamp::now())));
}

#[test]
fn a_refused_share_can_be_tried_again() {
    let server = Server::start();
    server.state().refused = vec!["POST /api/files/share"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.right_click("Budget.xlsx");
    window.click("Share");
    window.click("30 days");
    window.click("Share");
    window.see(REFUSAL);
    server.state().refused.clear();
    window.click("Share");
    window.see("http://share.test/s/sheet");
}

/// Two items picked, then Share.
pub fn share_both(window: &mut Window, first: &str, second: &str) {
    window.click(first);
    window.key(Modifiers::SHIFT, Key::ArrowDown);
    window.right_click(second);
    window.click("Share");
}

#[test]
fn a_mixed_selection_shows_each_link_and_shares_the_rest() {
    let server = Server::start();
    share_until(&server, "photo", Some(50));
    share_forever(&server, "zip");
    let mut window = Window::signed_in(HostKind::Web, &server);
    share_both(&mut window, "Holiday.png", "Backup.zip");
    window.see("http://share.test/s/zip");
    let left =
        share_remaining(Some(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(50)), jiff::Timestamp::now());
    assert!(window.shows("Never expires") && window.shows(&left), "each says how long it lasts");
    assert!(!window.shows("Share the other"));
    window.click("Done");

    share_both(&mut window, "Budget.xlsx", "Holiday.png");
    window.see("http://share.test/s/photo");
    assert!(window.shows("Not shared") && window.shows(&left) && !window.shows("http://share.test/s/sheet"));
    window.click("Share the other item");
    window.see("Choose how long");
    // Back leads to the links, not out of the dialog.
    window.click("Back");
    window.click("Share the other item");
    window.click("No expiration");
    window.click("Share");
    window.see("http://share.test/s/sheet");
    assert!(window.shows("http://share.test/s/photo") && window.shows("Never expires") && window.shows(&left));
    let sent = json!({ "ids": ["sheet"], "shared": true, "expiry": "never" });
    assert_eq!(server.sent("POST /api/files/share"), [sent], "the link that is there keeps its expiry");
    window.click("Done");

    // The folder has no link of its own to take away.
    share_both(&mut window, "Projects", "Budget.xlsx");
    window.see("http://share.test/s/sheet");
    window.click("Stop sharing");
    window.see("Stopped sharing");
    assert_eq!(server.sent("POST /api/files/share")[1]["ids"], json!(["sheet"]));
}

/// Sharing again renews the link it had, so its address goes on working.
#[test]
fn an_expired_link_can_be_renewed() {
    let server = Server::start();
    share_until(&server, "sheet", Some(-1));
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.right_click("Budget.xlsx");
    window.click("Share");
    window.see("1 link has expired");
    assert!(!window.shows("Anyone with the link"));
    window.click("30 days");
    window.click("Share again");
    window.see("http://share.test/s/sheet");
    assert!(window.shows("30 days remaining") && window.shows("Anyone with the link can open it"));
    let sent = json!({ "ids": ["sheet"], "shared": true, "expiry": "30d" });
    assert_eq!(server.sent("POST /api/files/share"), [sent]);
}

/// An answer that comes after its dialog was closed is not for the one open now.
#[test]
fn a_late_share_answer_stays_out_of_another_dialog() {
    let server = Server::start();
    server.state().held = vec!["POST /api/files/share"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.right_click("Budget.xlsx");
    window.click("Share");
    window.click("Share");
    window.until("the request", |_| server.asked("POST /api/files/share"));
    window.key(NONE, Key::Escape);
    window.right_click("Backup.zip");
    window.click("Share");
    window.see("Choose how long");
    server.state().held.clear();
    // Its answer is in once the list shows the new link.
    window.until("the mark", |w| !w.places(tma_ui::icons::ph::LINK).is_empty());
    assert!(window.shows("Choose how long"), "Backup.zip is not shared");

    // Neither does the end of one item's sharing close the dialog of another.
    window.key(NONE, Key::Escape);
    window.right_click("Budget.xlsx");
    window.click("Share");
    window.see("http://share.test/s/sheet");
    server.state().held = vec!["POST /api/files/share"];
    window.click("Stop sharing");
    window.key(NONE, Key::Escape);
    window.right_click("Backup.zip");
    window.click("Share");
    window.see("Choose how long");
    server.state().held.clear();
    window.see("Stopped sharing");
    window.frames(20);
    assert!(window.shows("Choose how long"), "the dialog of Backup.zip stays");
}

#[test]
fn a_late_answer_to_a_name_stays_out_of_another_dialog() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    let new_folder = |window: &mut Window, name: &str| {
        window.click(tma_ui::icons::ph::FOLDER_PLUS);
        window.type_text(name);
        window.key(NONE, Key::Enter);
        window.see("Creating…");
    };
    // Refused: the reason is told, but not in the dialog of another item.
    server.state().refused = vec!["POST /api/files/folder"];
    server.state().held = vec!["POST /api/files/folder", "POST /api/files/rename Second.zip"];
    new_folder(&mut window, "First");
    window.key(NONE, Key::Escape);
    window.click("Backup.zip");
    window.key(NONE, Key::F2);
    window.type_text("Second");
    window.key(NONE, Key::Enter);
    window.see("Renaming…");
    server.state().held.retain(|h| h.ends_with("zip"));
    window.see(REFUSAL);
    window.frames(10);
    assert!(window.shows("Renaming…"), "it still waits for its own answer");
    server.state().held.clear();
    window.see_gone("Renaming…");

    // Taken: the second New folder dialog and the second rename of one item stay open.
    server.state().refused.clear();
    server.state().held = vec!["POST /api/files/folder Third", "POST /api/files/folder Fourth"];
    new_folder(&mut window, "Third");
    window.key(NONE, Key::Escape);
    new_folder(&mut window, "Fourth");
    server.state().held.remove(0);
    window.see("Created “Third”");
    window.frames(10);
    assert!(window.shows("Creating…"));
    server.state().held.clear();
    window.see_gone("Creating…");

    server.state().held = vec!["POST /api/files/rename Fifth.png", "POST /api/files/rename Sixth.png"];
    for (item, name) in [("Holiday.png", "Fifth"), ("Holiday.png", "Sixth")] {
        window.click(item);
        window.key(NONE, Key::F2);
        window.type_text(name);
        window.key(NONE, Key::Enter);
        window.see("Renaming…");
        if name == "Fifth" {
            window.key(NONE, Key::Escape);
        }
    }
    server.state().held.remove(0);
    window.until("the first rename", |w| w.places("Fifth.png").len() == 1);
    window.frames(10);
    assert!(window.shows("Renaming…"));
    server.state().held.clear();
    window.see_gone("Renaming…");
}

#[test]
fn a_refused_name_stays_in_its_dialog() {
    let server = Server::start();
    server.state().refused = vec!["POST /api/files/folder", "POST /api/files/rename"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click(tma_ui::icons::ph::FOLDER_PLUS);
    window.type_text("Drafts");
    window.key(NONE, Key::Enter);
    window.see(REFUSAL);
    assert!(window.shows_line("Drafts") && window.shows("New folder"));
    // The field has the keyboard again, and a changed name starts over.
    window.type_text(" 2");
    window.see("Drafts 2");
    assert!(!window.shows(REFUSAL));
    server.state().refused.retain(|r| r.ends_with("rename"));
    window.key(NONE, Key::Enter);
    window.see_gone("In My Files");
    window.see("Created “Drafts 2”");

    window.click("Backup.zip");
    window.key(NONE, Key::F2);
    window.type_text("Archive");
    window.key(NONE, Key::Enter);
    window.see(REFUSAL);
    assert!(window.shows("Archive.zip"));
    server.state().refused.clear();
    window.key(NONE, Key::Enter);
    window.until("the rename", |_| server.sent("POST /api/files/rename").len() == 2);
    window.see("Archive.zip");
    window.until("the dialog closing", |w| !w.shows_line("Rename"));
}

/// Search lists items of many folders, so a name listed there may still be free in this one's.
#[test]
fn a_name_used_in_another_folder_is_free() {
    let server = Server::start();
    server.state().files.push(crate::server::item("other", "Plan old.docx", None));
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.key(Modifiers::COMMAND, Key::K);
    window.type_text("plan");
    window.key(NONE, Key::Enter);
    window.see("Results for");
    window.click("Plan.docx");
    window.key(NONE, Key::F2);
    window.type_text("Plan old");
    window.key(NONE, Key::Enter);
    let sent = json!({ "id": "inner", "name": "Plan old.docx" });
    window.until("the rename", |_| server.sent("POST /api/files/rename") == [sent.clone()]);
}

#[test]
fn details_say_when_they_cannot_be_had() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.right_click("Projects");
    window.click("Get info");
    window.see("1 file, 1 folder");
    window.key(NONE, Key::Escape);
    server.state().refused = vec!["GET /api/files/zip/info"];
    window.right_click("Backup.zip");
    window.click("Get info");
    window.see(REFUSAL);
}

/// Tab stays in the picture viewer, and one picture's failure is not told of the next.
#[test]
fn the_viewer_keeps_to_itself() {
    let server = Server::start();
    server.state().files.push(crate::server::item("lake", "Lake.png", None));
    server.state().held = vec!["GET /api/files/photo/download", "GET /api/files/lake/download"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.double_click("Holiday.png");
    window.see("1 of 2");
    let mut reached = std::collections::BTreeSet::new();
    for _ in 0..12 {
        window.key(NONE, Key::Tab);
        let on = window.context().memory(|m| m.focused());
        reached.insert(on.map(|id| window.name(id)).unwrap_or_default());
    }
    let own = ["Close", "Download", "Next image", "Previous image", "Zoom in", "Zoom out"];
    assert_eq!(reached.iter().map(String::as_str).collect::<Vec<_>>(), own);

    press(&mut window, "Next image");
    window.see("2 of 2");
    let waiting = |s: &Server| s.state().requests.iter().filter(|(r, _)| r.contains("/download")).count();
    window.until("both being loaded", |_| waiting(&server) == 2);
    server.state().refused = vec!["GET /api/files/photo/download"];
    server.state().held.retain(|r| r.contains("lake"));
    window.frames(1);
    std::thread::sleep(std::time::Duration::from_millis(200));
    window.frames(10);
    assert!(!window.shows(REFUSAL), "that was the other picture");
    press(&mut window, "Previous image");
    window.see(REFUSAL);
}

#[test]
fn lists_that_do_not_come_can_be_asked_for_again() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.resize(1280.0, 1600.0);
    window.click("Settings");
    for (page, opens, request, what, loaded) in [
        ("Security", "View sessions", "GET /api/sessions", "sessions", "No active sessions"),
        ("Administration", "Show all users", "GET /api/user/all", "users", "1 account total"),
        ("Administration", "View clients", "GET /api/user/active-clients", "clients", "No active desktop clients"),
        ("Sub-users", "", "GET /api/user/sub-users", "sub-users", "No sub-users yet"),
    ] {
        server.state().refused = vec![request];
        window.click(page);
        window.frames(20);
        if !opens.is_empty() {
            press(&mut window, opens);
        }
        window.see(&format!("Could not load {what}"));
        server.state().refused.clear();
        window.click("Refresh");
        window.see(loaded);
        window.key(NONE, Key::Escape);
    }
}

#[test]
fn escape_closes_the_limit_editor_before_its_dialog() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Settings");
    window.click("Administration");
    window.frames(20);
    press(&mut window, "Show all users");
    press(&mut window, "Default");
    window.see("Use default");
    window.key(NONE, Key::Escape);
    window.see_gone("Use default");
    assert!(window.shows("1 account total"));
    window.key(NONE, Key::Escape);
    window.see_gone("1 account total");
}

#[test]
fn a_page_of_users_that_does_not_come_can_be_asked_for_again() {
    let server = Server::start();
    server.state().more_users = true;
    server.state().held = vec!["GET /api/user/all"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Settings");
    window.click("Administration");
    window.frames(20);
    press(&mut window, "Show all users");
    let asked = |s: &Server| s.state().requests.iter().filter(|(r, _)| r.starts_with("GET /api/user/all")).count();
    window.until("the users being asked for", |_| asked(&server) == 1);
    server.state().held = vec!["GET /api/user/all grace"];
    window.see("1 account total");
    window.until("the next page being asked for", |_| asked(&server) == 2);
    server.state().refused = vec!["GET /api/user/all"];
    server.state().held.clear();
    window.see("Could not load more users");
    std::thread::sleep(std::time::Duration::from_millis(100));
    window.frames(40);
    assert_eq!(asked(&server), 2);
    server.state().refused.clear();
    press(&mut window, "Try again");
    window.see("grace@example.test");
}
