//! Where the window was: its normal size and position, and whether it was
//! maximized, kept apart. eframe's own memory saves the maximized size as the
//! normal one, so Restore after a restart came back nearly full screen.

use serde::{Deserialize, Serialize};

const FILE: &str = "window.json";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    /// The normal (not maximized) inner size and outer position, in points.
    pub size: [f32; 2],
    pub position: Option<[f32; 2]>,
    /// What a point of `position` was then, in the units of `Screen`. Versions before 4.0.8 did not save it.
    #[serde(default)]
    pub scale: Option<f32>,
    pub maximized: bool,
}

impl Default for Placement {
    fn default() -> Self {
        Self { size: [1280.0, 820.0], position: None, scale: None, maximized: false }
    }
}

impl Placement {
    /// Build the window at its normal size and place. `maximize` follows once it is on its
    /// screen; only Wayland, where nothing can be placed, takes it here already.
    pub fn apply(&self, builder: egui::ViewportBuilder) -> egui::ViewportBuilder {
        let mut builder =
            builder.with_inner_size(self.size).with_maximized(self.maximized && cfg!(target_os = "linux"));
        if let Some(position) = self.position {
            builder = builder.with_position(position);
        }
        builder
    }

    /// Follow the window: while it is a normal window its size and position are the
    /// ones to restore; while maximized or minimized only the flag changes. `scale` as saved.
    /// Until it is open it may still be where the system made it, and not maximized yet.
    pub fn observe(&mut self, step: Step, info: &egui::ViewportInfo, scale: f32) {
        if step != Step::Done || info.minimized == Some(true) {
            return;
        }
        let maximized = info.maximized == Some(true) || info.fullscreen == Some(true);
        self.maximized = maximized;
        if maximized {
            if let Some(filled) = info.outer_rect {
                self.follow(filled, scale);
            }
            return;
        }
        if let Some(inner) = info.inner_rect.filter(|r| r.width() >= 200.0 && r.height() >= 150.0) {
            self.size = [inner.width(), inner.height()];
        }
        if let Some(outer) = info.outer_rect {
            self.position = Some([outer.min.x, outer.min.y]);
            self.scale = Some(scale);
        }
    }

    /// Maximized on another screen (Win+Shift+Arrow), the window opens there next time: the place
    /// to restore moves to the middle of `filled`, unless it is there already.
    fn follow(&mut self, filled: egui::Rect, scale: f32) {
        let size = egui::Vec2::from(self.size);
        if let Some(position) = self.position {
            // Compared in the units of the screens, as each place has its own scale.
            let old = self.scale.unwrap_or(scale);
            let middle = (egui::Vec2::from(position) + size / 2.0) * old;
            if (filled * scale).contains(middle.to_pos2()) {
                return;
            }
        }
        let corner = (filled.center() - size / 2.0).max(filled.min);
        (self.position, self.scale) = (Some(corner.into()), Some(scale));
    }

    /// Where the saved place is now, and the screen most of it is on; none when nobody could get
    /// hold of the window there. A window hanging over two screens belongs to the one of its own
    /// scale. Without a saved scale, the place is tried in the points of each screen.
    pub fn place(&self, screens: &[Screen]) -> Option<(egui::Pos2, Screen)> {
        let position = egui::Vec2::from(self.position?);
        let areas: Vec<egui::Rect> = screens.iter().map(|s| s.area).collect();
        let tried = screens.iter().filter_map(|screen| {
            let corner = (position * self.scale.unwrap_or(screen.scale)).round().to_pos2();
            let window = egui::Rect::from_min_size(corner, egui::Vec2::from(self.size) * screen.scale);
            let seen = window.intersect(screen.area);
            let share = if seen.is_positive() { seen.area() / window.area() } else { 0.0 };
            let own = self.scale.is_some_and(|scale| (scale - screen.scale).abs() < 0.01);
            (share > 0.0 && reachable(window, &areas, screen.scale)).then_some((own, share, corner, *screen))
        });
        let best = tried.max_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))?;
        Some((best.2, best.3))
    }

    /// A saved placement, or none if it is missing or unreadable. Its position may be on a
    /// screen that is gone, which only shows once the screens are known (see `place`).
    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(path()?).ok()?;
        let mut placement: Self = serde_json::from_str(&text).ok()?;
        placement.size = [placement.size[0].clamp(880.0, 8192.0), placement.size[1].clamp(560.0, 8192.0)];
        placement.scale = placement.scale.filter(|s| (0.25..=16.0).contains(s));
        Some(placement)
    }

    pub fn save(&self) {
        let Some(path) = path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

/// The height of a title bar, and how much of its width must show to drag the window by, in points.
const TITLE_BAR: f32 = 32.0;
const HOLD: f32 = 100.0;

/// Whether enough of the title bar of the window at `outer` lies on one of `screens` to
/// move the window by. All of them in the units the system lays its screens out in, which
/// are `scale` to the point. A system that names no screens is trusted.
pub fn reachable(outer: egui::Rect, screens: &[egui::Rect], scale: f32) -> bool {
    let bar = egui::Rect::from_min_size(outer.min, egui::vec2(outer.width(), TITLE_BAR * scale));
    let enough = egui::vec2(HOLD, TITLE_BAR / 2.0) * scale;
    let shows = |screen: &egui::Rect| {
        let seen = bar.intersect(*screen).size();
        seen.x >= enough.x && seen.y >= enough.y
    };
    screens.is_empty() || screens.iter().any(shows)
}

/// A monitor in the units the system lays its screens out in, `scale` of them to the point:
/// pixels on Windows and X11, whatever each screen's scale is, and the system's own points on macOS.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    pub area: egui::Rect,
    pub scale: f32,
}

