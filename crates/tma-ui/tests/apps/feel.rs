//! Every control on every screen answers the person using it: it changes under
//! the pointer, changes again when pressed, shows the keyboard's focus, is big
//! enough to hit and has a name a screen reader can say.

use std::collections::BTreeSet;

use egui::{Id, Pos2, Rect, Sense};
use tma_ui::HostKind;

use crate::dialogs::{share_both, share_until};
use crate::listing::fill;
use crate::server::{REFUSAL, Server};
use crate::window::Window;

/// WCAG 2.2, 2.5.8: the least a pointer target measures each way.
const MIN_TARGET: f32 = 24.0;
/// Fewer than this on a screen means the audit has stopped seeing them.
const LEAST: usize = 4;
/// Nothing is ever here, so the pointer rests on no control.
const AWAY: Pos2 = Pos2::new(-50.0, -50.0);

pub struct Control {
    id: Id,
    rect: Rect,
    /// Its full size, though scrolling may cut `rect` short.
    pub whole: egui::Rect,
    sense: Sense,
    pub name: String,
}

/// What can be clicked now. Fields and drag surfaces also sense drags; they answer in their own ways.
pub fn controls(window: &Window) -> Vec<Control> {
    window.context().viewport(|v| {
        let widgets = &v.prev_pass.widgets;
        let all = widgets.layers().flat_map(|(_, list)| list.iter());
        all.filter(|w| w.enabled && w.visible && w.sense.senses_click() && !w.sense.senses_drag())
            // An area (a dialog, the notices) senses clicks so they don't fall through; it is no control.
            .filter(|w| w.interact_rect.is_positive() && w.id != w.layer_id.id.with("move"))
            .map(|w| Control {
                id: w.id,
                rect: w.interact_rect,
                whole: w.rect,
                sense: w.sense,
                name: window.name(w.id),
            })
            .collect()
    })
}

fn hovered(window: &Window, id: Id) -> bool {
    window.context().interaction_snapshot(|i| i.hovered.contains(&id))
}

/// Whether the pointer meets `control` at its middle, or something that lies over it.
pub fn reaches(window: &mut Window, control: &Control) -> bool {
    window.point(control.whole.center());
    let met = hovered(window, control.id);
    window.point(AWAY);
    met
}

/// Check each control on screen, adding what is wrong to `found`.
fn audit(window: &mut Window, screen: &str, found: &mut BTreeSet<String>) {
    window.point(AWAY);
    crate::contrast::check(window, screen, found);
    let found_here = controls(window);
    assert!(found_here.len() >= LEAST, "{screen}: only {} controls to check", found_here.len());
    for control in found_here {
        let Control { id, rect, whole, sense, name } = control;
        let size = whole.size();
        let at = rect.center();
        let what = format!("{screen}: {:?} at {:.0},{:.0}", if name.is_empty() { "?" } else { &name }, at.x, at.y);
        let rest = window.drawn(rect);
        window.point(at);
        // Under a dialog or another control: not something the pointer can reach here.
        if !hovered(window, id) {
            window.point(AWAY);
            continue;
        }
        let hover = window.drawn(rect);
        // Pressed, then let go elsewhere, so nothing is set off.
        window.hold(at, true);
        let pressed = window.drawn(rect);
        window.point(AWAY);
        window.hold(AWAY, false);
        window.frames(6);
        if hover == rest {
            found.insert(format!("{what} does not answer the pointer"));
        }
        if pressed == hover {
            found.insert(format!("{what} does not answer a press"));
        }
        if name.is_empty() {
            found.insert(format!("{what} has no name"));
        }
        if size.min_elem() < MIN_TARGET {
            found.insert(format!("{what} is only {:.0}x{:.0}", size.x, size.y));
        }
        if sense.is_focusable() {
            let before = window.drawn(rect);
            window.context().memory_mut(|m| m.request_focus(id));
            window.frames(6);
            if window.drawn(rect) == before {
                found.insert(format!("{what} does not show the keyboard's focus"));
            }
            window.context().memory_mut(|m| m.surrender_focus(id));
            window.frames(6);
        }
    }
}

