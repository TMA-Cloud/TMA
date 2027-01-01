//! Building blocks the Settings pages share: figure tiles, status chips,
//! collapsible configuration cards, notes, danger groups and the usage meter.

use egui::{Color32, CornerRadius, Frame, Margin, RichText, Sense, Stroke, Vec2};
use tma_core::api::StorageUsage;

use crate::icons::ph;
use crate::theme::{Tokens, Weight};
use crate::widgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Success,
    Warning,
    Neutral,
    Info,
    Danger,
}

impl Tone {
    fn color(self, t: &Tokens) -> Color32 {
        match self {
            Tone::Success => t.positive_text,
            Tone::Warning => t.warning_text,
            Tone::Neutral => t.label_secondary,
            Tone::Info => t.accent_text,
            Tone::Danger => t.destructive_text,
        }
    }

    fn icon(self) -> Option<&'static str> {
        match self {
            Tone::Success => Some(ph::CHECK_CIRCLE),
            Tone::Warning => Some(ph::WARNING),
            Tone::Danger => Some(ph::WARNING_CIRCLE),
            Tone::Neutral | Tone::Info => None,
        }
    }
}

fn tint(color: Color32, alpha: u8) -> Color32 {
    crate::theme::with_alpha(color, alpha)
}

/// A short state label: "Configured", "Up to date", "30 days".
pub fn chip(ui: &mut egui::Ui, tone: Tone, text: &str) -> egui::Response {
    let t = widgets::tokens(ui);
    let color = tone.color(&t);
    let icon = tone.icon();
    // Drawn as one piece, so it is level with its row and its icon comes first even in a row laid out from the right.
    let left = if icon.is_some() { 25.0 } else { 8.0 };
    let words = RichText::new(text).size(12.0).semibold().color(color);
    let room = (ui.available_width() - left - 8.0).max(24.0);
    let galley =
        egui::WidgetText::from(words).into_galley(ui, Some(egui::TextWrapMode::Truncate), room, egui::TextStyle::Small);
    let size = Vec2::new(left + galley.size().x + 8.0, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, crate::theme::RADIUS_SM, tint(color, 28));
    if let Some(icon) = icon {
        crate::icons::glyph(ui.painter(), rect.left_center() + Vec2::new(15.0, 0.0), icon, 12.0, color);
    }
    let at = egui::pos2(rect.left() + left, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(at, galley, color);
    response
}

/// A read-only figure as a tile; `None` shows a dash while it loads.
/// One number of a page's overview; `value` is `None` while it loads.
pub struct Stat {
    pub icon: &'static str,
    pub label: &'static str,
    pub value: Option<String>,
    pub hint: &'static str,
}

/// Tiles in one row, or two per row when narrow.
pub fn stats(ui: &mut egui::Ui, tiles: Vec<Stat>) {
    let per_row = if ui.available_width() < 520.0 { 2.min(tiles.len()) } else { tiles.len() };
    let gap = ui.spacing().item_spacing.x;
    let width = (ui.available_width() - gap * (per_row as f32 - 1.0)) / per_row as f32;
    let mut tiles = tiles.into_iter().peekable();
    // Row by row: a frame is only measured once drawn, too late for `horizontal_wrapped` to wrap it.
    while tiles.peek().is_some() {
        ui.horizontal(|ui| tiles.by_ref().take(per_row).for_each(|tile| stat(ui, width, tile)));
    }
}

fn stat(ui: &mut egui::Ui, width: f32, tile: Stat) {
    let Stat { icon, label, value, hint } = tile;
    let t = widgets::tokens(ui);
    Frame::new()
        .stroke(Stroke::new(1.0, t.separator))
        .corner_radius(CornerRadius::same(crate::theme::RADIUS_MD))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(width - 30.0);
            // The tile may sit in a row; its own content stacks.
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon).size(14.0).color(t.label_tertiary));
                    ui.label(RichText::new(label).size(12.0).color(t.label_secondary));
                });
                let loading = value.is_none();
                let value = value.unwrap_or_else(|| "—".into());
                let size = if value.starts_with(|c: char| c.is_ascii_digit()) { 22.0 } else { 16.0 };
                let color = if loading { t.label_tertiary } else { t.label };
                ui.label(RichText::new(value).size(size).bold().color(color));
                if !hint.is_empty() {
                    ui.label(RichText::new(hint).size(12.0).color(t.label_tertiary));
                }
            });
        });
}

