//! An app running without a window: frames on demand, input by what is on screen.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::epaint::{ClippedShape, Shape};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};
use tma_client::Client;
use tma_core::api::FileItem;
use tma_ui::{App, Host, HostKind, Prefs, SavedSession, Tasks};

use crate::server::Server;

/// What the app asked of the computer it runs on.
#[derive(Default)]
pub struct Computer {
    pub opened_urls: Vec<String>,
    pub edited: Vec<String>,
    pub saved: Option<SavedSession>,
    /// Files another app copied, and how often the clipboard was written.
    pub clipboard: (Vec<PathBuf>, u64),
    /// Why what another app copied cannot be read.
    pub unreadable: Option<String>,
}

#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

struct TestHost {
    kind: HostKind,
    computer: Arc<Mutex<Computer>>,
}

impl Host for TestHost {
    fn kind(&self) -> HostKind {
        self.kind
    }

    fn open_url(&self, url: &str) {
        self.computer.lock().unwrap().opened_urls.push(url.to_string());
    }

    fn saved_session(&self) -> Option<SavedSession> {
        self.computer.lock().unwrap().saved.clone()
    }

    fn save_session(&mut self, session: Option<&SavedSession>) {
        self.computer.lock().unwrap().saved = session.cloned();
    }

    fn settings_title(&self) -> Option<&'static str> {
        (self.kind == HostKind::Desktop).then_some("Desktop app")
    }

    fn edit_in_app(&mut self, _client: &Client, file: &FileItem, _tasks: &Tasks) -> bool {
        self.computer.lock().unwrap().edited.push(file.name.clone());
        self.kind == HostKind::Desktop
    }

    fn clipboard_has_files(&self) -> bool {
        let computer = self.computer.lock().unwrap();
        !computer.clipboard.0.is_empty() || computer.unreadable.is_some()
    }

    fn clipboard_files(&self) -> Vec<PathBuf> {
        self.computer.lock().unwrap().clipboard.0.clone()
    }

    fn clipboard_contents(&self) -> Result<Vec<tma_client::UploadFile>, String> {
        self.computer.lock().unwrap().unreadable.clone().map_or(Ok(Vec::new()), Err)
    }

    fn clipboard_sequence(&self) -> u64 {
        self.computer.lock().unwrap().clipboard.1
    }
}

pub struct Window {
    pub app: App,
    pub computer: Arc<Mutex<Computer>>,
    ctx: egui::Context,
    time: f64,
    texts: Vec<(String, Rect)>,
    shapes: Vec<ClippedShape>,
    size: egui::Vec2,
    /// What a screen reader is told each control is called.
    names: HashMap<u64, String>,
    /// Whether files from another app are held over the window.
    pub files_over: bool,
    /// Files dropped on the window in the next frame.
    dropped: Vec<egui::DroppedFileHandle>,
}

fn collect(shape: &Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
    match shape {
        Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, clip, out)),
        Shape::Text(text) => {
            let rect = text.visual_bounding_rect();
            if clip.intersects(rect) {
                out.push((text.galley.text().to_string(), rect));
            }
        }
        _ => {}
    }
}

impl Window {
    /// The app as it starts, with what an earlier run saved.
    pub fn start(kind: HostKind, saved: Option<SavedSession>) -> Self {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let computer = Arc::new(Mutex::new(Computer { saved, ..Computer::default() }));
        let host = TestHost { kind, computer: computer.clone() };
        let app = App::new(&ctx, Box::new(host), Prefs::default(), None);
        let mut window = Self {
            app,
            computer,
            ctx,
            time: 0.0,
            texts: Vec::new(),
            shapes: Vec::new(),
            size: egui::vec2(1280.0, 800.0),
            names: HashMap::new(),
            files_over: false,
            dropped: Vec::new(),
        };
        window.frames(3);
        window
    }

    /// The app already signed in to `server`, showing My Files.
    pub fn signed_in(kind: HostKind, server: &Server) -> Self {
        let mut window = Self::start(kind, None);
        window.enter(server);
        window
    }

    fn enter(&mut self, server: &Server) {
        let client = Client::new(&server.base).unwrap();
        client.restore_session("signed-in");
        let user = server.state().user.clone();
        self.app.enter(client, user);
        self.see("Budget.xlsx");
    }

    /// The app closed and started again, with what eframe keeps of egui's memory.
    pub fn restart(&mut self, server: &Server) {
        let host = TestHost { kind: self.app.host.kind(), computer: self.computer.clone() };
        self.app = App::new(&self.ctx, Box::new(host), Prefs::default(), None);
        self.enter(server);
    }