impl Screen {
    pub fn points(&self) -> egui::Vec2 {
        self.area.size() / self.scale
    }

    /// Where a place on this screen is among all of them.
    pub fn at(&self, place: egui::Pos2) -> egui::Pos2 {
        self.area.min + place.to_vec2() * self.scale
    }
}

/// How many pixels a unit of the screens' layout is on a screen of `scale`.
fn pixels_per_unit(scale: f64) -> f32 {
    if cfg!(target_os = "macos") { scale as f32 } else { 1.0 }
}

/// What a point is now in the units of `Screen`, for `Placement::observe`.
pub fn units_per_point(ctx: &egui::Context) -> f32 {
    ctx.pixels_per_point() / pixels_per_unit(ctx.native_pixels_per_point().unwrap_or(1.0).into())
}

/// The connected screens.
#[derive(Debug, Default)]
pub struct Screens {
    pub all: Vec<Screen>,
    /// The one the window is on.
    pub current: Option<Screen>,
    pub main: Option<Screen>,
}

pub fn screens(frame: &eframe::Frame, zoom: f32) -> Screens {
    let mut screens = Screens::default();
    let Some(window) = frame.winit_window() else { return screens };
    let (current, main) = (window.current_monitor(), window.primary_monitor());
    for monitor in window.available_monitors() {
        let (at, size, scale) = (monitor.position(), monitor.size(), monitor.scale_factor());
        let unit = pixels_per_unit(scale);
        let size = egui::vec2(size.width as f32, size.height as f32);
        let area = egui::Rect::from_min_size(egui::pos2(at.x as f32, at.y as f32), size) / unit;
        let screen = Screen { area, scale: zoom * scale as f32 / unit };
        screens.all.push(screen);
        if current.as_ref() == Some(&monitor) {
            screens.current = Some(screen);
        }
        if main.as_ref() == Some(&monitor) {
            screens.main = Some(screen);
        }
    }
    // Under X11 no monitor need be the main one.
    screens.main = screens.main.or(screens.all.first().copied());
    screens
}

/// Put the window's corner at `corner`, in the units of `Screen`.
pub fn move_to(frame: &eframe::Frame, corner: egui::Pos2) {
    let Some(window) = frame.winit_window() else { return };
    let Ok(mut at) = window.outer_position() else { return };
    let pixels = corner * pixels_per_unit(window.scale_factor());
    (at.x, at.y) = (pixels.x.round() as i32, pixels.y.round() as i32);
    window.set_outer_position(at);
}

/// `corner`, in the units of `Screen`, in the points a viewport command now takes for this window.
pub fn command_points(frame: &eframe::Frame, zoom: f32, corner: egui::Pos2) -> egui::Pos2 {
    let scale = frame.winit_window().map_or(1.0, |w| w.scale_factor());
    corner * pixels_per_unit(scale) / (zoom * scale as f32)
}

