//! The desktop host: the session lives in the OS credential store, links open
//! in the default browser, and the app reports presence to the server.

use tma_client::Client;
use tma_core::api::{FileItem, User};
use tma_ui::{Host, HostKind, SavedSession, Tasks};

use crate::closing::Closing;
use crate::drive::{Drive, Status};
use crate::notify_ui::Notifier;
use crate::presence::{self, Presence};

/// What to open for the drive: "Z:\\" on Windows, the mount folder elsewhere.
pub fn drive_root(point: &str) -> String {
    if cfg!(windows) && point.ends_with(':') { format!("{point}\\") } else { point.to_string() }
}

/// A drive letter as is; a folder by its name, since the full path is long.
fn drive_label(point: &str) -> &str {
    std::path::Path::new(point).file_name().and_then(|n| n.to_str()).unwrap_or(point)
}

pub struct DesktopHost {
    pub server: Option<String>,
    pub client_id: String,
    presence: Presence,
    drive: Drive,
}

impl DesktopHost {
    pub fn new(server: Option<String>, client_id: String, closing: &Closing) -> Self {
        Self { server, client_id, presence: closing.presence.clone(), drive: closing.drive.clone() }
    }

    fn entry(server: &str) -> Option<keyring_core::Entry> {
        keyring_core::Entry::new(crate::profile::name(), server).ok()
    }
}

impl Host for DesktopHost {
    fn kind(&self) -> HostKind {
        HostKind::Desktop
    }

    fn saved_session(&self) -> Option<SavedSession> {
        let server = self.server.clone()?;
        // A demo is seeded fresh each run, so its new session wins over one saved last time.
        let token = crate::profile::demo_token()
            .map(String::from)
            .or_else(|| Self::entry(&server).and_then(|e| e.get_password().ok()).filter(|t| !t.is_empty()));
        Some(SavedSession { server, token })
    }

    fn save_session(&mut self, session: Option<&SavedSession>) {
        let Some(session) = session else {
            self.server = None;
            return;
        };
        self.server = Some(session.server.clone());
        let Some(entry) = Self::entry(&session.server) else { return };
        let result = match &session.token {
            // Saved every half minute while signed in; only a renewed token is written.
            Some(token) if entry.get_password().is_ok_and(|saved| saved == *token) => Ok(()),
            Some(token) => entry.set_password(token),
            None => match entry.delete_credential() {
                Err(keyring_core::Error::NoEntry) => Ok(()),
                other => other,
            },
        };
        if let Err(err) = result {
            log::warn!("Cannot update the saved sign-in: {err}");
        }
    }

    fn open_url(&self, url: &str) {
        // Some links come from the server; only a web page may open from one, never a file or program.
        if !url.starts_with("https://") && !url.starts_with("http://") {
            log::warn!("Not a web address: {url}");
            return;
        }
        if let Err(err) = open::that_detached(url) {
            log::warn!("Cannot open {url}: {err}");
        }
    }

    fn signed_in(&mut self, client: &Client, _user: &User, tasks: &Tasks) {
        self.drive.start(client, tasks.ctx().clone());
        let heartbeat = self.presence.start();
        // Stops with the heartbeat at sign-out; the next sign-in starts a new one.
        // The demo copy never updates itself: it would replace the real install.
        if !crate::profile::is_demo() {
            crate::update::watch(client.clone(), Notifier::new(tasks), heartbeat.stop.clone());
        }
        let (client, client_id, notifier) = (client.clone(), self.client_id.clone(), Notifier::new(tasks));
        tma_client::rt::spawn(async move {
            if heartbeat.run(&client, &client_id, presence::EVERY).await {
                notifier.apply(tma_ui::session_ended(heartbeat.stop.clone()));
            }
        });
    }

    fn signed_out(&mut self) {
        self.presence.stop();
        self.drive.stop();
    }