fn report(found: &BTreeSet<String>) {
    let list: Vec<&str> = found.iter().map(String::as_str).collect();
    assert!(found.is_empty(), "{} findings:\n{}", found.len(), list.join("\n"));
}

#[test]
fn files_and_dialogs_answer() {
    let mut found = BTreeSet::new();
    for kind in [HostKind::Web, HostKind::Desktop] {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        audit(&mut window, "files", &mut found);
        window.click("Budget.xlsx");
        audit(&mut window, "a selected file", &mut found);
        window.right_click("Budget.xlsx");
        audit(&mut window, "the file menu", &mut found);
        window.click("Share");
        audit(&mut window, "sharing", &mut found);
        window.click("30 days");
        window.click("Share");
        window.see("http://share.test/s/sheet");
        audit(&mut window, "a shared link", &mut found);
        window.click("Done");
        window.click("Upload");
        window.see("Choose files");
        audit(&mut window, "upload", &mut found);
        window.key(egui::Modifiers::NONE, egui::Key::Escape);
        window.click("Dashboard");
        window.see("Recent files");
        audit(&mut window, "dashboard", &mut found);
        window.click("My Files");
        window.click("Budget.xlsx");
        window.key(egui::Modifiers::NONE, egui::Key::Delete);
        window.frames(10);
        audit(&mut window, "deleting", &mut found);
    }
    report(&found);
}

#[test]
fn settings_answer() {
    let mut found = BTreeSet::new();
    for kind in [HostKind::Web, HostKind::Desktop] {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.until("the instance's facts", |_| server.asked("GET /api/user/max-upload-size-config"));
        window.click("Settings");
        window.see("Administration");
        for page in ["Profile", "Appearance", "Storage", "Sub-users", "Administration", "Updates", "Security", "About"]
        {
            window.click(page);
            window.frames(20);
            audit(&mut window, page, &mut found);
        }
    }
    report(&found);
}

#[test]
fn signing_in_answers() {
    let mut found = BTreeSet::new();
    let server = Server::start();
    for kind in [HostKind::Web, HostKind::Desktop] {
        let mut window = Window::start(kind, None);
        if kind == HostKind::Desktop {
            window.fill("Server", &server.base);
            window.key(egui::Modifiers::NONE, egui::Key::Enter);
            window.see("Password");
        }
        audit(&mut window, "sign in", &mut found);
    }
    report(&found);
}

#[test]
fn a_phone_answers() {
    let mut found = BTreeSet::new();
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.resize(390.0, 800.0);
    audit(&mut window, "phone", &mut found);
    report(&found);
}

/// Dialogs are drawn for a desktop; on a phone they must still fit between its edges, and a
/// notice must leave the tabs free.
#[test]
fn a_phone_holds_its_dialogs_and_notices() {
    // 277 is a phone of 360 with the largest text.
    for width in [277.0, 360.0] {
        dialogs_and_notices_fit(width);
    }
}

fn dialogs_and_notices_fit(width: f32) {
    let mut found = BTreeSet::new();
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.resize(width, 760.0);
    window.app.toasts.info("No preview for this kind of file");
    window.frames(20);
    let cross = controls(&window).into_iter().find(|c| c.name == "Dismiss").unwrap();
    assert!(cross.whole.bottom() < 760.0 - tma_ui::widgets::TAB_BAR, "it covers the tabs");
    let mut fits = |window: &mut Window, screen: &str| {
        window.frames(20);
        for control in controls(window).iter().filter(|c| c.whole.left() < 0.0 || c.whole.right() > width) {
            found.insert(format!("{screen}, {width} wide: {:?} runs off the side", control.name));
        }
        window.key(egui::Modifiers::NONE, egui::Key::Escape);
    };
    for (press_it, screen) in [("New folder", "a new folder"), ("Upload", "uploading")] {
        press(&mut window, press_it);
        fits(&mut window, screen);
    }
    window.click("Budget.xlsx");
    assert!(width < 300.0 || window.shows("1 selected"), "the bar says how many are picked");
    for (choice, screen) in [("Rename", "renaming"), ("Share", "sharing"), ("Delete", "a question")] {
        window.right_click("Budget.xlsx");
        window.click(choice);
        fits(&mut window, screen);
    }
    report(&found);
}

