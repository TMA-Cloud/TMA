//! Every button the apps have: text buttons in four weights, icon buttons,
//! choices and menu rows. Each is an egui widget, so `add_enabled` works on it.

use egui::{Align2, Color32, FontId, Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2, Widget, WidgetText};

use super::feel::{Skin, surface};
use super::tokens;
use crate::icons::ph;
use crate::theme::{self, RADIUS_SM, Weight};

/// The height of a button, and of the fields beside it.
pub const HEIGHT: f32 = 32.0;
/// A text or icon button inside a line of text or a row; above WCAG's least target of 24.
const SMALL: f32 = 28.0;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// The one thing a screen is for.
    Filled(Option<Color32>),
    Secondary,
    /// Only text, with a tint behind it under the pointer.
    Quiet,
    Choice(bool),
}

pub struct Button {
    text: WidgetText,
    kind: Kind,
    min: Vec2,
}

impl Button {
    pub fn primary(text: impl Into<String>) -> Self {
        Self::filled(text, None)
    }

    pub fn danger(ui: &Ui, text: impl Into<String>) -> Self {
        Self::filled(text, Some(tokens(ui).destructive))
    }

    /// White text on `color`, which must be dark enough for it; the accent when `None`.
    pub fn filled(text: impl Into<String>, color: Option<Color32>) -> Self {
        Self::new(RichText::new(text.into()).semibold(), Kind::Filled(color))
    }

    pub fn secondary(text: impl Into<WidgetText>) -> Self {
        Self::new(text, Kind::Secondary)
    }

    pub fn quiet(text: impl Into<WidgetText>) -> Self {
        Self::new(text, Kind::Quiet)
    }

    /// One of several options side by side.
    pub fn choice(text: impl Into<WidgetText>, chosen: bool) -> Self {
        Self::new(text, Kind::Choice(chosen))
    }

    fn new(text: impl Into<WidgetText>, kind: Kind) -> Self {
        Self { text: text.into(), kind, min: Vec2::ZERO }
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min.x = width;
        self
    }

    fn padding(&self) -> f32 {
        if self.kind == Kind::Quiet { 0.0 } else { 14.0 }
    }

    /// How wide it will be.
    pub fn width(&self, ui: &Ui) -> f32 {
        let text = one_line(self.text.clone(), ui).size().x;
        (text + 2.0 * self.padding()).max(self.min.x)
    }
}

fn one_line(text: WidgetText, ui: &Ui) -> std::sync::Arc<egui::Galley> {
    text.into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button)
}

impl Widget for Button {
    fn ui(self, ui: &mut Ui) -> Response {
        let t = tokens(ui);
        let name = self.text.text().to_string();
        let (skin, color) = match self.kind {
            Kind::Filled(color) => (Skin::filled(color.unwrap_or(t.accent)), t.on_accent),
            Kind::Secondary => (Skin::over(&t, t.fill_quaternary), t.label),
            Kind::Quiet => (Skin::plain(&t), t.label),
            Kind::Choice(on) => (Skin::choice(&t, on), if on { t.accent_text } else { t.label }),
        };
        // Set here, since the theme's own text colour would win over the one given when painting.
        let own_color = matches!(self.kind, Kind::Filled(_) | Kind::Choice(true));
        let pad = self.padding();
        let text = if own_color { self.text.color(color) } else { self.text };
        let galley = one_line(text, ui);
        let quiet = self.kind == Kind::Quiet;
        let size = Vec2::new((galley.size().x + 2.0 * pad).max(self.min.x), if quiet { SMALL } else { HEIGHT });
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        if !ui.is_rect_visible(rect) {
            return response;
        }
        // Quiet text keeps its place in the line; only its tint reaches past it.
        let shape = if quiet { rect.expand2(Vec2::new(6.0, 0.0)) } else { rect };
        let radius = if quiet { f32::from(RADIUS_SM) } else { rect.height() / 2.0 };
        surface(ui, &response, shape, radius, &name, skin);
        if self.kind == Kind::Secondary && !response.has_focus() {
            ui.painter().rect_stroke(rect, radius, Stroke::new(1.0, t.separator_strong), StrokeKind::Inside);
        }
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
        response
    }
}

pub fn primary(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.add(Button::primary(text))
}

pub fn primary_enabled(ui: &mut Ui, enabled: bool, text: impl Into<String>) -> Response {
    ui.add_enabled(enabled, Button::primary(text))
}

pub fn secondary(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    ui.add(Button::secondary(text))
}

pub fn danger(ui: &mut Ui, text: impl Into<String>) -> Response {
    let button = Button::danger(ui, text);
    ui.add(button)
}

pub fn ghost(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    ui.add(Button::quiet(text))
}

/// One option of a set, drawn as a pill; picking it sets `value`.
pub fn option<T: PartialEq>(ui: &mut Ui, value: &mut T, this: T, label: impl Into<WidgetText>) -> Response {
    let response = ui.add(Button::choice(label, *value == this));
    if response.clicked() {
        *value = this;
    }
    response
}

/// A square button that is only an icon, so its tooltip is also its name.
pub struct IconButton<'a> {
    icon: &'a str,
    tip: &'a str,
    side: f32,
    size: f32,
    color: Option<Color32>,
    selected: Option<bool>,
    round: bool,
}