/// Put the opening window at `corner` on `screen`. `Placement::apply` could only give points,
/// which the system read by the scale of the screen the window was created on. Only on Windows
/// is `size` set here: there a window takes its new screen's scale at once.
pub fn put(frame: &eframe::Frame, zoom: f32, screen: &Screen, corner: egui::Pos2, size: egui::Vec2) {
    let Some(window) = frame.winit_window() else { return };
    // First at the screen's own corner, so the window is on it, then its size at that scale.
    // Twice, as one too big for the screen may be on another until it has shrunk.
    let tries = if cfg!(windows) { 2 } else { 0 };
    for _ in 0..tries {
        move_to(frame, screen.area.min);
        let pixels = |points: egui::Vec2| {
            let (wanted, mut size) = (points * zoom * window.scale_factor() as f32, window.inner_size());
            (size.width, size.height) = (wanted.x.round() as u32, wanted.y.round() as u32);
            size
        };
        window.set_min_inner_size(Some(pixels(crate::MIN_SIZE.min(size))));
        let _ = window.request_inner_size(pixels(size));
    }
    move_to(frame, corner);
}

/// Maximize the opening window. Only after `put`: moving a maximized window takes it off its
/// place, and Restore goes back to where it was before.
pub fn maximize(ctx: &egui::Context, frame: &eframe::Frame) {
    // macOS would show it growing, so there it is done now, before the window shows.
    if cfg!(target_os = "macos")
        && let Some(window) = frame.winit_window()
    {
        window.set_maximized(true);
    }
    // Runs once the window shows: an X11 window manager ignores what is asked before.
    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
}

/// Room kept for the taskbar or dock, which the monitor size includes.
const TASKBAR: f32 = 48.0;
/// The share of the screen the window may take when it has to shrink.
const SCREEN_SHARE: f32 = 0.92;

/// A window size and position that fit the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub inner: egui::Vec2,
    pub position: egui::Pos2,
}

/// Where the opening window should go on a monitor of `monitor` points: with no
/// saved place (`first`) it is centred, and a window bigger than the screen
/// (a small or scaled laptop screen) shrinks to fit. None when it already fits.
pub fn fit(monitor: egui::Vec2, inner: egui::Rect, outer: egui::Rect, first: bool) -> Option<Fit> {
    if monitor.x <= 0.0 || monitor.y <= 0.0 {
        return None;
    }
    let frame = (outer.size() - inner.size()).max(egui::Vec2::ZERO);
    let screen = egui::vec2(monitor.x, monitor.y - TASKBAR);
    let too_big = outer.width() > screen.x || outer.height() > screen.y;
    if !first && !too_big {
        return None;
    }
    let size = if too_big { inner.size().min(screen * SCREEN_SHARE - frame) } else { inner.size() };
    let position = ((screen - size - frame) / 2.0).max(egui::Vec2::ZERO).to_pos2();
    Some(Fit { inner: size, position })
}

fn path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join(crate::profile::name()).join(FILE))
}

/// What to do with the window this frame while it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Keep it off the screen (it is still shown, maximized and drawn).
    Cloak,
    Wait,
    /// It has drawn at its final size: put it on the screen.
    Uncloak,
    Done,
}

/// Opening a window that should be maximized shows it at its normal size first
/// (unpainted, so white) and then maximizes it, and the first frames after a
/// resize are empty, and the app shows only a spinner while it checks the saved
/// sign-in. The window stays cloaked until the app has something to show, it is
/// maximized when it should be, and its size has held for a few frames.
#[derive(Debug, Default)]
pub struct Reveal {
    started: Option<f64>,
    stable: u32,
    last: Option<egui::Vec2>,
    done: bool,
}

/// Frames at the final size before showing: the first one after a resize is blank.
const STABLE_FRAMES: u32 = 3;
/// Never hide a window longer than this: a slow server still gets its spinner shown.
const GIVE_UP_AFTER: f64 = 1.5;