/// Settings scroll only up and down, so nothing on them may be wider than a phone.
#[test]
fn a_phone_holds_every_settings_page() {
    let mut found = BTreeSet::new();
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Settings");
    for page in ["Profile", "Appearance", "Storage", "Sub-users", "Administration", "Updates", "Security", "About"] {
        window.resize(1280.0, 760.0);
        window.click(page);
        for width in [277.0, 300.0, 360.0, 430.0, 540.0] {
            // Tall enough to have the whole page on screen.
            window.resize(width, 3000.0);
            window.frames(20);
            let all = controls(&window);
            assert!(all.len() > 5, "{page} is not there");
            for control in all {
                if control.rect.right() < control.whole.right() - 1.0 || control.whole.right() > width {
                    found.insert(format!("{page}, {width} wide: {:?} runs off the side", control.name));
                }
            }
        }
    }
    report(&found);
}

/// A page opened from halfway down another one starts with its title, and so does each after a restart.
#[test]
fn a_settings_page_opens_at_its_top() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.resize(1280.0, 320.0);
    window.click("Settings");
    window.click("Administration");
    let title = "Users, policies, network and maintenance for this server";
    window.point(window.place(title));
    window.scroll(-1500.0);
    assert!(!window.shows(title), "it is scrolled down");
    window.click("Appearance");
    assert!(window.shows("How TMA Cloud looks on this device"), "its title is off the screen");
    window.restart(&server);
    window.click("Settings");
    window.click("Administration");
    assert!(window.shows(title), "a new start still has the last one's place");
}

/// Links that differ, one that has expired, and pages the server refused, on a phone and beside it.
#[test]
fn mixed_links_and_missing_pages_answer() {
    // 300 is a phone of 390 with the largest text.
    for width in [300.0, 360.0, 1280.0] {
        let mut found = BTreeSet::new();
        let server = Server::start();
        server.state().more_users = true;
        share_until(&server, "photo", Some(50));
        share_until(&server, "sheet", Some(-1));
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.resize(width, 760.0);
        let mut look = |window: &mut Window, screen: &str| {
            window.frames(20);
            let all = controls(window);
            for (i, control) in all.iter().enumerate() {
                let apart = |other: &Control| !control.whole.shrink(1.0).intersects(other.whole);
                // The list it is in may end before the window does.
                let cut = control.rect.right() < control.whole.right() - 1.0;
                if cut || control.whole.left() < 0.0 || control.whole.right() > width {
                    found.insert(format!("{screen}, {width} wide: {:?} runs off the side", control.name));
                }
                if control.name.contains("Share") && !all[i + 1..].iter().filter(|o| o.name.contains("Stop")).all(apart)
                {
                    found.insert(format!("{screen}, {width} wide: {:?} is on another button", control.name));
                }
            }
            // Pressing and dragging off the button in the list, as the audit does, scrolls the list.
            if screen == "a page that did not come" {
                crate::contrast::check(window, screen, &mut found);
            } else {
                audit(window, screen, &mut found);
            }
        };
        window.right_click("Budget.xlsx");
        window.click("Share");
        window.see("1 link has expired");
        look(&mut window, "an expired link");
        window.key(egui::Modifiers::NONE, egui::Key::Escape);
        share_both(&mut window, "Budget.xlsx", "Holiday.png");
        window.see("http://share.test/s/photo");
        look(&mut window, "links that differ");
        window.click("Share the other item");
        look(&mut window, "sharing the rest");
        window.key(egui::Modifiers::NONE, egui::Key::Escape);

        fill(&server, 900, None);
        window.key(egui::Modifiers::NONE, egui::Key::F5);
        window.see("0000.txt");
        for grid in [false, true] {
            window.app.prefs.grid_view = grid;
            window.key(egui::Modifiers::NONE, egui::Key::Home);
            server.state().refused = vec!["GET /api/files"];
            window.key(egui::Modifiers::NONE, egui::Key::End);
            window.see("Could not load more items");
            look(&mut window, "a page that did not come");
            server.state().refused.clear();
            press(&mut window, "Try again");
            window.see_gone("Could not load more items");
            window.key(egui::Modifiers::NONE, egui::Key::F5);
            window.frames(20);
        }
        server.state().refused = vec!["GET /api/user/signup-status", "GET /api/user/max-upload-size-config"];
        for page in ["Security", "Administration", "Storage"] {
            window.resize(1280.0, 760.0);
            window.click(if page == "Security" { "Settings" } else { page });
            window.click(page);
            window.resize(width, 760.0);
            window.see("Could not load");
            look(&mut window, page);
        }
        report(&found);
    }
}

