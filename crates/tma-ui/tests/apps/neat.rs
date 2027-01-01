//! On a phone no line of text lies over another, and none runs out of its place.

use std::collections::BTreeSet;

use egui::{Rect, Shape, Vec2};
use tma_ui::HostKind;

use crate::contrast::texts;
use crate::dialogs::share_until;
use crate::feel::press;
use crate::server::{Server, item};
use crate::window::Window;

const WIDTHS: [f32; 5] = [277.0, 300.0, 360.0, 430.0, 640.0];

/// Every line on screen, with its place and what cuts it off; behind an open dialog, nothing.
fn lines(window: &Window, width: f32) -> Vec<(String, Rect, Rect)> {
    let shapes = window.shapes();
    // A dialog's backdrop hides what was drawn before it.
    let covers = |s: &Shape| matches!(s, Shape::Rect(r) if r.rect.width() >= width && r.rect.height() >= 300.0);
    let from = shapes.iter().rposition(|c| covers(&c.shape)).unwrap_or(0);
    let mut out = Vec::new();
    for clipped in &shapes[from..] {
        let mut here = Vec::new();
        texts(&clipped.shape, &mut here);
        for text in here {
            let rows = text.galley.rows.len();
            assert!(rows < 2 || !text.galley.job.justify, "{:?} is pulled apart to fill its lines", text.galley.text());
            for row in &text.galley.rows {
                let area = row.visuals.mesh_bounds.translate(row.pos.to_vec2() + text.pos.to_vec2());
                let words = row.text().trim().to_string();
                if !words.is_empty() && clipped.clip_rect.y_range().contains(area.center().y) {
                    out.push((words, area, clipped.clip_rect));
                }
            }
        }
    }
    out
}

/// No dialog, menu or notice goes past the side of the screen.
fn inside(window: &Window, width: f32, screen: &str, found: &mut BTreeSet<String>) {
    let floating = window.context().memory(|m| {
        let shown = m.areas().visible_layer_ids().into_iter();
        shown.filter_map(|layer| m.area_rect(layer.id)).collect::<Vec<Rect>>()
    });
    for area in floating.iter().filter(|a| a.left() < 0.0 || a.right() > width) {
        let (from, to) = (area.left(), area.right());
        found.insert(format!("{screen}, {width} wide: a dialog or menu goes from {from:.0} to {to:.0}"));
    }
}

pub fn look(window: &mut Window, width: f32, screen: &str, found: &mut BTreeSet<String>) {
    window.frames(20);
    let all = lines(window, width);
    assert!(all.len() > 2, "{screen}, {width} wide: nothing to look at");
    inside(window, width, screen, found);
    for (i, (words, area, clip)) in all.iter().enumerate() {
        if area.left() < clip.left() - 1.0 || area.right() > clip.right().min(width) + 1.0 {
            found.insert(format!("{screen}, {width} wide: {words:?} is cut off"));
        }
        let own = area.shrink2(Vec2::splat(1.0));
        for (other, _, _) in all[i + 1..].iter().filter(|(_, at, _)| own.intersects(at.shrink2(Vec2::splat(1.0)))) {
            found.insert(format!("{screen}, {width} wide: {words:?} and {other:?} lie over each other"));
        }
    }
}

pub fn report(found: &BTreeSet<String>) {
    let list: Vec<&str> = found.iter().map(String::as_str).collect();
    assert!(found.is_empty(), "{} findings:\n{}", found.len(), list.join("\n"));
}

#[test]
fn files_on_a_phone_are_neat() {
    let mut found = BTreeSet::new();
    for width in WIDTHS {
        let server = Server::start();
        server.state().storage = false;
        server.state().user.email = "bartholomew.featherstonehaugh@accounting.example.test".into();
        let long = "A folder about the long summer holiday of the whole family";
        server.state().files.push(item("long", long, None));
        server.state().files.push(item("report", &format!("{long}.pdf"), None));
        share_until(&server, "photo", Some(50));
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.resize(width, 760.0);
        window.see("Connect a storage bucket");
        look(&mut window, width, "files", &mut found);
        for (choice, screen) in [("Rename", "renaming"), ("Get info", "details"), ("Share", "sharing")] {
            window.right_click("Holiday.png");
            window.click(choice);
            look(&mut window, width, screen, &mut found);
            window.key(egui::Modifiers::NONE, egui::Key::Escape);
        }
        window.app.prefs.grid_view = true;
        look(&mut window, width, "the grid", &mut found);
        window.app.prefs.grid_view = false;
        window.frames(5);
        window.double_click(long);
        window.see("This folder is empty");
        look(&mut window, width, "a long folder", &mut found);

        press(&mut window, "Account");
        window.see("Sign out");
        window.frames(20);
        // It lies over the page, so only its own words count.
        assert!(!lines(&window, width).is_empty());
        inside(&window, width, "the account menu", &mut found);
        window.key(egui::Modifiers::NONE, egui::Key::Escape);

        let member = Server::start();
        (member.state().storage, member.state().first_user) = (false, false);
        let mut window = Window::signed_in(HostKind::Web, &member);
        window.resize(width, 760.0);
        window.see("Storage is not set up yet");
        look(&mut window, width, "a member without storage", &mut found);
    }
    report(&found);
}

