//! Settings and notices: which pages each account and each app gets.

use tma_ui::HostKind;

use crate::feel::press;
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

/// New backup codes are a new way in, so they take a code and not only an open session.
#[test]
fn new_backup_codes_take_a_code() {
    let server = Server::start();
    (server.state().mfa, server.state().user.mfa_enabled) = (true, true);
    let mut window = Window::signed_in(HostKind::Desktop, &server);
    window.click("Settings");
    window.click("Security");
    window.click("Manage");
    // This line moves the button down when it comes.
    window.see("4 backup codes remaining");
    window.click("Regenerate backup codes");
    window.see("Your current ones will stop working");
    window.click("Regenerate");
    window.frames(20);
    assert!(!server.asked("POST /api/mfa/backup-codes/regenerate"), "nothing is sent without a code");
    window.click("000000 or ABCD-EFGH");
    window.type_text("123456");
    window.click("Regenerate");
    window.see("NEWC-ODES");
    assert_eq!(server.sent("POST /api/mfa/backup-codes/regenerate")[0]["code"], "123456");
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

/// A setting that could not be read says so and can be asked for again where it is shown.
#[test]
fn settings_that_do_not_come_can_be_asked_for_again() {
    for (page, request, told, loaded) in [
        ("Security", "GET /api/user/signup-status", "Could not load", "Your admin has turned off"),
        ("Administration", "GET /api/user/signup-status", "Could not load", "Sign-up is on"),
        ("Storage", "GET /api/user/max-upload-size-config", "Could not load", "1 MB"),
    ] {
        let server = Server::start();
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.until("the instance's facts", |_| server.asked("GET /api/user/max-upload-size-config"));
        window.frames(20);
        // Storage has two such cards; the other one is the bucket's, which the stand-in server does not know.
        window.resize(1280.0, 1800.0);
        window.click("Settings");
        server.state().refused = vec![request];
        window.click(page);
        window.see(told);
        if page == "Administration" {
            // The totals above move the button when they come.
            window.see("Unavailable");
        }
        window.frames(20);
        let asked = server.sent(request).len();
        server.state().refused.clear();
        press(&mut window, if page == "Storage" { "Try again: Maximum upload size" } else { "Try again" });
        window.until("the question", |_| server.sent(request).len() == asked + 1);
        window.see(loaded);
    }
}

/// On a slow connection the page can be open before the app knows that this is the first user.
#[test]
fn storage_opened_before_the_first_user_is_known_still_loads() {
    let server = Server::start();
    server.state().held = vec!["GET /api/user/signup-status"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Settings");
    window.click("Storage");
    window.see("of 1 GB used");
    assert!(!window.shows("Storage bucket"), "only the first user sets it up");
    assert!(!window.shows("set up yet") && !window.shows("Your admin"), "nothing is known about either yet");
    server.state().held.clear();
    window.see("a-long-account-name");
}

#[test]
fn a_member_is_told_when_storage_is_not_set_up() {
    for storage in [false, true] {
        let server = Server::start();
        (server.state().storage, server.state().first_user) = (storage, false);
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.click("Settings");
        window.click("Storage");
        window.see("Your admin manages storage limits");
        assert_eq!(window.shows("Storage isn't set up yet"), !storage);
    }
}
