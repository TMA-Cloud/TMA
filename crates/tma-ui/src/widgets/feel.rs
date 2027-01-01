//! How controls answer: fades under the pointer, a press that shows at once, and
//! a ring for the keyboard's focus. Everything clickable is drawn through here,
//! so no screen can forget one of them (`tests/apps/feel.rs` checks).

use egui::{Color32, Id, Rect, Response, Role, Stroke, StrokeKind, Ui, WidgetInfo};

use super::tokens;
use crate::theme::{self, Tokens};

/// How long the interface takes to answer a hover, a toggle or an expanding card:
/// quick enough to feel immediate, long enough to see what moved.
pub const SNAP: f32 = 0.14;

/// `value` eased from 0 to 1 over `time` seconds with a cubic ease-out, which
/// starts fast and settles, so motion feels snappy rather than slow. For colour
/// and opacity; what moves or changes size uses `glide`.
pub fn ease(ui: &Ui, id: Id, value: bool, time: f32) -> f32 {
    ui.ctx().animate_bool_with_time_and_easing(id, value, time, egui::emath::easing::cubic_out)
}

/// `ease` for movement: it jumps to the end when the person asked for less motion.
pub fn glide(ui: &Ui, id: Id, value: bool, time: f32) -> f32 {
    ease(ui, id, value, if still(ui.ctx()) { 0.0 } else { time })
}

fn still_key() -> Id {
    Id::unique("tma-reduced-motion")
}

/// Whether things should appear in place rather than move there.
pub fn still(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(still_key())).unwrap_or(false)
}

/// Enter pressed now, not still held from the control that brought this up.
pub fn new_enter(ui: &Ui) -> bool {
    let new =
        |e: &egui::Event| matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat: false, .. });
    ui.input(|i| i.events.iter().any(new))
}

/// A click of its own: not a key still held, nor the second half of a double-click. For a button
/// that asks "are you sure?" on itself.
pub fn clicked_anew(button: &Response) -> bool {
    let held = |e: &egui::Event| matches!(e, egui::Event::Key { pressed: true, repeat: true, .. });
    button.clicked()
        && !button.double_clicked()
        && !button.triple_clicked()
        && !button.ctx.input(|i| i.events.iter().any(held))
}

pub fn store_still(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(still_key(), on));
}

/// The fills of a control: at rest, under the pointer and pressed.
#[derive(Clone, Copy)]
pub struct Skin {
    pub rest: Color32,
    pub hover: Color32,
    pub press: Color32,
    /// Whether it is the chosen one of several, for screen readers; `None` when it is no choice.
    pub selected: Option<bool>,
    /// A strong fill would hide a ring drawn on it, so its ring goes round the outside.
    pub ring_outside: bool,
}

impl Skin {
    /// Nothing until pointed at: rows, icon buttons, menu entries.
    pub fn plain(t: &Tokens) -> Self {
        Self::over(t, Color32::TRANSPARENT)
    }

    /// Already filled with `rest`, a soft tint.
    pub fn over(t: &Tokens, rest: Color32) -> Self {
        let clear = rest == Color32::TRANSPARENT;
        let hover = if clear { t.fill_quaternary } else { t.fill_tertiary };
        Self { rest, hover, press: t.fill_secondary, selected: None, ring_outside: false }
    }

    /// One of several, tinted while it is the chosen one.
    pub fn choice(t: &Tokens, chosen: bool) -> Self {
        let base = if chosen {
            let press = theme::mix(t.accent_fill_strong, t.accent, 0.15);
            Self { rest: t.accent_fill, hover: t.accent_fill_strong, press, ..Self::plain(t) }
        } else {
            Self::plain(t)
        };
        Self { selected: Some(chosen), ..base }
    }

    /// A strong fill under white text, which deepens so the text only gets clearer.
    pub fn filled(color: Color32) -> Self {
        Self {
            rest: color,
            hover: theme::deepen(color, 0.12),
            press: theme::deepen(color, 0.26),
            selected: None,
            ring_outside: true,
        }
    }

    /// Clear until pointed at, then the full colour: Delete in a menu.
    pub fn danger_row(t: &Tokens) -> Self {
        let filled = Self::filled(t.destructive);
        Self { rest: Color32::TRANSPARENT, hover: t.destructive, press: filled.press, ..filled }
    }
}

/// How far a control is into each state, from 0 to 1, for its text and icon.
#[derive(Clone, Copy)]
pub struct Feel {
    pub hover: f32,
    pub press: f32,
}

/// Draw a control's background for the state it is in, before its content, and
/// tell screen readers its `name`.
pub fn surface(
    ui: &Ui,
    response: &Response,
    rect: Rect,
    radius: impl Into<egui::CornerRadius>,
    name: &str,
    skin: Skin,
) -> Feel {
    let radius = radius.into();
    let feel = feel(ui, response);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.widget_info(|| match skin.selected {
        Some(on) => WidgetInfo::selected(Role::Button, ui.is_enabled(), on, name),
        None => WidgetInfo::labeled(Role::Button, ui.is_enabled(), name),
    });
    let fill = theme::mix(theme::mix(skin.rest, skin.hover, feel.hover), skin.press, feel.press);
    // A strong button gives a little under the press, as a real key does.
    let give = if skin.ring_outside && !still(ui.ctx()) { feel.press } else { 0.0 };
    ui.painter().rect_filled(rect.shrink(give), radius, fill);
    if response.has_focus() {
        ring(ui, rect, radius, skin.ring_outside);
    }
    feel
}

/// The state of a control that draws itself.
pub fn feel(ui: &Ui, response: &Response) -> Feel {
    let down = response.is_pointer_button_down_on();
    Feel {
        hover: ease(ui, response.id.with("hover"), response.hovered() || down, SNAP),
        // At once when pressed, so even a quick click shows; only letting go fades.
        press: ease(ui, response.id.with("press"), down, if down { 0.0 } else { SNAP }),
    }
}

/// Between a filled control and the ring round it, so the two colours don't touch.
const GAP: f32 = 2.0;

/// The keyboard's focus: two points thick, in a colour that stands out on every surface.
pub fn ring(ui: &Ui, rect: Rect, radius: egui::CornerRadius, outside: bool) {
    let stroke = Stroke::new(2.0, tokens(ui).accent_text);
    if outside {
        ui.painter().rect_stroke(rect.expand(GAP), radius + egui::CornerRadius::from(GAP), stroke, StrokeKind::Outside);
    } else {
        ui.painter().rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    }
}