#[test]
fn two_factor_on_a_phone_is_neat() {
    let mut found = BTreeSet::new();
    for width in WIDTHS {
        let server = Server::start();
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.click("Settings");
        // It moves the pages below it down when it comes.
        window.see("Administration");
        window.click("Security");
        press(&mut window, "Manage");
        window.resize(width, 760.0);
        press(&mut window, "Turn on");
        window.see("Or enter this code manually:");
        look(&mut window, width, "setting it up", &mut found);
        window.click("000000");
        window.type_text("123456");
        window.key(egui::Modifiers::NONE, egui::Key::Enter);
        window.see("Use a backup code to sign in");
        // The notice about it lies over the dialog for a while.
        window.frames(300);
        look(&mut window, width, "backup codes", &mut found);
        press(&mut window, "Continue");
        window.see("Sign out your other devices?");
        look(&mut window, width, "signing out others", &mut found);
        window.key(egui::Modifiers::NONE, egui::Key::Escape);
        window.frames(10);
        press(&mut window, "Manage");
        window.see("Turn off");
        look(&mut window, width, "two-factor is on", &mut found);
        for screen in ["Regenerate backup codes", "Turn off"] {
            press(&mut window, screen);
            look(&mut window, width, screen, &mut found);
            press(&mut window, "Cancel");
        }
    }
    report(&found);
}

#[test]
fn settings_on_a_phone_are_neat() {
    let mut found = BTreeSet::new();
    for width in WIDTHS {
        let server = Server::start();
        server.state().people = true;
        server.state().other_users = 2;
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.click("Settings");
        let wide = |window: &mut Window, page: &str| {
            window.resize(1280.0, 1600.0);
            window.click(page);
            // What each page shows once its answers are in.
            let there = match page {
                "Storage" => "a-long-account-name",
                "Sub-users" => "2/7)",
                "Administration" => "Sign people out after",
                other => other,
            };
            window.see(there);
        };
        // The tall window has no scroll bar, which takes 15 points of a real one.
        let room = width - 15.0;
        for page in ["Profile", "Appearance", "Storage", "Sub-users", "Administration", "Updates", "Security", "About"]
        {
            wide(&mut window, page);
            window.resize(room, 3000.0);
            look(&mut window, room, page, &mut found);
        }
        for (page, opens) in [
            ("Storage", "Maximum upload size"),
            ("Storage", "Storage bucket"),
            ("Sub-users", "Add sub-user"),
            ("Sub-users", "Remove bartholomew"),
            ("Sub-users", "3/7"),
            ("Administration", "Show all users"),
            ("Administration", "Review orphans"),
            ("Administration", "View clients"),
            ("Security", "Manage"),
            ("Security", "View sessions"),
        ] {
            wide(&mut window, page);
            window.frames(20);
            press(&mut window, opens);
            window.loaded();
            window.resize(room, 3000.0);
            look(&mut window, room, opens, &mut found);
            window.key(egui::Modifiers::NONE, egui::Key::Escape);
        }
    }
    report(&found);
}

/// The lists before they are there, which on a slow connection is long enough to be read.
#[test]
fn lists_on_their_way_are_neat_on_a_phone() {
    let mut found = BTreeSet::new();
    for (page, opens, request) in [
        ("Administration", "Show all users", "GET /api/user/all"),
        ("Administration", "View clients", "GET /api/user/active-clients"),
        ("Administration", "Review orphans", "GET /api/user/orphans"),
        ("Security", "View sessions", "GET /api/sessions"),
    ] {
        let server = Server::start();
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.resize(1280.0, 1600.0);
        window.click("Settings");
        window.click(page);
        if page == "Administration" {
            // The stand-in server knows no totals; the notice about that would lie over the dialog.
            window.see("Not in the stand-in server");
            window.see_gone("Not in the stand-in server");
        }
        server.state().held = vec![request];
        press(&mut window, opens);
        for width in WIDTHS {
            window.resize(width - 15.0, 760.0);
            look(&mut window, width - 15.0, opens, &mut found);
        }
        server.state().held.clear();
    }
    report(&found);
}
