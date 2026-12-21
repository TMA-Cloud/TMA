//! TMA Cloud for the desktop: the shared interface in a native window, with
//! desktop extras (saved sign-in, editing in local apps, file clipboard).
#![windows_subsystem = "windows"]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

// Pure and tested on every system; only the Windows clipboard calls it so far.
#[cfg(windows)]
mod app_windows;
#[cfg_attr(not(windows), expect(dead_code, reason = "only the Windows clipboard calls it so far"))]
mod clip_plan;
mod clipboard;
#[cfg(windows)]
mod clipboard_ole;
#[cfg(windows)]
mod cloak;
mod credentials;
mod cursors;
mod drive;
mod edit;
mod fonts;
mod gpu;
mod host;
mod notify_ui;
mod profile;
mod remote;
mod shortcuts;
#[cfg(windows)]
mod single;
mod update;
mod window;

const PREFS_KEY: &str = "prefs";
const SERVER_KEY: &str = "server";
const CLIENT_ID_KEY: &str = "client-id";
/// The smallest window the interface is laid out for; a smaller screen lowers it.
const MIN_SIZE: egui::Vec2 = egui::vec2(880.0, 560.0);

struct Shell {
    app: tma_ui::App,
    client_id: String,
    keys: shortcuts::ClipboardKeys,
    cursors: cursors::Cursors,
    placement: window::Placement,
    /// Whether the window opens maximized, which the first frames do not show yet.
    opens_maximized: bool,
    reveal: window::Reveal,
    /// Until the monitor is known: whether the window has no saved place (see `window::fit`).
    fit_pending: Option<bool>,
    update: update::overlay::Overlay,
    /// The demo profile's control for agents (see `remote`).
    remote: Option<remote::Remote>,
}

impl eframe::App for Shell {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // The held modifiers are known from the last frame; a Ctrl press always repaints first.
        self.keys.restore(raw_input, ctx.input(|i| i.modifiers), ctx.text_edit_focused());
        if let Some(remote) = &mut self.remote {
            remote.feed(ctx, raw_input);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui);
        self.update.show(ui.ctx());
        let info = ui.ctx().input(|i| i.viewport().clone());
        self.fit_to_screen(ui.ctx(), &info);
        self.reveal_window(ui.ctx(), frame, &info);
        self.placement.observe(&info);
        self.cursors.apply(ui.ctx(), frame, tma_ui::widgets::tokens(ui).dark);
        if let Some(remote) = &mut self.remote {
            remote.ui(ui.ctx());
        }
    }

    fn on_exit(&mut self) {
        // Active Sessions shows this device offline now, not three minutes after its last heartbeat.
        if let Some(client) = self.app.signed_in_client() {
            client.session_offline_before_exit(std::time::Duration::from_secs(2));
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.app.remember_session();
        eframe::set_value(storage, PREFS_KEY, &self.app.prefs);
        eframe::set_value(storage, CLIENT_ID_KEY, &self.client_id);
        self.placement.save();
        if let Some(server) = self.app.server_url() {
            eframe::set_value(storage, SERVER_KEY, &server);
        }
    }
}

impl Shell {
    /// Keep the opening window on its screen: centred the first time, smaller when it does not fit.
    fn fit_to_screen(&mut self, ctx: &egui::Context, info: &egui::ViewportInfo) {
        let Some(first) = self.fit_pending else { return };
        let (Some(monitor), Some(inner), Some(outer)) = (info.monitor_size, info.inner_rect, info.outer_rect) else {
            return;
        };
        self.fit_pending = None;
        let Some(fit) = window::fit(monitor, inner, outer, first) else { return };
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(MIN_SIZE.min(fit.inner)));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(fit.inner));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(fit.position));
    }

    /// Keep the window off the screen until it has drawn at its final size.
    fn reveal_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame, info: &egui::ViewportInfo) {
        let now = ctx.input(|i| i.time);
        match self.reveal.step(now, self.opens_maximized, !self.app.is_loading(), info) {
            window::Step::Done => return,
            window::Step::Cloak => {
                set_cloaked(frame, true);
                // Maximized only now, out of sight (see window::Placement::apply).
                if cfg!(windows) && self.opens_maximized {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                }
            }
            window::Step::Uncloak => set_cloaked(frame, false),
            window::Step::Wait => {}
        }
        ctx.request_repaint();
    }
}

#[cfg(windows)]
fn set_cloaked(frame: &eframe::Frame, cloaked: bool) {
    cloak::set(frame, cloaked);
}

/// Other systems show a window once it has drawn; there is nothing to hide.
#[cfg(not(windows))]
fn set_cloaked(_frame: &eframe::Frame, _cloaked: bool) {}

fn icon() -> Option<egui::IconData> {
    let image = image::load_from_memory(include_bytes!("../../tma-cloud-web/public/tma-192.png")).ok()?.to_rgba8();
    Some(egui::IconData { width: image.width(), height: image.height(), rgba: image.into_raw() })
}

/// Say why the window could not open; a windowed app has no console to print it to.
fn report_start_failure(err: &eframe::Error) {
    let _ = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("TMA Cloud")
        .set_description(format!("TMA Cloud could not open its window: {err}"))
        .show();
}

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,wgpu=warn,naga=warn")).init();
    if std::env::args().nth(1).as_deref() == Some("--forget-drive") {
        drive::forget();
        return Ok(());
    }
    #[cfg(windows)]
    let Some(_single) = single::claim() else { return Ok(()) };
    credentials::init();
    let saved = window::Placement::load();
    let placement = saved.unwrap_or_default();
    let mut viewport = placement.apply(
        egui::ViewportBuilder::default()
            .with_title(profile::name())
            .with_min_inner_size(MIN_SIZE)
            .with_app_id(if profile::is_demo() { "tma-cloud-demo" } else { "tma-cloud" }),
    );
    if let Some(icon) = icon() {
        viewport = viewport.with_icon(icon);
    }
    let options =
        eframe::NativeOptions { viewport, persist_window: false, wgpu_options: gpu::options(), ..Default::default() };
    let result = eframe::run_native(
        profile::name(),
        options,
        Box::new(move |cc| {
            let storage = cc.storage;
            let prefs = storage.and_then(|s| eframe::get_value::<tma_ui::Prefs>(s, PREFS_KEY)).unwrap_or_default();
            let server = profile::demo_server()
                .map(String::from)
                .or_else(|| storage.and_then(|s| eframe::get_value::<String>(s, SERVER_KEY)));
            let client_id = storage
                .and_then(|s| eframe::get_value::<String>(s, CLIENT_ID_KEY))
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            // Locks taken from this computer keep the same person on another one out too.
            tma_client::set_device_id(&client_id);
            let host = host::DesktopHost::new(server, client_id.clone());
            let app = tma_ui::App::new(&cc.egui_ctx, Box::new(host), prefs, fonts::system_ui_font());
            Ok(Box::new(Shell {
                app,
                client_id,
                keys: shortcuts::ClipboardKeys::default(),
                cursors: cursors::Cursors::default(),
                placement,
                opens_maximized: placement.maximized,
                reveal: window::Reveal::default(),
                fit_pending: (!placement.maximized).then_some(saved.is_none()),
                update: update::overlay::Overlay::default(),
                remote: profile::demo_control()
                    .and_then(|(address, token)| remote::Remote::start(&cc.egui_ctx, &address, token)),
            }))
        }),
    );
    if let Err(err) = &result {
        report_start_failure(err);
    }
    // An update that closed the app starts its new version only now, once nothing of this copy runs.
    update::finish();
    result
}
