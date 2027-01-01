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
mod closing;
mod credentials;
mod cursors;
mod drive;
mod edit;
mod fonts;
mod gpu;
mod host;
mod notify_ui;
mod presence;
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
    /// Until the window is put on its screen: whether it had no saved place.
    fit_pending: Option<bool>,
    closing: closing::Closing,
    /// Takes the window off the screen.
    hide: Option<Box<dyn FnOnce()>>,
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
        self.fit_to_screen(ui.ctx(), frame, &info);
        let step = self.reveal_window(ui.ctx(), frame, &info);
        self.placement.observe(step, &info, window::units_per_point(ui.ctx()));
        self.cursors.apply(ui.ctx(), frame, tma_ui::widgets::tokens(ui).dark);
        if let Some(remote) = &mut self.remote {
            remote.ui(ui.ctx());
        }
    }

    /// Every way the app ends by itself comes through here: the window closed, Quit, an update.
    fn on_exit(&mut self) {
        // An installer opens the new version by itself, so then no other start has to wait for this copy.
        let marker = if update::app_closes() { None } else { closing::marker() };
        self.closing.begin(self.app.signed_in_client(), marker);
        // `main` does the rest once the window is gone; macOS may end the process before that.
        if cfg!(target_os = "macos") {
            if let Some(hide) = self.hide.take() {
                hide();
            }
            self.closing.finish();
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
    /// Put the opening window where it was, and keep it on a screen: centred the first time or
    /// when its saved place is out of reach, smaller when it does not fit.
    fn fit_to_screen(&mut self, ctx: &egui::Context, frame: &eframe::Frame, info: &egui::ViewportInfo) {
        let Some(first) = self.fit_pending else { return };
        let (Some(inner), Some(outer)) = (info.inner_rect, info.outer_rect) else { return };
        let zoom = ctx.zoom_factor();
        let screens = window::screens(frame, zoom);
        let place = self.placement.place(&screens.all);
        let lost = self.placement.position.is_some() && place.is_none();
        let on = if lost { screens.main } else { place.map(|(_, screen)| screen).or(screens.current) };
        let Some(screen) = on else { return };
        self.fit_pending = None;
        // It is maximized only after this (see reveal_window), so its place is where Restore will put it.
        let stays = self.opens_maximized && !lost;
        let Some(fit) = window::fit(screen.points(), inner, outer, first || lost).filter(|_| !stays) else {
            if let Some((corner, _)) = place {
                window::put(frame, zoom, &screen, corner, self.placement.size.into());
            }
            return;
        };
        let corner = screen.at(fit.position);
        window::put(frame, zoom, &screen, corner, fit.inner);
        // Again once the window shows: under X11 the window manager may place a new window itself.
        if !cfg!(windows) {
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(MIN_SIZE.min(fit.inner)));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(fit.inner));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(window::command_points(frame, zoom, corner)));
        }
    }

    /// Keep the window off the screen until it has drawn at its final size.
    fn reveal_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame, info: &egui::ViewportInfo) -> window::Step {
        let now = ctx.input(|i| i.time);
        let step = self.reveal.step(now, self.opens_maximized, !self.app.is_loading(), info);
        match step {
            window::Step::Done => return step,
            window::Step::Cloak => {
                set_cloaked(frame, true);
                if self.opens_maximized {
                    window::maximize(ctx, frame);
                }
            }
            window::Step::Uncloak => set_cloaked(frame, false),
            window::Step::Wait => {}
        }
        ctx.request_repaint();
        step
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
    #[cfg(not(windows))]
    closing::wait_for_others();
    credentials::init();
    let placement = window::Placement::load().unwrap_or_default();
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
    let closing = closing::Closing::default();
    let left = closing.clone();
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
            let host = host::DesktopHost::new(server, client_id.clone(), &closing);
            let app = tma_ui::App::new(&cc.egui_ctx, Box::new(host), prefs, fonts::system_ui_font());
            Ok(Box::new(Shell {
                app,
                client_id,
                keys: shortcuts::ClipboardKeys::default(),
                cursors: cursors::Cursors::default(),
                placement,
                opens_maximized: placement.maximized,
                reveal: window::Reveal::default(),
                fit_pending: Some(placement.position.is_none()),
                closing,
                hide: cc.winit_window().cloned().map(|w| Box::new(move || w.set_visible(false)) as Box<dyn FnOnce()>),
                update: update::overlay::Overlay::default(),
                remote: profile::demo_control()
                    .and_then(|(address, token)| remote::Remote::start(&cc.egui_ctx, &address, token)),
            }))
        }),
    );
    left.finish();
    if let Err(err) = &result {
        report_start_failure(err);
    }
    // An update that closed the app starts its new version only now, once nothing of this copy runs.
    update::finish();
    result
}
