//! Signing in and out, and what survives a restart, in each app.

use tma_ui::{HostKind, SavedSession};

use crate::server::Server;
use crate::window::Window;

/// Fill in and send the sign-in form that is on screen.
fn sign_in(window: &mut Window, password: &str) {
    window.fill("Email", "ada@example.test");
    window.fill("Password", password);
    window.click("Sign in");
}

#[test]
fn both_apps_sign_in_and_out() {
    for kind in [HostKind::Web, HostKind::Desktop] {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        window.click("ada@example.test");
        window.click("Sign out");
        window.see("Sign in to TMA Cloud");
        window.until("telling the server", |_| server.asked("POST /api/logout"));
        // Only the desktop app chooses its server; the web app is served by it.
        assert_eq!(window.shows("Server"), kind == HostKind::Desktop, "{kind:?}");

        window.click("Sign in");
        window.see("Enter your email address");
        assert!(!server.asked("POST /api/login"), "an empty form is not sent");
        sign_in(&mut window, "wrong-password");
        window.see("Invalid credentials");
        sign_in(&mut window, "right-password");
        window.see("Budget.xlsx");
        assert_eq!(server.sent("POST /api/login").last().unwrap()["email"], "ada@example.test");
    }
}

#[test]
fn two_step_accounts_are_asked_for_a_code() {
    for kind in [HostKind::Web, HostKind::Desktop] {
        let server = Server::start();
        server.state().mfa = true;
        let mut window = Window::signed_in(kind, &server);
        window.click("ada@example.test");
        window.click("Sign out");
        sign_in(&mut window, "right-password");
        window.see("Two-step verification");
        assert!(!window.shows("MFA code required"), "asking for the code is not an error");
        window.fill("Verification code", "000000");
        window.click("Verify");
        window.see("That code didn't work");
        window.fill("Verification code", "123456");
        window.click("Verify");
        window.see("Budget.xlsx");
    }
}

#[test]
fn new_accounts_get_the_password_rule_first() {
    let server = Server::start();
    let mut window = Window::start(HostKind::Desktop, Some(SavedSession { server: server.base.clone(), token: None }));
    window.see("Connected");
    window.click("Create an account");
    window.fill("Name", "Ada");
    window.fill("Email", "ada@example.test");
    window.fill("Password", "short");
    window.click("Create account");
    window.see("Use at least 8 characters for your password");
    window.fill("Password", "right-password");
    window.click("Create account");
    window.see("Budget.xlsx");
    assert_eq!(server.sent("POST /api/signup").len(), 1);
}

#[test]
fn the_desktop_app_remembers_its_session() {
    let server = Server::start();
    let window = Window::signed_in(HostKind::Desktop, &server);
    let saved = window.computer.lock().unwrap().saved.clone().unwrap();
    assert_eq!(saved, SavedSession { server: server.base.clone(), token: Some("signed-in".into()) });
    let web = Window::signed_in(HostKind::Web, &server);
    assert_eq!(web.computer.lock().unwrap().saved, None, "the browser keeps its own cookie");

    // The next start goes straight in; signing out forgets the session but not the server.
    let mut window = Window::start(HostKind::Desktop, Some(saved));
    window.see("Budget.xlsx");
    window.click("ada@example.test");
    window.click("Sign out");
    let saved = window.computer.lock().unwrap().saved.clone().unwrap();
    assert_eq!(saved, SavedSession { server: server.base.clone(), token: None });
}

/// A server that is down must not cost the saved sign-in; a session it refuses must.
#[test]
fn a_restart_tells_offline_from_signed_out() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let saved = |server: String| Some(SavedSession { server, token: Some("signed-in".into()) });
    let mut window = Window::start(HostKind::Desktop, saved(format!("http://{free}")));
    window.see("You are still signed in");
    assert!(window.computer.lock().unwrap().saved.as_ref().unwrap().token.is_some());

    let server = Server::start();
    server.state().signed_out = true;
    let mut window = Window::start(HostKind::Desktop, saved(server.base.clone()));
    window.see("Sign in to TMA Cloud");
}

#[test]
fn a_session_ended_elsewhere_returns_to_sign_in() {
    for kind in [HostKind::Web, HostKind::Desktop] {
        let server = Server::start();
        let mut window = Window::signed_in(kind, &server);
        server.state().signed_out = true;
        window.click("Starred");
        window.see("Your session ended. Sign in again.");
        assert!(window.shows("Sign in to TMA Cloud"));
        assert!(!window.shows("Budget.xlsx"));
    }
}