impl Reveal {
    pub fn step(&mut self, now: f64, want_maximized: bool, ready: bool, info: &egui::ViewportInfo) -> Step {
        if self.done {
            return Step::Done;
        }
        let Some(started) = self.started else {
            self.started = Some(now);
            return Step::Cloak;
        };
        let size = info.inner_rect.map(|r| r.size());
        let in_place = ready && (!want_maximized || info.maximized == Some(true));
        self.stable = if in_place && size.is_some() && size == self.last { self.stable + 1 } else { 0 };
        // Only frames drawn while ready count: the first one with the real interface starts over.
        self.last = if in_place { size } else { None };
        if self.stable >= STABLE_FRAMES || now - started > GIVE_UP_AFTER {
            self.done = true;
            return Step::Uncloak;
        }
        Step::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(min: [f32; 2], size: [f32; 2], maximized: bool) -> egui::ViewportInfo {
        let rect = egui::Rect::from_min_size(min.into(), size.into());
        egui::ViewportInfo {
            maximized: Some(maximized),
            minimized: Some(false),
            inner_rect: Some(rect),
            outer_rect: Some(rect),
            ..Default::default()
        }
    }

    #[test]
    fn maximizing_keeps_the_size_to_restore() {
        let mut p = Placement::default();
        p.observe(Step::Done, &info([100.0, 80.0], [1100.0, 700.0], false), 1.0);
        p.observe(Step::Done, &info([0.0, 0.0], [1920.0, 1040.0], true), 1.0);
        assert!(p.maximized);
        assert_eq!(p.size, [1100.0, 700.0]);
        assert_eq!(p.position, Some([100.0, 80.0]));
        p.observe(Step::Done, &info([100.0, 80.0], [1100.0, 700.0], false), 1.0);
        assert!(!p.maximized);
    }

    /// The main screen at 150% and one at 100% to its left, as pixels.
    #[test]
    fn a_window_maximized_on_another_screen_opens_there() {
        let screens = [
            Screen { area: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(3840.0, 2160.0)), scale: 1.5 },
            Screen {
                area: egui::Rect::from_min_size(egui::pos2(-1920.0, 0.0), egui::vec2(1920.0, 1080.0)),
                scale: 1.0,
            },
        ];
        let (on_main, on_left) =
            (info([0.0, 0.0], [2560.0, 1408.0], true), info([-1920.0, 0.0], [1920.0, 1032.0], true));
        let before = Placement { size: [1100.0, 700.0], ..saved([100.0, 80.0], 1.5) };
        let mut p = before;
        p.observe(Step::Done, &on_main, 1.5);
        assert_eq!(p, Placement { maximized: true, ..before }, "still where it was");
        p.observe(Step::Done, &on_left, 1.0);
        assert_eq!(p.size, before.size);
        assert_eq!(p.place(&screens).map(|(_, s)| s), Some(screens[1]));
        // And back, also for a window that had no place yet.
        for mut p in [p, Placement { position: None, ..p }] {
            p.observe(Step::Done, &on_main, 1.5);
            assert_eq!(p.place(&screens).map(|(_, s)| s), Some(screens[0]));
        }
    }

    /// The frames of a start: the first shows the window where the system made it.
    #[test]
    fn opening_changes_nothing_of_the_saved_place() {
        let made = info([300.0, 200.0], [1280.0, 820.0], false);
        let put = info([-700.0, 100.0], [1100.0, 700.0], false);
        let max = info([-1080.0, 0.0], [1080.0, 1870.0], true);
        for maximized in [true, false] {
            let before = Placement { maximized, size: [1100.0, 700.0], ..saved([-700.0, 100.0], 1.0) };
            let (mut p, mut reveal) = (before, Reveal::default());
            let open = if maximized { &max } else { &put };
            for (frame, info) in [&made, &put, open, open, open, open, open, open].into_iter().enumerate() {
                let step = reveal.step(frame as f64 * 0.016, maximized, true, info);
                p.observe(step, info, if frame == 0 { 1.5 } else { 1.0 });
                assert_eq!(p, before, "frame {frame}");
            }
            // Open now, so what the person does with it counts.
            p.observe(Step::Done, &info([40.0, 50.0], [1000.0, 600.0], false), 1.5);
            assert_eq!(p, Placement { size: [1000.0, 600.0], ..saved([60.0, 75.0], 1.5) });
        }
    }

