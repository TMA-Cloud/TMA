//! The real interface, driven as a person would: it runs without a window
//! against a small stand-in server, clicks go to the text on screen, and the
//! checks read what is shown and what was asked of the server.
//!
//! The web and desktop apps share this interface and differ through `Host`, so
//! whatever both have is tested for both, and each difference for each.
#![expect(clippy::unwrap_used, clippy::panic, reason = "tests fail loudly on purpose")]

mod contrast;
mod feel;
mod files;
mod permissions;
mod server;
mod settings;
mod sign_in;
mod window;