/// Press the control a screen reader calls `name`, once it is there and nothing lies over it: a
/// notice may for a while.
pub fn press(window: &mut Window, name: &str) {
    for _ in 0..4 {
        window.until(&format!("a control called {name:?}"), |w| controls(w).iter().any(|c| c.name.contains(name)));
        let control = controls(window).into_iter().find(|c| c.name.contains(name)).unwrap();
        window.point(control.rect.center());
        if hovered(window, control.id) {
            return press_control(window, &control);
        }
        // A notice stays for as long as the pointer is on it, then for eight seconds at most.
        window.point(AWAY);
        window.frames(180);
    }
    panic!("{name:?} stays under something else");
}

/// Press the part of `control` that is on screen.
pub fn press_control(window: &mut Window, control: &Control) {
    let at = control.rect.center();
    window.point(at);
    window.hold(at, true);
    window.hold(at, false);
    window.frames(12);
}

#[test]
fn menus_and_file_dialogs_answer() {
    let mut found = BTreeSet::new();
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    let escape = |window: &mut Window| window.key(egui::Modifiers::NONE, egui::Key::Escape);
    press(&mut window, "Grid");
    audit(&mut window, "the grid", &mut found);
    press(&mut window, "Sort");
    audit(&mut window, "the sort menu", &mut found);
    escape(&mut window);
    press(&mut window, "ada@example.test");
    window.see("Sign out");
    audit(&mut window, "the account menu", &mut found);
    escape(&mut window);
    press(&mut window, "New folder");
    audit(&mut window, "a new folder", &mut found);
    escape(&mut window);
    window.right_click("Budget.xlsx");
    window.click("Rename");
    audit(&mut window, "renaming", &mut found);
    escape(&mut window);
    window.right_click("Budget.xlsx");
    window.click("Get info");
    window.see("Location");
    window.frames(20);
    audit(&mut window, "file details", &mut found);
    escape(&mut window);
    window.double_click("Holiday.png");
    window.frames(20);
    audit(&mut window, "the viewer", &mut found);
    report(&found);
}

#[test]
fn settings_dialogs_answer() {
    let mut found = BTreeSet::new();
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Settings");
    for (page, opens) in [
        ("Storage", "Maximum upload size"),
        ("Storage", "Storage bucket"),
        ("Sub-users", "Add sub-user"),
        ("Administration", "Show all users"),
        ("Security", "Manage"),
        ("Security", "View sessions"),
        ("Security", "Sign out everywhere"),
    ] {
        window.click(page);
        window.frames(20);
        press(&mut window, opens);
        window.loaded();
        window.frames(20);
        audit(&mut window, opens, &mut found);
        window.key(egui::Modifiers::NONE, egui::Key::Escape);
    }
    report(&found);
}

