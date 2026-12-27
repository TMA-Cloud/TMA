//! What the app shell provides: the web page and the desktop app differ in
//! how sessions persist, how links open and which extras exist (Cloud Drive,
//! editing in a desktop app, app updates).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tma_client::Client;
use tma_core::api::{FileItem, User};

use crate::app::App;
use crate::tasks::Tasks;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Web,
    Desktop,
}

/// How the app in use gets a newer release of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateMode {
    /// Nothing to install here: the web app is the server's own build.
    None,
    /// The app downloads and installs new releases by itself.
    Automatic,
    /// New releases are downloaded by hand from this page.
    Manual(String),
}

/// A remembered sign-in on desktop: the server and its session cookie.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedSession {
    pub server: String,
    pub token: Option<String>,
}

pub trait Host {
    fn kind(&self) -> HostKind;

    /// This app's version, shown in Settings > Updates.
    fn app_version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    /// How this app gets a newer release, for Settings > Updates.
    fn update_mode(&self) -> UpdateMode {
        UpdateMode::None
    }

    /// Look for a newer release of the app now (Check now in Settings > Updates).
    fn check_for_update(&mut self, _client: &Client, _tasks: &Tasks) {}

    /// The last server and session (desktop only).
    fn saved_session(&self) -> Option<SavedSession> {
        None
    }

    fn save_session(&mut self, _session: Option<&SavedSession>) {}

    fn open_url(&self, url: &str);

    /// After sign-in: start the extras (Cloud Drive, presence, update checks).
    fn signed_in(&mut self, _client: &Client, _user: &User, _tasks: &Tasks) {}

    fn signed_out(&mut self) {}

    /// The extra Settings section's title, when the host has one.
    fn settings_title(&self) -> Option<&'static str> {
        None
    }

    fn settings_ui(&mut self, _ui: &mut egui::Ui, _client: &Client, _tasks: &Tasks) {}

    /// Open a file in its desktop app and upload saves back; `false` when unavailable.
    fn edit_in_app(&mut self, _client: &Client, _file: &FileItem, _tasks: &Tasks) -> bool {
        false
    }

    /// Copy or Cut in TMA Cloud: mirror it on the system clipboard for other apps
    /// (desktop only). `true` when the host also told the user.
    fn clipboard_copy(&mut self, _client: &Client, _items: &[FileItem], _cut: bool, _tasks: &Tasks) -> bool {
        false
    }

    /// Whether another app put files on the system clipboard (cheap; asked every frame).
    fn clipboard_has_files(&self) -> bool {
        false
    }

    /// The files another app put on the system clipboard (Explorer's Copy), as local paths.
    fn clipboard_files(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    /// Clipboard content that exists only in memory (a copied image, an Outlook
    /// attachment), ready to upload; asked when there are no paths.
    fn clipboard_contents(&self) -> Result<Vec<tma_client::UploadFile>, String> {
        Ok(Vec::new())
    }

    /// Changes whenever any app writes the system clipboard, so Paste can tell which copy is newer.
    fn clipboard_sequence(&self) -> u64 {
        0
    }

    /// A small status element in the header (the Cloud Drive light).
    fn header_status(&mut self, _ui: &mut egui::Ui) {}

    /// Whether the system asks apps to keep movement down (its accessibility settings).
    fn prefers_less_motion(&self) -> bool {
        false
    }

    /// Called every frame, for hosts that poll background state.
    fn tick(&mut self, _ctx: &egui::Context, _tasks: &Tasks) {}
}

/// What a heartbeat refused as signed out does: the session ended elsewhere (a password change,
/// sign out everywhere, a demo seeded afresh), so show sign-in now, not on the next click. `stop`
/// is the heartbeat's own flag, so a sign-out that already happened isn't repeated.
pub fn session_ended(stop: Arc<AtomicBool>) -> impl FnOnce(&mut App) + Send + 'static {
    move |app| {
        if !stop.load(Ordering::Relaxed) {
            app.sign_out();
            app.toasts.info("Your session ended. Sign in again.");
        }
    }
}

/// Active Sessions shows a tab as online while its last heartbeat is under three minutes old.
const PRESENCE_EVERY: std::time::Duration = std::time::Duration::from_secs(120);

/// The web page: the browser keeps the session cookie and opens links.
#[derive(Default)]
pub struct WebHost {
    presence_stop: Option<Arc<AtomicBool>>,
    page: Option<crate::presence::PageWatch>,
}

impl Host for WebHost {
    fn kind(&self) -> HostKind {
        HostKind::Web
    }

    fn open_url(&self, url: &str) {
        crate::platform::open_url(url);
    }

    fn prefers_less_motion(&self) -> bool {
        crate::platform::prefers_less_motion()
    }

    fn signed_in(&mut self, client: &Client, _user: &User, tasks: &Tasks) {
        self.signed_out();
        let stop = Arc::new(AtomicBool::new(false));
        self.presence_stop = Some(stop.clone());
        self.page = Some(crate::presence::PageWatch::start(client));
        let (client, tx, ctx) = (client.clone(), tasks.sender(), tasks.ctx().clone());
        tma_client::rt::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                match client.session_heartbeat().await {
                    Err(err) if err.is_unauthorized() => {
                        let _ = tx.send(Box::new(session_ended(stop)));
                        ctx.request_repaint();
                        return;
                    }
                    Err(err) => log::debug!("Session heartbeat failed: {err}"),
                    Ok(()) => {}
                }
                tma_client::rt::sleep(PRESENCE_EVERY).await;
            }
        });
    }

    fn signed_out(&mut self) {
        self.page = None;
        if let Some(stop) = self.presence_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }
}