    fn settings_title(&self) -> Option<&'static str> {
        Some("Desktop app")
    }

    // Automatic where this copy can replace itself (see update::target), by hand elsewhere.
    fn update_mode(&self) -> tma_ui::UpdateMode {
        match crate::update::target() {
            Some(_) => tma_ui::UpdateMode::Automatic,
            None => tma_ui::UpdateMode::Manual(crate::update::releases_url()),
        }
    }

    fn check_for_update(&mut self, client: &Client, tasks: &Tasks) {
        crate::update::check_now(client.clone(), Notifier::new(tasks));
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui, client: &Client, _tasks: &Tasks) {
        use tma_ui::widgets;
        widgets::heading(
            ui,
            tma_ui::icons::ph::DESKTOP,
            "Desktop app",
            "Settings for the desktop app on this computer",
        );
        widgets::section(ui, "This computer", "", |ui| {
            tma_ui::widgets::setting_row(ui, "Server", "", |ui| {
                ui.label(client.base_url());
            });
            tma_ui::widgets::setting_row(ui, "Version", "", |ui| {
                ui.label(format!("v{}", env!("CARGO_PKG_VERSION")));
            });
        });
        let note = "Your files in File Explorer and in every app's Open and Save dialogs";
        widgets::section(ui, "Cloud Drive", note, |ui| {
            let status = self.drive.status();
            let mut restart = false;
            tma_ui::widgets::setting_row(ui, "Status", "", |ui| match &status {
                Status::Mounted(point) => {
                    if tma_ui::widgets::secondary(ui, "Open").clicked() {
                        let _ = open::that_detached(drive_root(point));
                    }
                    ui.label(format!("Connected at {point}"));
                }
                Status::Starting => {
                    ui.spinner();
                }
                Status::Off => {
                    ui.label("Off");
                }
                Status::Failed(err) | Status::Unavailable(err) => {
                    if matches!(status, Status::Failed(_)) && tma_ui::widgets::secondary(ui, "Try again").clicked() {
                        restart = true;
                    }
                    ui.label(err);
                }
            });
            if let (Status::Mounted(_), Some(save_only)) = (&status, self.drive.save_only()) {
                let (mode, note) = if save_only {
                    (
                        "Save-only",
                        "Other apps can browse the drive and save into it, but not open or copy files from it. Set by your administrator.",
                    )
                } else {
                    ("Full access", "Other apps can open and copy files from the drive. Set by your administrator.")
                };
                tma_ui::widgets::setting_row(ui, "Access mode", note, |ui| {
                    ui.label(mode);
                });
            }
            if restart {
                self.drive.start(client, ui.ctx().clone());
            }
        });
    }

    #[cfg(windows)]
    fn prefers_less_motion(&self) -> bool {
        crate::app_windows::animations_off()
    }

    fn header_status(&mut self, ui: &mut egui::Ui) {
        if let Status::Mounted(point) = self.drive.status() {
            let t = tma_ui::widgets::tokens(ui);
            let text = egui::RichText::new(format!("{}  {}", tma_ui::icons::ph::HARD_DRIVES, drive_label(&point)))
                .size(12.0)
                .color(t.positive_text);
            if ui
                .add(tma_ui::widgets::Button::quiet(text))
                .on_hover_text("Cloud Drive is connected. Select to open it.")
                .clicked()
            {
                let _ = open::that_detached(drive_root(&point));
            }
        }
    }

    fn edit_in_app(&mut self, client: &Client, file: &FileItem, tasks: &Tasks) -> bool {
        crate::edit::open(self.drive.paths(), client.clone(), file.clone(), Notifier::new(tasks));
        true
    }

    fn clipboard_copy(&mut self, client: &Client, items: &[FileItem], cut: bool, tasks: &Tasks) -> bool {
        crate::clipboard::copied(self.drive.paths(), client.clone(), items.to_vec(), cut, Notifier::new(tasks));
        true
    }

    fn clipboard_has_files(&self) -> bool {
        crate::clipboard::has_files()
    }

    fn clipboard_files(&self) -> Vec<std::path::PathBuf> {
        crate::clipboard::files()
    }

    fn clipboard_contents(&self) -> Result<Vec<tma_client::UploadFile>, String> {
        crate::clipboard::contents()
    }

    fn clipboard_sequence(&self) -> u64 {
        crate::clipboard::sequence()
    }
}