    #[test]
    fn a_maximized_window_appears_once_it_is_maximized_and_drawn() {
        let mut r = Reveal::default();
        let normal = info([100.0, 80.0], [1100.0, 700.0], false);
        let max = info([0.0, 0.0], [1920.0, 1040.0], true);
        assert_eq!(r.step(0.0, true, true, &normal), Step::Cloak);
        // Still at the normal size: however long it holds, it is not ready.
        for i in 1..6 {
            assert_eq!(r.step(i as f64 * 0.016, true, true, &normal), Step::Wait);
        }
        // Maximized but still loading: not yet.
        for i in 6..10 {
            assert_eq!(r.step(i as f64 * 0.016, true, false, &max), Step::Wait);
        }
        // Maximized: the first frame at the new size starts the count.
        let mut t = 0.2;
        let mut steps = Vec::new();
        for _ in 0..5 {
            t += 0.016;
            steps.push(r.step(t, true, true, &max));
        }
        assert_eq!(steps, [Step::Wait, Step::Wait, Step::Wait, Step::Uncloak, Step::Done]);
    }

    #[test]
    fn a_window_that_never_settles_still_appears() {
        let mut r = Reveal::default();
        let normal = info([0.0, 0.0], [800.0, 600.0], false);
        assert_eq!(r.step(0.0, true, false, &normal), Step::Cloak);
        assert_eq!(r.step(1.0, true, false, &normal), Step::Wait);
        assert_eq!(r.step(1.6, true, false, &normal), Step::Uncloak);
    }

    #[test]
    fn a_first_window_fits_the_screen_and_is_centred() {
        let rect = |x: f32, y: f32, w: f32, h: f32| egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
        // 1280 x 820 with a 32-point title bar, opened where Windows cascades it.
        let (inner, outer) = (rect(34.0, 58.0, 1280.0, 820.0), rect(26.0, 26.0, 1296.0, 860.0));
        // A full HD screen holds it: same size, centred above the taskbar.
        let big = fit(egui::vec2(1920.0, 1080.0), inner, outer, true);
        assert_eq!(big, Some(Fit { inner: egui::vec2(1280.0, 820.0), position: egui::pos2(312.0, 86.0) }));
        // A 1366 x 768 laptop at 125% is 1093 x 614 points: it shrinks inside the screen.
        let small = fit(egui::vec2(1092.8, 614.4), inner, outer, true);
        assert!(small.is_some_and(|f| {
            f.position.x >= 0.0
                && f.position.y >= 0.0
                && f.position.x + f.inner.x + 16.0 <= 1092.8
                && f.position.y + f.inner.y + 40.0 <= 614.4 - TASKBAR
        }));
        // A saved place that fits is left alone; one too big for this screen is not.
        assert_eq!(fit(egui::vec2(1920.0, 1080.0), inner, outer, false), None);
        assert!(fit(egui::vec2(1092.8, 614.4), inner, outer, false).is_some());
        assert_eq!(fit(egui::Vec2::ZERO, inner, outer, true), None);
    }

    #[test]
    fn a_window_is_out_of_reach_once_its_screen_is_gone() {
        let rect = |x: f32, y: f32, w: f32, h: f32| egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
        let main = rect(0.0, 0.0, 1920.0, 1080.0);
        let (left, above) = (rect(-1920.0, 0.0, 1920.0, 1080.0), rect(0.0, -1440.0, 2560.0, 1440.0));
        let on_left = rect(-1800.0, 100.0, 1280.0, 850.0);
        let on_above = rect(300.0, -1300.0, 1280.0, 850.0);
        assert!(reachable(on_left, &[main, left], 1.0) && !reachable(on_left, &[main], 1.0));
        assert!(reachable(on_above, &[main, above], 1.0) && !reachable(on_above, &[main], 1.0));
        // Most of a window over the edge still has a title bar to drag; a sliver of one does not.
        assert!(reachable(rect(1780.0, 1000.0, 1280.0, 850.0), &[main], 1.0));
        assert!(!reachable(rect(1880.0, 100.0, 1280.0, 850.0), &[main], 1.0));
        // Only its lower part shows: the title bar is above the screen.
        assert!(!reachable(rect(300.0, -400.0, 1280.0, 850.0), &[main], 1.0));
        // At 200% the same pixels are half as much to hold.
        assert!(!reachable(rect(1780.0, 100.0, 2560.0, 1700.0), &[main], 2.0));
        assert!(reachable(on_left, &[], 1.0));
    }

    /// A window saved at `corner` of a screen of `scale`, as `observe` sees it.
    fn saved(corner: [f32; 2], scale: f32) -> Placement {
        let mut p = Placement::default();
        p.observe(Step::Done, &info(corner.map(|c| c / scale), [1280.0, 820.0], false), scale);
        p
    }