/// A boxed note in a tone: a warning, or plain context. Inside a section card it
/// is one more row instead of a box within the box.
pub fn note(ui: &mut egui::Ui, tone: Tone, text: &str) {
    let t = widgets::tokens(ui);
    let color = tone.color(&t);
    // Always its own tinted box: drawn as a section row it would add a divider inside a card's form.
    let frame = Frame::new()
        .fill(tint(color, 22))
        .stroke(Stroke::new(1.0, tint(color, 70)))
        .corner_radius(CornerRadius::same(crate::theme::RADIUS_MD))
        .inner_margin(Margin::symmetric(12, 10));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            ui.label(RichText::new(tone.icon().unwrap_or(ph::INFO)).color(color));
            ui.add(egui::Label::new(RichText::new(text).size(13.0).color(t.label)).wrap());
        });
    });
}

/// A section of actions that are hard to undo: its title and card in red.
pub fn danger_group(ui: &mut egui::Ui, title: &str, description: &str, add: impl FnOnce(&mut egui::Ui)) {
    let t = widgets::tokens(ui);
    let card = (tint(t.destructive, 10), tint(t.destructive, 70));
    widgets::grouped(ui, (title, t.destructive_text), description, card, add);
}

/// The count line of a list that is not here: on its way, or not coming.
pub fn no_count(what: &str, failed: bool) -> String {
    if failed { format!("Could not load {what}") } else { format!("Loading {what}…") }
}

/// Where a list goes once it is here: a spinner, until it turns out not to come.
pub fn awaited(ui: &mut egui::Ui, failed: bool) {
    if !failed {
        ui.vertical_centered(|ui| ui.spinner());
    }
}

/// The row of a setting that is not here: a spinner, or once it turns out not to come a way to
/// ask again; true when that is pressed.
pub fn awaited_row(ui: &mut egui::Ui, title: &str, description: &str, failed: bool) -> bool {
    let mut again = false;
    widgets::setting_row(ui, title, description, |ui| {
        if failed {
            again = widgets::try_again(ui, "Could not load", false);
        } else {
            ui.spinner();
        }
    });
    again
}

/// What a configuration card says of its setting while closed.
pub enum Status {
    Known(Tone, String),
    Loading,
    /// It did not come; pressing the card asks for it again.
    Missing,
}

impl Status {
    pub fn new(known: Option<(Tone, String)>, failed: bool) -> Self {
        match known {
            Some((tone, text)) => Self::Known(tone, text),
            None if failed => Self::Missing,
            None => Self::Loading,
        }
    }
}

/// What pressing a configuration card's header asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CardClick {
    Toggle,
    LoadAgain,
}

/// A list dialog's count line with a Refresh button; true when refresh is clicked.
pub fn count_header(ui: &mut egui::Ui, text: &str, loading: bool) -> bool {
    count_header_with(ui, text, loading, |_| ())
}

/// The same, with something of its own after the Refresh button.
pub fn count_header_with(ui: &mut egui::Ui, text: &str, loading: bool, own: impl FnOnce(&mut egui::Ui)) -> bool {
    let mut refresh = false;
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            own(ui);
            refresh = ui
                .add_enabled(!loading, widgets::Button::secondary(format!("{}  Refresh", ph::ARROWS_CLOCKWISE)))
                .clicked();
            // The words get what the buttons leave, so on a phone they wrap instead of lying under them.
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(widgets::muted(ui, text)).wrap());
            });
        });
    });
    refresh
}

/// The size of the arrow at the end of a card's header.
const CARET: f32 = 16.0;

/// Draw a card's state and say how wide it is.
fn status_mark(ui: &mut egui::Ui, status: &Status) -> f32 {
    let mark = match status {
        Status::Known(tone, text) => chip(ui, *tone, text),
        Status::Missing => chip(ui, Tone::Warning, "Could not load"),
        Status::Loading => ui.spinner(),
    };
    mark.rect.width()
}

