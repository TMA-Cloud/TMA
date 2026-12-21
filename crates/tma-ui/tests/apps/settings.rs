//! Settings and notices: which pages each account and each app gets.

use tma_ui::HostKind;

use crate::server::Server;
use crate::window::Window;

const PAGES: [&str; 9] =
    ["Profile", "Appearance", "Storage", "Sub-users", "Administration", "Updates", "Security", "Desktop app", "About"];

#[test]
fn pages_depend_on_the_account_and_the_app() {
    for kind in [HostKind::Web, HostKind::Desktop] {
        // (first user, sub-user): the first user, another owner, someone's sub-user.
        for (first_user, sub_user) in [(true, false), (false, false), (false, true)] {
            let server = Server::start();
            server.state().first_user = first_user;
            server.state().user.is_sub_user = sub_user;
            let mut window = Window::signed_in(kind, &server);
            window.until("the instance's facts", |_| server.asked("GET /api/user/max-upload-size-config"));
            window.click("Settings");
            window.see("Back to files");
            window.until("the pages", |w| w.shows_line("Administration") == first_user);
            for page in PAGES {
                let expected = match page {
                    "Sub-users" => !sub_user,
                    "Administration" => first_user,
                    "Desktop app" => kind == HostKind::Desktop,
                    _ => true,
                };
                assert_eq!(window.shows_line(page), expected, "{page}: {kind:?}, {first_user}, {sub_user}");
            }
        }
    }
}

/// Turning browser sign-in off from a browser would lock that person out.
#[test]
fn desktop_only_is_switched_on_from_the_desktop_app() {
    for kind in [HostKind::Web, HostKind::Desktop] {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.until("the instance's facts", |_| server.asked("GET /api/user/max-upload-size-config"));
        window.click("Settings");
        window.click("Administration");
        window.see("Desktop app only");
        assert_eq!(window.shows("Turn this on from the desktop app."), kind == HostKind::Web);
    }
}

#[test]
fn newer_releases_are_announced_where_they_can_be_installed() {
    let server = Server::start();
    let mut desktop = Window::signed_in(HostKind::Desktop, &server);
    desktop.see("Updates available");
    assert!(desktop.shows("999.0.0"));
    // The web app is the server's own build, and the server is current.
    let mut web = Window::signed_in(HostKind::Web, &server);
    web.until("the versions", |_| server.sent("GET /api/version/latest").len() == 2);
    web.frames(20);
    assert!(!web.shows("Updates available"));
}

#[test]
fn a_missing_bucket_is_pointed_out_to_those_who_can_fix_it() {
    for first_user in [true, false] {
        let server = Server::start();
        server.state().storage = false;
        server.state().first_user = first_user;
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.see(if first_user { "Connect a storage bucket" } else { "Ask your administrator to connect a bucket" });
        assert_eq!(window.shows("Set up storage"), first_user);
    }
}