    fn screen(x: f32, y: f32, width: f32, height: f32, scale: f32) -> Screen {
        Screen { area: egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(width, height)), scale }
    }

    #[test]
    fn a_window_comes_back_to_the_same_pixels_on_screens_of_any_scale() {
        let main = screen(0.0, 0.0, 2560.0, 1440.0, 1.5);
        let left = screen(-1080.0, 0.0, 1080.0, 1920.0, 1.0);
        let above = screen(300.0, -2160.0, 3840.0, 2160.0, 2.0);
        let right = screen(2560.0, 0.0, 3840.0, 2160.0, 2.0);
        for (corner, on) in [
            ([101.0, 77.0], main),
            ([-1000.0, 333.0], left),
            ([-8.0, 100.0], main),
            ([700.0, -2001.0], above),
            ([3001.0, 55.0], right),
            // Its left part hangs over the main screen, where at that scale even more of it would be.
            ([1361.0, 100.0], right),
        ] {
            // The file is read back as it was written.
            let text = serde_json::to_string(&saved(corner, on.scale)).unwrap_or_default();
            let read: Option<Placement> = serde_json::from_str(&text).ok();
            let place = read.and_then(|p| p.place(&[left, main, above, right]));
            assert_eq!(place, Some((corner.into(), on)), "{corner:?}");
        }
    }

    #[test]
    fn a_place_nobody_can_reach_is_none() {
        let main = screen(0.0, 0.0, 2560.0, 1440.0, 1.5);
        assert_eq!(saved([-1900.0, 333.0], 1.0).place(&[main]), None, "the left screen is gone");
        assert_eq!(saved([3001.0, 55.0], 2.0).place(&[main]), None, "the right screen is gone");
        assert_eq!(saved([300.0, -1300.0], 1.0).place(&[main]), None, "the one above is gone");
        assert_eq!(Placement::default().place(&[main]), None, "nothing was saved");
        // The scale of the screen was changed since: the place holds as long as it can be reached.
        let place = saved([101.0, 77.0], 1.5).place(&[Screen { scale: 1.0, ..main }]);
        assert_eq!(place.map(|(corner, _)| corner), Some(egui::pos2(101.0, 77.0)));
    }

    /// Versions before 4.0.8 saved points without saying of which screen.
    #[test]
    fn a_place_saved_by_an_older_version_is_found_on_the_screen_it_was_on() {
        let old = |x: f32, y: f32| {
            let text = format!(r#"{{"size":[1090.0,757.0],"position":[{x:?},{y:?}],"maximized":false}}"#);
            serde_json::from_str::<Placement>(&text).unwrap_or_default()
        };
        let main = screen(0.0, 0.0, 2560.0, 1440.0, 1.5);
        let left = screen(-1080.0, 0.0, 1080.0, 1920.0, 1.0);
        let right = screen(2560.0, 0.0, 3840.0, 2160.0, 2.0);
        assert_eq!(old(454.0, 132.0).place(&[left, main]), Some((egui::pos2(681.0, 198.0), main)));
        assert_eq!(old(-900.0, 100.0).place(&[main, left]), Some((egui::pos2(-900.0, 100.0), left)));
        assert_eq!(old(2000.0, 100.0).place(&[main, right]), Some((egui::pos2(4000.0, 200.0), right)));
        assert_eq!(old(2000.0, 100.0).place(&[main]), None);
    }

    /// Under X11 the main screen need not be the one at the origin.
    #[test]
    fn a_centred_window_is_on_its_own_screen() {
        let main = screen(1920.0, 200.0, 3840.0, 2160.0, 2.0);
        assert_eq!(main.points(), egui::vec2(1920.0, 1080.0));
        let window = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 820.0));
        let corner = fit(main.points(), window, window, true).map(|f| main.at(f.position));
        assert_eq!(corner, Some(egui::pos2(1920.0 + 640.0, 200.0 + 212.0)));
    }

    #[test]
    fn minimizing_changes_nothing() {
        let mut p = Placement::default();
        p.observe(Step::Done, &info([10.0, 10.0], [1000.0, 650.0], true), 1.0);
        let before = p;
        p.observe(Step::Done, &egui::ViewportInfo { minimized: Some(true), ..Default::default() }, 1.0);
        assert_eq!(p, before);
    }
}