/// A collapsible configuration card: the whole header toggles it, and its
/// status chip stays visible while closed. Returns what a click on the header asks for.
pub fn config_card(
    ui: &mut egui::Ui,
    icon: &str,
    title: &str,
    description: &str,
    status: Status,
    open: bool,
    body: impl FnOnce(&mut egui::Ui),
) -> Option<CardClick> {
    let t = widgets::tokens(ui);
    let mut clicked = None;
    let name = if matches!(status, Status::Missing) { format!("Try again: {title}") } else { title.to_string() };
    // The text gets what the status chip left on the last frame, as setting rows do.
    let key = egui::Id::unique(("config-card-status", title));
    let status_width = ui.data(|d| d.get_temp::<f32>(key)).unwrap_or(180.0);
    widgets::row_frame(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let width = ui.available_width();
        // The tint goes behind the text, so it is drawn first, from where the header was last frame.
        let header_id = ui.scope_id().with(("card", title));
        if let Some(last) = ui.ctx().read_response(header_id) {
            let area = last.rect.expand(8.0);
            widgets::surface(ui, &last, area, crate::theme::RADIUS_SM, &name, widgets::Skin::plain(&t));
        }
        let header = ui
            .horizontal(|ui| {
                ui.set_width(width);
                let (badge, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                ui.painter().rect_filled(badge, crate::theme::RADIUS_SM, t.accent_fill);
                crate::icons::glyph(ui.painter(), badge.center(), icon, 18.0, t.accent_text);
                // Too narrow for the words beside the chip, the chip goes under them.
                let below = width - 34.0 - status_width - 32.0 < 140.0;
                let mut under = 0.0;
                ui.vertical(|ui| {
                    let end = if below { CARET } else { status_width };
                    ui.set_max_width(width - 34.0 - end - 32.0);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(title).size(14.0).semibold().color(t.label));
                    ui.label(RichText::new(description).size(13.0).color(t.label_tertiary));
                    if below {
                        ui.add_space(4.0);
                        under = status_mark(ui, &status) + ui.spacing().item_spacing.x;
                    }
                });
                let used = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let caret = match status {
                        Status::Missing => ph::ARROWS_CLOCKWISE,
                        _ if open => ph::CARET_UP,
                        _ => ph::CARET_DOWN,
                    };
                    ui.label(RichText::new(caret).size(CARET).color(t.label_tertiary));
                    if !below {
                        status_mark(ui, &status);
                    }
                    ui.min_rect().width()
                });
                let used = used.inner + under;
                if (used - status_width).abs() > 0.5 {
                    ui.data_mut(|d| d.insert_temp(key, used));
                    ui.ctx().request_repaint();
                }
            })
            .response;
        let response = ui.interact(header.rect, header_id, Sense::click());
        clicked = match status {
            Status::Known(..) => Some(CardClick::Toggle),
            Status::Missing => Some(CardClick::LoadAgain),
            Status::Loading => None,
        }
        .filter(|_| response.clicked());
        // The body opens and closes with an animated height instead of jumping into place.
        let id = egui::Id::unique(("config-card-body", title));
        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, open);
        state.set_open(open);
        state.show_body_unindented(ui, |ui| {
            ui.add_space(16.0);
            widgets::form(ui, body);
        });
    });
    clicked
}

/// A field's small print under it.
pub fn hint(ui: &mut egui::Ui, text: &str) {
    let t = widgets::tokens(ui);
    // Close under the field it explains, however far apart the form spaces its groups.
    ui.add_space(4.0 - ui.spacing().item_spacing.y);
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(t.label_tertiary)).wrap());
}

