//! Work that ends while the person has moved on: a cancelled transfer, and a
//! sign-in check nobody waits for any more.

use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{Key, Modifiers};
use tma_core::api::User;
use tma_ui::{HostKind, SavedSession};

use crate::server::Server;
use crate::window::Window;

#[test]
fn a_cancelled_upload_stops_and_is_no_failure() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Desktop, &server);
    let path = std::env::temp_dir().join(format!("tma-ui-cancel-{}.txt", std::process::id()));
    std::fs::write(&path, "never answered").unwrap();
    window.computer.lock().unwrap().clipboard = (vec![path.clone()], 1);
    // While its state is held the server answers nothing.
    let held = server.state();
    window.key(Modifiers::COMMAND, Key::V);
    window.see("Uploading");
    window.click(tma_ui::icons::ph::X_CIRCLE);
    window.see("Cancelled");
    window.frames(10);
    assert!(!window.shows("not uploaded"), "cancelling is no issue to report");
    // Neither the headline nor the row calls it finished or failed.
    assert_eq!(window.places(tma_ui::icons::ph::PROHIBIT).len(), 2);
    assert!(!window.shows(tma_ui::icons::ph::CHECK_CIRCLE) && !window.shows(tma_ui::icons::ph::WARNING_CIRCLE));
    drop(held);
    let _ = std::fs::remove_file(path);
}

/// A server that hangs up on the first request, and answers the second when told what to say.
fn unsteady() -> (String, Receiver<()>, Sender<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let ((asked, was_asked), (say, said)) = (channel(), channel::<String>());
    std::thread::spawn(move || {
        drop(listener.accept().unwrap());
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.read(&mut [0u8; 4096]);
        asked.send(()).unwrap();
        let _ = stream.write_all(said.recv().unwrap().as_bytes());
    });
    (base, was_asked, say)
}

#[test]
fn a_reconnect_try_never_takes_over_the_sign_in_form() {
    let user = User { id: "ada".into(), email: "ada@example.test".into(), ..User::default() };
    let body = serde_json::to_string(&user).unwrap();
    let signed_in = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}", body.len());
    for answer in [signed_in, String::new()] {
        let (server, asked, say) = unsteady();
        let saved = SavedSession { server, token: Some("signed-in".into()) };
        let mut window = Window::start(HostKind::Desktop, Some(saved));
        window.see("You are still signed in");
        window.click("Try now");
        asked.recv().unwrap();
        window.click("Sign in again");
        window.fill("Email", "someone.else@example.test");
        say.send(answer).unwrap();
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            window.frames(1);
        }
        assert!(window.shows("Sign in to TMA Cloud") && window.shows("someone.else@example.test"));
    }
}