/// What a dialog turns into when the server says no.
#[test]
fn refusals_answer() {
    let mut found = BTreeSet::new();
    let server = Server::start();
    server.state().files.iter_mut().filter(|f| f.id == "sheet").for_each(|f| f.shared = true);
    server.state().refused = vec!["POST /api/files/folder", "POST /api/files/share/links", "GET /api/sessions"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    press(&mut window, "New folder");
    window.key(egui::Modifiers::NONE, egui::Key::Enter);
    window.see(REFUSAL);
    audit(&mut window, "a refused name", &mut found);
    window.key(egui::Modifiers::NONE, egui::Key::Escape);
    window.right_click("Budget.xlsx");
    window.click("Share");
    window.see("Try again");
    audit(&mut window, "a link that did not come", &mut found);
    window.key(egui::Modifiers::NONE, egui::Key::Escape);
    window.click("Settings");
    window.click("Security");
    window.frames(20);
    press(&mut window, "View sessions");
    window.see("Could not load sessions");
    audit(&mut window, "a list that did not come", &mut found);
    report(&found);
}

/// A notice stays while it is pointed at, and its cross takes it away.
#[test]
fn a_notice_waits_for_its_reader() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.app.toasts.error("Could not save the file");
    window.see("Could not save the file");
    window.frames(100);
    assert!(window.shows("Could not save the file"), "an error outlasts five seconds");
    let at = window.place("Could not save the file");
    window.point(at);
    window.frames(300);
    assert!(window.shows("Could not save the file"), "it stays under the pointer");
    window.point(AWAY);
    window.frames(200);
    assert!(!window.shows("Could not save the file"), "it leaves by itself");
    window.app.toasts.error("Again");
    window.see("Again");
    window.frames(10);
    let cross = controls(&window).into_iter().find(|c| c.name == "Dismiss").unwrap().rect.center();
    window.point(cross);
    window.hold(cross, true);
    window.hold(cross, false);
    assert!(!window.shows("Again"));
}

/// With less motion asked for, what would slide jumps to its place.
#[test]
fn less_motion_means_no_sliding() {
    for less in [false, true] {
        let server = Server::start();
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.app.prefs.less_motion = less;
        window.frames(2);
        assert_eq!(tma_ui::widgets::still(window.context()), less);
        let ctx = window.context().clone();
        let id = egui::Id::unique("probe");
        let half = |on| {
            let mut value = 0.0;
            let output = ctx.run_ui(egui::RawInput::default(), |ui| value = tma_ui::widgets::glide(ui, id, on, 10.0));
            output.drop_without_applying_deltas();
            value
        };
        half(false);
        assert_eq!(half(true) == 1.0, less, "less motion: {less}");
    }
}

/// Tab walks through the controls, and Enter presses the one it is on and nothing else.
#[test]
fn tab_reaches_controls_and_enter_presses_them() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Projects");
    let mut reached = Vec::new();
    // A button that stays on the page, or what else Enter did would go unseen.
    while !reached.last().is_some_and(|n: &String| n.contains("Grid")) {
        assert!(reached.len() < 25, "Tab never got there: {reached:?}");
        window.key(egui::Modifiers::NONE, egui::Key::Tab);
        let on = window.context().memory(|m| m.focused());
        reached.push(on.map(|id| window.name(id)).unwrap_or_default());
    }
    window.key(egui::Modifiers::NONE, egui::Key::Enter);
    window.frames(40);
    assert!(window.app.prefs.grid_view, "Enter presses the button");
    assert!(!window.shows("Plan.docx"), "the selected folder stays shut");
    // Clicking an item takes the keyboard back to the list.
    window.click("My Files");
    window.key(egui::Modifiers::NONE, egui::Key::Tab);
    window.click("Projects");
    window.key(egui::Modifiers::NONE, egui::Key::Enter);
    window.see("Plan.docx");
}

/// Enter says yes to a question, unless the keyboard is on the cross that closes it.
#[test]
fn enter_on_the_cross_is_not_a_yes() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    for (tabs, deleted) in [(true, false), (false, true)] {
        window.right_click("Budget.xlsx");
        window.click("Delete");
        window.see("Move to trash?");
        for _ in 0..8 {
            let on = window.context().memory(|m| m.focused());
            if !tabs || on.is_some_and(|id| window.name(id) == "Close") {
                break;
            }
            window.key(egui::Modifiers::NONE, egui::Key::Tab);
        }
        window.key(egui::Modifiers::NONE, egui::Key::Enter);
        window.see_gone("Move to trash?");
        if deleted {
            window.until("the deletion", |_| server.asked("POST /api/files/delete"));
        }
        window.frames(20);
        assert_eq!(server.asked("POST /api/files/delete"), deleted);
    }
}