/// A password field with an eye inside its right edge to show what was typed,
/// so it lines up with the plain fields around it.
pub fn secret_field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) -> egui::Response {
    let id = ui.scope_id().with(("show", label));
    let mut shown = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let edit = egui::TextEdit::singleline(value)
        .password(!shown)
        .hint_text(hint)
        .desired_width(f32::INFINITY)
        .margin(Margin { left: 10, right: 34, top: 8, bottom: 8 });
    let response = widgets::labelled(ui, label, |ui| widgets::bordered_field(ui, edit));
    let eye = egui::Rect::from_center_size(response.rect.right_center() - Vec2::new(17.0, 0.0), Vec2::splat(28.0));
    let (icon, tip) = if shown { (ph::EYE_SLASH, "Hide") } else { (ph::EYE, "Show") };
    if ui.put(eye, widgets::IconButton::new(icon, tip)).clicked() {
        shown = !shown;
    }
    ui.data_mut(|d| d.insert_temp(id, shown));
    response
}

/// Two fields side by side when there is room for both, one under the other when not.
pub fn pair(ui: &mut egui::Ui, left: impl FnOnce(&mut egui::Ui), right: impl FnOnce(&mut egui::Ui)) {
    if ui.available_width() < 440.0 {
        left(ui);
        right(ui);
        return;
    }
    ui.columns(2, |cols| {
        left(&mut cols[0]);
        right(&mut cols[1]);
    });
}

/// A group heading inside a form, with room above to set it off from the last field.
pub fn form_heading(ui: &mut egui::Ui, title: &str, note: &str) {
    let t = widgets::tokens(ui);
    // A step more room above than between fields, so the groups read as groups.
    ui.add_space(8.0);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(RichText::new(title).size(14.0).semibold().color(t.label));
        if !note.is_empty() {
            ui.add(egui::Label::new(RichText::new(note).size(12.0).color(t.label_tertiary)).wrap());
        }
    });
}

/// Usage against the quota: amber once nearly full, red once it effectively is.
/// A usage bar's colour: amber from 80% of the limit, red from 95%.
pub fn usage_color(t: &crate::theme::Tokens, percent: f64) -> egui::Color32 {
    if percent >= 95.0 {
        t.destructive
    } else if percent >= 80.0 {
        t.warning
    } else {
        t.accent_text
    }
}

pub fn meter(ui: &mut egui::Ui, usage: Option<StorageUsage>) {
    let t = widgets::tokens(ui);
    widgets::card(ui, |ui| {
        ui.set_width(ui.available_width());
        let Some(usage) = usage else {
            ui.label(widgets::muted(ui, "Calculating storage usage…"));
            return;
        };
        let total = usage.total.filter(|t| *t > 0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(tma_core::format::storage_size(usage.used)).size(24.0).bold().color(t.label));
            let of = match total {
                Some(total) => format!("of {} used", tma_core::format::storage_size(total)),
                None => "used".into(),
            };
            ui.label(widgets::muted(ui, of));
        });
        let Some(total) = total else {
            ui.label(RichText::new("No storage limit").size(13.0).color(t.label_tertiary));
            return;
        };
        let raw = usage.used as f64 * 100.0 / total as f64;
        let color = usage_color(&t, raw);
        ui.add_space(6.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 8.0), Sense::hover());
        ui.painter().rect_filled(rect, 4.0, t.fill_secondary);
        let fraction = if usage.used > 0 { (raw / 100.0).clamp(0.01, 1.0) } else { 0.0 };
        let mut done = rect;
        done.set_width(rect.width() * fraction as f32);
        ui.painter().rect_filled(done, 4.0, color);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}% full", raw.min(100.0).floor())).size(12.0).color(t.label_tertiary));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let free = match usage.free {
                    Some(free) => format!("{} free", tma_core::format::storage_size(free)),
                    None => "Unlimited space remaining".into(),
                };
                ui.label(RichText::new(free).size(12.0).color(t.label_tertiary));
            });
        });
    });
}

/// What a card's form buttons asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormAction {
    Save,
    Cancel,
}

/// Cancel and Save, right-aligned; `busy` shows the save as running.
pub fn form_actions(ui: &mut egui::Ui, busy: bool, save: &str, saving: &str) -> Option<FormAction> {
    let mut action = None;
    widgets::dialog_footer(ui, |ui| {
        if widgets::primary_enabled(ui, !busy, if busy { saving } else { save }).clicked() {
            action = Some(FormAction::Save);
        }
        if ui.add_enabled(!busy, widgets::Button::secondary("Cancel")).clicked() {
            action = Some(FormAction::Cancel);
        }
    });
    action
}