    fn frame(&mut self, mut events: Vec<Event>, modifiers: Modifiers) {
        self.time += 0.05;
        events.insert(0, Event::ModifiersChanged(modifiers));
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            dropped_files: std::mem::take(&mut self.dropped),
            hovered_files: if self.files_over { vec![egui::HoveredFile::default()] } else { Vec::new() },
            ..egui::RawInput::default()
        };
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(input, |ui| app.ui(ui));
        self.texts.clear();
        self.shapes = std::mem::take(&mut output.shapes);
        for clipped in &self.shapes {
            collect(&clipped.shape, clipped.clip_rect, &mut self.texts);
        }
        if let Some(update) = output.platform_output.accesskit_update.take() {
            let named = update.nodes.iter().filter_map(|(id, node)| Some((id.0, node.label()?.to_string())));
            self.names = named.collect();
        }
        output.drop_without_applying_deltas();
    }

    /// The window at another size, such as a phone's.
    pub fn resize(&mut self, width: f32, height: f32) {
        self.size = egui::vec2(width, height);
        self.frames(8);
    }

    pub fn context(&self) -> &egui::Context {
        &self.ctx
    }

    pub fn name(&self, id: egui::Id) -> String {
        self.names.get(&id.value()).cloned().unwrap_or_default()
    }

    pub fn shapes(&self) -> &[ClippedShape] {
        &self.shapes
    }

    /// Lines that run past the right edge of what they are drawn in.
    pub fn cut_off(&self) -> Vec<String> {
        let texts = self.shapes.iter().filter_map(|c| match &c.shape {
            Shape::Text(text) if text.visual_bounding_rect().right() > c.clip_rect.right() => Some(text.galley.text()),
            _ => None,
        });
        texts.map(String::from).collect()
    }

    /// Where controls that are switched off are.
    pub fn disabled(&self) -> Vec<Rect> {
        self.ctx.viewport(|v| {
            let all = v.prev_pass.widgets.layers().flat_map(|(_, list)| list.iter());
            all.filter(|w| !w.enabled).map(|w| w.rect).collect()
        })
    }

    /// Everything drawn over `area` in the last frame.
    pub fn drawn(&self, area: Rect) -> Vec<Shape> {
        let near = |c: &&ClippedShape| c.shape.visual_bounding_rect().intersect(c.clip_rect).intersects(area);
        self.shapes.iter().filter(near).map(|c| c.shape.clone()).collect()
    }

    /// Move the pointer to `at` and leave it there until any fade is over.
    pub fn point(&mut self, at: Pos2) {
        self.frame(vec![Event::PointerMoved(at)], Modifiers::NONE);
        self.frames(6);
    }

    /// Turn the wheel over the pointer until what it scrolls has come to rest.
    pub fn scroll(&mut self, points: f32) {
        let delta = Vec2::new(0.0, points);
        let (unit, phase, modifiers) = (egui::MouseWheelUnit::Point, egui::TouchPhase::Move, Modifiers::NONE);
        let source = egui::MouseWheelSource::Wheel;
        self.frame(vec![Event::MouseWheel { unit, delta, phase, modifiers, source }], modifiers);
        self.frames(60);
    }

    /// Hold the main button down (or let it go) at `at`.
    pub fn hold(&mut self, at: Pos2, pressed: bool) {
        let modifiers = Modifiers::NONE;
        self.frame(
            vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers }],
            modifiers,
        );
        self.frames(6);
    }

    pub fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.frame(Vec::new(), Modifiers::NONE);
        }
    }

    pub fn place(&self, text: &str) -> Pos2 {
        self.find(text).unwrap().center()
    }

    fn find(&self, text: &str) -> Option<Rect> {
        // What is drawn last is on top, so a dialog's button wins over one behind it.
        let exact = self.texts.iter().rev().find(|(t, _)| t == text);
        exact.or_else(|| self.texts.iter().rev().find(|(t, _)| t.ends_with(text))).map(|(_, rect)| *rect)
    }

    /// Whether `text` is on screen now, as part of any line.
    pub fn shows(&self, text: &str) -> bool {
        self.texts.iter().any(|(t, _)| t.contains(text))
    }

    /// Whether `text` is a whole line on screen, apart from an icon before it.
    pub fn shows_line(&self, text: &str) -> bool {
        self.texts.iter().any(|(t, _)| t == text || t.rsplit("  ").next() == Some(text))
    }

    /// Run frames until `check` holds; requests are answered in the background meanwhile.
    pub fn until(&mut self, what: &str, check: impl Fn(&Self) -> bool) {
        // By the clock: on a busy computer an answer takes longer than any number of frames.
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            if check(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
            self.frames(1);
        }
        let texts: Vec<&str> = self.texts.iter().map(|(t, _)| t.as_str()).collect();
        panic!("never happened: {what}. On screen: {texts:?}");
    }

    pub fn see(&mut self, text: &str) {
        self.until(&format!("showing {text:?}"), |w| w.shows(text));
    }

    pub fn see_gone(&mut self, text: &str) {
        self.until(&format!("{text:?} going away"), |w| !w.shows(text));
    }

    /// Wait for what the page or dialog said it is loading.
    pub fn loaded(&mut self) {
        self.until("the answers", |w| !w.shows("Loading") && !w.shows("Scanning"));
    }

    fn press(&mut self, at: Pos2, button: PointerButton, modifiers: Modifiers) {
        self.frame(vec![Event::PointerMoved(at)], modifiers);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton { pos: at, button, pressed, modifiers }], modifiers);
        }
    }

    /// Where `text` is once it stops moving: a dialog centres itself a frame after it changes size.
    fn settled(&mut self, text: &str) -> Rect {
        self.see(text);
        for _ in 0..60 {
            let before = self.find(text);
            self.frames(1);
            if let (Some(rect), true) = (before, before == self.find(text)) {
                return rect;
            }
        }
        panic!("{text:?} keeps moving, or is only part of a line");
    }

    fn click_with(&mut self, text: &str, button: PointerButton, modifiers: Modifiers) {
        let at = self.settled(text).center();
        self.press(at, button, modifiers);
        self.frames(8);
    }

    pub fn click(&mut self, text: &str) {
        self.click_with(text, PointerButton::Primary, Modifiers::NONE);
    }

    pub fn right_click(&mut self, text: &str) {
        self.click_with(text, PointerButton::Secondary, Modifiers::NONE);
    }

    /// The menu of the listing's empty space.
    pub fn right_click_beside_files(&mut self) {
        let at = Pos2::new(self.size.x * 0.4, self.size.y - 150.0);
        self.press(at, PointerButton::Secondary, Modifiers::NONE);
        self.frames(8);
    }

    /// Drag what is at `from` onto `to` and let it go there.
    pub fn drag(&mut self, from: &str, to: &str) {
        let (from, to) = (self.settled(from).center(), self.settled(to).center());
        self.point(from);
        self.frame(
            vec![Event::PointerButton {
                pos: from,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }],
            Modifiers::NONE,
        );
        for step in 1..=4 {
            self.frame(vec![Event::PointerMoved(from + (to - from) * step as f32 / 4.0)], Modifiers::NONE);
        }
        self.frames(2);
        self.hold(to, false);
    }

    /// Every line on screen and where it is, in the order they are drawn.
    pub fn lines(&self) -> &[(String, Rect)] {
        &self.texts
    }

    /// Where the lines reading `text` are, in the order they are drawn.
    pub fn places(&self, text: &str) -> Vec<Rect> {
        self.texts.iter().filter(|(t, _)| t == text).map(|(_, rect)| *rect).collect()
    }

    pub fn double_click(&mut self, text: &str) {
        let at = self.settled(text).center();
        self.press(at, PointerButton::Primary, Modifiers::NONE);
        self.press(at, PointerButton::Primary, Modifiers::NONE);
        self.frames(8);
    }

    pub fn key(&mut self, modifiers: Modifiers, key: Key) {
        self.tap(modifiers, key);
        self.frames(8);
    }

    /// Press `key` and look no further, so what it sets going is still on its way.
    pub fn tap(&mut self, modifiers: Modifiers, key: Key) {
        for pressed in [true, false] {
            let event = Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            self.frame(vec![event], modifiers);
        }
    }

    /// Hold `key` down for a while: the system repeats it.
    pub fn hold_key(&mut self, key: Key) {
        let event =
            |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        for _ in 0..30 {
            self.frame(vec![event(true)], Modifiers::NONE);
        }
        self.frame(vec![event(false)], Modifiers::NONE);
    }

    pub fn drop_files(&mut self, paths: &[PathBuf]) {
        self.dropped = paths.iter().map(|p| Arc::new(Dropped(p.clone())) as egui::DroppedFileHandle).collect();
        self.frames(1);
    }

    pub fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.to_string())], Modifiers::NONE);
        self.frames(2);
    }

    /// Type into the field under the label `label`, replacing what it holds.
    pub fn fill(&mut self, label: &str, text: &str) {
        let at = self.settled(label).left_bottom() + egui::vec2(40.0, 26.0);
        self.press(at, PointerButton::Primary, Modifiers::NONE);
        self.key(Modifiers::COMMAND, Key::A);
        self.type_text(text);
    }
}
