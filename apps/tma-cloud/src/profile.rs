//! The demo profile: with `TMA_CLOUD_DEMO=<server URL>` (set by `cargo xtask demo
//! --desktop`) this copy is "TMA Cloud Demo", with its own window, settings, saved
//! sign-in and Cloud Drive folder, so it runs beside a real install without touching it.

use std::sync::OnceLock;

const NAME: &str = "TMA Cloud";
const DEMO_NAME: &str = "TMA Cloud Demo";

struct Profile {
    demo_server: Option<String>,
    demo_token: Option<String>,
    /// Where `cargo xtask demo ui` reaches this copy, and the token it must send.
    demo_control: Option<(String, String)>,
}

fn current() -> &'static Profile {
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    PROFILE.get_or_init(|| {
        let demo_server = demo_server_from(std::env::var("TMA_CLOUD_DEMO").ok());
        // Only with a demo server, so a stray variable never signs a real copy in.
        let demo_token = demo_server.as_ref().and(std::env::var("TMA_CLOUD_DEMO_TOKEN").ok()).filter(|t| !t.is_empty());
        let demo_control = demo_server.as_ref().and_then(|_| {
            let address = std::env::var("TMA_CLOUD_DEMO_CONTROL").ok().filter(|a| !a.is_empty())?;
            let token = std::env::var("TMA_CLOUD_DEMO_CONTROL_TOKEN").ok().filter(|t| !t.is_empty())?;
            Some((address, token))
        });
        Profile { demo_server, demo_token, demo_control }
    })
}

/// An http(s) URL without its trailing slash; anything else leaves the demo profile off.
fn demo_server_from(value: Option<String>) -> Option<String> {
    let value = value?.trim().trim_end_matches('/').to_string();
    (value.starts_with("http://") || value.starts_with("https://")).then_some(value)
}

/// The demo server, when this copy runs the demo profile.
pub fn demo_server() -> Option<&'static str> {
    current().demo_server.as_deref()
}

/// A session `cargo xtask demo --desktop` signed in for this copy, used when none is saved.
pub fn demo_token() -> Option<&'static str> {
    current().demo_token.as_deref()
}

/// The demo control's loopback address and token, when `cargo xtask demo --desktop` set them.
pub fn demo_control() -> Option<(String, String)> {
    current().demo_control.clone()
}

pub fn is_demo() -> bool {
    demo_server().is_some()
}

/// The window title, and the name settings, the saved sign-in and the drive folder go under.
pub fn name() -> &'static str {
    if is_demo() { DEMO_NAME } else { NAME }
}

/// Where Cloud Drive appears: the platform default normally, "TMA Cloud Demo" in the home folder for the demo.
pub fn drive_folder() -> Option<String> {
    if !is_demo() {
        return None;
    }
    dirs::home_dir().map(|home| home.join(DEMO_NAME).to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_server_needs_a_url() {
        assert_eq!(demo_server_from(Some("http://localhost:3100/".into())).as_deref(), Some("http://localhost:3100"));
        assert_eq!(demo_server_from(Some("yes".into())), None);
        assert_eq!(demo_server_from(None), None);
    }
}