impl<'a> IconButton<'a> {
    pub fn new(icon: &'a str, tip: &'a str) -> Self {
        Self { icon, tip, side: SMALL, size: 16.0, color: None, selected: None, round: false }
    }

    /// As tall as the buttons beside it, with a larger icon: toolbars and headers.
    pub fn large(mut self) -> Self {
        (self.side, self.size) = (HEIGHT, 18.0);
        self
    }

    pub fn round(mut self) -> Self {
        self.round = true;
        self
    }

    pub fn color(mut self, color: Color32) -> Self {
        self.color = Some(color);
        self
    }

    /// It shows a mode that is on or off.
    pub fn selected(mut self, on: bool) -> Self {
        self.selected = Some(on);
        self
    }
}

impl Widget for IconButton<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let t = tokens(ui);
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(self.side), Sense::click());
        let skin = self.selected.map_or(Skin::plain(&t), |on| Skin::choice(&t, on));
        let radius = if self.round { self.side / 2.0 } else { f32::from(RADIUS_SM) };
        let feel = surface(ui, &response, rect, radius, self.tip, skin);
        let color = self.color.unwrap_or(if self.selected == Some(true) {
            t.accent_text
        } else {
            theme::mix(t.label_secondary, t.label, feel.hover)
        });
        crate::icons::glyph(ui.painter(), rect.center(), self.icon, self.size, color);
        response.on_hover_text(self.tip)
    }
}

pub fn icon_button(ui: &mut Ui, icon: &str, tip: &str) -> Response {
    ui.add(IconButton::new(icon, tip))
}

/// One menu row, which closes the menu; `danger` sets it in the destructive colour.
pub fn menu_row(ui: &mut Ui, icon: &str, label: &str, danger: bool) -> bool {
    let t = tokens(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), HEIGHT), Sense::click());
    let skin = if danger { Skin::danger_row(&t) } else { Skin::plain(&t) };
    let feel = surface(ui, &response, rect, RADIUS_SM, label, skin);
    let color = if danger { theme::mix(t.destructive_text, t.on_accent, feel.hover) } else { t.label };
    let icon_color = if danger { color } else { t.label_secondary };
    row_text(ui, rect, (icon, icon_color), label, (FontId::proportional(13.0), color));
    if response.clicked() {
        ui.close();
    }
    response.clicked()
}

/// A menu row for one of several options, with a check on the chosen one.
pub fn menu_choice(ui: &mut Ui, icon: &str, label: &str, chosen: bool) -> bool {
    let t = tokens(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), HEIGHT), Sense::click());
    let skin = Skin { selected: Some(chosen), ..Skin::plain(&t) };
    surface(ui, &response, rect, RADIUS_SM, label, skin);
    let (icon_color, color) = if chosen { (t.accent_text, t.label) } else { (t.label_secondary, t.label_secondary) };
    let font = if chosen { FontId::new(13.0, theme::semibold()) } else { FontId::proportional(13.0) };
    row_text(ui, rect, (icon, icon_color), label, (font, color));
    if chosen {
        let at = rect.right_center() - Vec2::new(14.0, 0.0);
        crate::icons::glyph(ui.painter(), at, ph::CHECK, 14.0, t.accent_text);
    }
    response.clicked()
}

fn row_text(ui: &Ui, rect: egui::Rect, icon: (&str, Color32), label: &str, (font, color): (FontId, Color32)) {
    let (at, text) = (rect.left_center() + Vec2::new(16.0, 0.0), rect.left_center() + Vec2::new(32.0, 0.0));
    crate::icons::glyph(ui.painter(), at, icon.0, 16.0, icon.1);
    ui.painter().text(text, Align2::LEFT_CENTER, label, font, color);
}

/// A dropdown showing `shown`; `name` tells screen readers what it chooses. Fill it with `pick`.
pub fn dropdown(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    name: &str,
    shown: &str,
    width: f32,
    entries: impl FnOnce(&mut Ui),
) {
    // Tall enough for every list there is, so none hides entries below a fold.
    let list = egui::ComboBox::from_id_salt(id).selected_text(shown).width(width).height(420.0).show_ui(ui, entries);
    list.response.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::Role::ComboBox, ui.is_enabled(), name);
        info.current_text_value = Some(shown.to_string());
        info
    });
}

/// One entry of a dropdown, with a check on the chosen one; picking it sets `value`.
pub fn pick<T: PartialEq>(ui: &mut Ui, value: &mut T, this: T, label: &str) {
    let t = tokens(ui);
    let chosen = *value == this;
    let galley = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(14.0), t.label);
    let width = ui.available_width().max(galley.size().x + 40.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, HEIGHT), Sense::click());
    let skin = Skin { selected: Some(chosen), ..Skin::plain(&t) };
    surface(ui, &response, rect, RADIUS_SM, label, skin);
    let at = rect.left_center() + Vec2::new(10.0, -galley.size().y / 2.0);
    ui.painter().galley(at, galley, t.label);
    if chosen {
        crate::icons::glyph(ui.painter(), rect.right_center() - Vec2::new(14.0, 0.0), ph::CHECK, 14.0, t.accent_text);
    }
    if response.clicked() {
        *value = this;
        ui.close();
    }
}

/// A checkbox whose words are drawn elsewhere in its row; `name` says them to screen readers.
pub fn check(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let response = ui.checkbox(on, "");
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, name));
    response
}
