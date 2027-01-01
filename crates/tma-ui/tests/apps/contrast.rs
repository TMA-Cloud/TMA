//! Text and icons are readable where they are drawn, in both themes. The
//! palette's own test cannot see a label painted in the wrong colour.

use std::collections::BTreeSet;

use egui::{Color32, Pos2, Shape};
use tma_ui::{HostKind, theme};

use crate::server::Server;
use crate::window::Window;

struct Written {
    text: String,
    ratio: f32,
    least: f32,
    at: Pos2,
}

/// The colour under `at` once `shape` is drawn over `back`.
fn painted(shape: &Shape, at: Pos2, back: Color32) -> Color32 {
    match shape {
        Shape::Vec(shapes) => shapes.iter().fold(back, |back, s| painted(s, at, back)),
        // A blurred one is a shadow.
        Shape::Rect(r) if r.blur_width == 0.0 && r.rect.contains(at) => back.blend(r.fill),
        Shape::Circle(c) if c.center.distance(at) < c.radius => back.blend(c.fill),
        // A file's page, drawn as one outline.
        Shape::Path(p) if p.closed && p.visual_bounding_rect().contains(at) => back.blend(p.fill),
        _ => back,
    }
}

pub fn texts(shape: &Shape, out: &mut Vec<egui::epaint::TextShape>) {
    match shape {
        Shape::Vec(shapes) => shapes.iter().for_each(|s| texts(s, out)),
        Shape::Text(text) => out.push(text.clone()),
        _ => {}
    }
}

fn written(window: &Window) -> Vec<Written> {
    let shapes = window.shapes();
    let mut out = Vec::new();
    for (index, clipped) in shapes.iter().enumerate() {
        let mut here = Vec::new();
        texts(&clipped.shape, &mut here);
        for text in here {
            let at = text.visual_bounding_rect().center();
            let words = text.galley.text().trim().to_string();
            let Some(section) = text.galley.job.sections.first().filter(|_| !words.is_empty()) else { continue };
            if !clipped.clip_rect.contains(at) || text.opacity_factor < 1.0 {
                continue;
            }
            let below = shapes[..index].iter().filter(|c| c.clip_rect.contains(at));
            let back = below.fold(Color32::BLACK, |back, c| painted(&c.shape, at, back));
            let own = section.format.color;
            let color = if own == Color32::PLACEHOLDER { text.fallback_color } else { own };
            let color = text.override_text_color.unwrap_or(color);
            // WCAG 2.2: 4.5 to 1, or 3 to 1 for large text and for icons, which sit in the private use area.
            let icon = words.chars().all(|c| ('\u{e000}'..'\u{f8ff}').contains(&c));
            let least = if icon || section.format.font_id.size >= 24.0 { 3.0 } else { 4.5 };
            out.push(Written { text: words, ratio: theme::contrast(color, back), least, at });
        }
    }
    out
}

/// Look at the screen in both themes, adding what is hard to read to `found`.
pub fn check(window: &mut Window, screen: &str, found: &mut BTreeSet<String>) {
    let own = window.app.prefs.theme;
    for choice in [theme::ThemeChoice::Light, theme::ThemeChoice::Dark] {
        window.app.prefs.theme = choice;
        window.frames(20);
        let off = window.disabled();
        for w in written(window) {
            // What cannot be used now is exempt.
            if w.ratio < w.least && !off.iter().any(|r| r.contains(w.at)) {
                found
                    .insert(format!("{screen}, {choice:?}: {:?} has contrast {:.1}, not {}", w.text, w.ratio, w.least));
            }
        }
    }
    window.app.prefs.theme = own;
    window.frames(20);
}

/// The browser draws one frame when the system's theme changes, then waits for input.
#[test]
fn a_new_theme_is_complete_in_one_frame() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    for choice in [theme::ThemeChoice::Dark, theme::ThemeChoice::Light, theme::ThemeChoice::Dark] {
        window.app.prefs.theme = choice;
        window.frames(1);
        let all = written(&window);
        let hint = all.iter().find(|w| w.text.ends_with("Search files and folders")).unwrap();
        assert!(hint.ratio >= hint.least, "{choice:?}: the search hint has contrast {:.1}", hint.ratio);
    }
}
