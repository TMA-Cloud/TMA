//! Rules about what the source says, carried over from the old app's lint rules.

use super::lines::Line;

/// Colours come from `theme::Tokens`; a literal colour goes out of step with the themes.
const RAW_COLOURS: &[&str] = &[
    "Color32::from_rgb(",
    "Color32::from_rgba_unmultiplied(",
    "Color32::from_rgba_premultiplied(",
    "Color32::from_gray(",
    "Color32::WHITE",
    "Color32::BLACK",
    "Color32::RED",
    "Color32::GREEN",
    "Color32::BLUE",
    "Color32::YELLOW",
];

/// A raw colour on a code line, if any.
pub fn raw_colour(line: &Line) -> Option<&'static str> {
    RAW_COLOURS.iter().copied().find(|c| line.text.contains(c))
}

/// The text sizes the apps use. In between, two sizes look like a mistake rather than a choice.
const TYPE_SCALE: &[f32] = &[12.0, 13.0, 14.0, 16.0, 18.0, 20.0, 24.0, 28.0, 32.0, 40.0];
const TYPE_CALLS: &[&str] = &[".size(", "FontId::proportional(", "FontId::monospace(", "FontId::new("];

/// egui's own controls and fades, which skip the pressed look, the focus ring, the
/// accessible name or the reduced-motion setting that `tma_ui::widgets` gives.
const BARE_CONTROLS: &[&str] = &[
    "egui::Button::new(",
    " Button::new(",
    ".button(",
    ".small_button(",
    "ComboBox::",
    ".selectable_label(",
    ".selectable_value(",
    ".toggle_value(",
    ".radio_value(",
    ".animate_bool",
    ".animate_value_with_time(",
];

const RADIUS_CALLS: &[&str] = &[".corner_radius(", "CornerRadius::same("];

/// The number written straight after `call`, wherever the line has one.
fn literals<'a>(line: &'a Line, calls: &'a [&str]) -> impl Iterator<Item = f32> + 'a {
    calls.iter().flat_map(|call| line.text.split(call).skip(1)).filter_map(|rest| {
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
        rest[..end].parse().ok()
    })
}

/// A text size that is not on the scale.
pub fn odd_text_size(line: &Line) -> Option<f32> {
    literals(line, TYPE_CALLS).find(|size| !TYPE_SCALE.contains(size))
}

/// A corner radius given as a number; 0 (square) is no choice to go out of step.
pub fn raw_radius(line: &Line) -> Option<f32> {
    literals(line, RADIUS_CALLS).find(|radius| *radius > 0.0)
}

pub fn bare_control(line: &Line) -> Option<&'static str> {
    BARE_CONTROLS.iter().copied().find(|c| line.text.contains(c)).map(str::trim)
}

/// U+2019 in user-facing text is easily confused with a backtick; use the ASCII apostrophe.
pub fn smart_apostrophe(line: &Line) -> bool {
    line.text.contains('\u{2019}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Line {
        Line { number: 1, text: text.into() }
    }

    #[test]
    fn flags_literal_colours_and_curly_apostrophes() {
        assert_eq!(raw_colour(&line("let c = Color32::from_rgb(1, 2, 3);")), Some("Color32::from_rgb("));
        assert_eq!(raw_colour(&line("let c = t.accent;")), None);
        assert!(smart_apostrophe(&line("\"Can\u{2019}t open\"")));
        assert!(!smart_apostrophe(&line("\"Can't open\"")));
    }

    #[test]
    fn flags_sizes_and_radii_off_the_scale() {
        assert_eq!(odd_text_size(&line("RichText::new(a).size(12.0).x(FontId::proportional(15.0))")), Some(15.0));
        assert_eq!(odd_text_size(&line("RichText::new(a).size(13.0)")), None);
        assert_eq!(odd_text_size(&line("FontId::proportional(rect.width() * 0.5)")), None);
        assert_eq!(raw_radius(&line("Frame::new().corner_radius(6)")), Some(6.0));
        assert_eq!(raw_radius(&line("Frame::new().corner_radius(RADIUS_SM)")), None);
    }

    #[test]
    fn flags_controls_that_skip_the_shared_look() {
        assert_eq!(bare_control(&line("ui.add(egui::Button::new(text))")), Some("egui::Button::new("));
        assert_eq!(bare_control(&line("if ui.button(\"Save\").clicked() {")), Some(".button("));
        assert_eq!(bare_control(&line("widgets::secondary(ui, \"Save\")")), None);
        assert_eq!(bare_control(&line("widgets::icon_button(ui, ph::X, \"Close\")")), None);
    }
}
