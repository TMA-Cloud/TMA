//! The share dialog: choosing how long a link lasts, then the link itself, how long it has
//! left, and copying it. Of several items each says how it stands, and those without a link
//! that works can be given one.

use std::collections::BTreeMap;

use egui::{Align, Align2, Layout, RichText, Vec2};
use tma_core::api::FileItem;

use super::{Modal, Outcome};
use crate::app::{App, Main, Screen};
use crate::icons::ph;
use crate::theme::Weight;
use crate::widgets;

pub struct Share {
    pub items: Vec<FileItem>,
    pub links: BTreeMap<String, String>,
    pub expiry: &'static str,
    /// Choosing an expiry for the items without a working link, while others have one.
    adding: bool,
    pub busy: bool,
    /// Whether the links of items already shared have arrived; until then the
    /// dialog waits instead of offering to share them again.
    pub loaded: bool,
    /// Why the links could not be loaded.
    pub error: Option<String>,
}

fn expired(item: &FileItem, now: jiff::Timestamp) -> bool {
    item.shared && item.expires_at.is_some_and(|at| at <= now)
}

impl Share {
    pub(super) fn new(items: Vec<FileItem>) -> Self {
        let loaded = !items.iter().any(|i| i.shared);
        Self { items, links: BTreeMap::new(), expiry: "7d", adding: false, busy: false, loaded, error: None }
    }

    /// The item's link, unless nobody can open it any more.
    fn working_link(&self, item: &FileItem, now: jiff::Timestamp) -> Option<&String> {
        self.links.get(&item.id).filter(|_| !expired(item, now))
    }

    /// How long the item's own link lasts, or how the item stands without one.
    fn state(&self, item: &FileItem, now: jiff::Timestamp) -> String {
        match (self.links.contains_key(&item.id), item.shared) {
            (true, true) => tma_core::format::share_remaining(item.expires_at, now),
            // Shared since the list was read, so its end is not known here.
            (true, false) => String::new(),
            (false, true) if !expired(item, now) => "Shared with its folder".into(),
            (false, _) => "Not shared".into(),
        }
    }

    /// `ids` were just shared for `expiry`: their links, and what their items now say.
    fn shared(&mut self, ids: &[String], links: BTreeMap<String, String>, expiry: &str) {
        let days = match expiry {
            "7d" => Some(7),
            "30d" => Some(30),
            _ => None,
        };
        let ends = days.map(|d| jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24 * d));
        for item in self.items.iter_mut().filter(|i| ids.contains(&i.id)) {
            (item.shared, item.expires_at) = (true, ends);
        }
        self.links.extend(links);
        (self.adding, self.busy) = (false, false);
    }
}

/// The open share dialog, if it is the one of exactly these items: an answer may come late.
pub(crate) fn open_for<'a>(main: &'a mut Main, ids: &[String]) -> Option<&'a mut Share> {
    match &mut main.modal {
        Some(Modal::Share(share)) if share.items.iter().map(|i| &i.id).eq(ids) => Some(share),
        _ => None,
    }
}

/// Share `ids`, some or all of the open dialog's items, or stop sharing them.
pub(super) fn set(app: &mut App, ids: Vec<String>, shared: bool, expiry: &'static str) {
    let Screen::Main(main) = &app.screen else { return };
    let Some(Modal::Share(share)) = &main.modal else { return };
    let all: Vec<String> = share.items.iter().map(|i| i.id.clone()).collect();
    let (client, generation) = (main.client.clone(), main.generation);
    let sent = ids.clone();
    app.tasks.run(async move { client.share(&sent, shared, Some(expiry)).await }, move |app, result| {
        app.settle(generation, result, |main, toasts, result| {
            let open = open_for(main, &all);
            match result {
                Err(err) => {
                    if let Some(share) = open {
                        share.busy = false;
                    }
                    return toasts.error(err.message);
                }
                Ok(links) if shared => {
                    if let Some(share) = open {
                        share.shared(&ids, links.links, expiry);
                    }
                }
                Ok(_) => {
                    if open.is_some() {
                        main.modal = None;
                    }
                    toasts.success("Stopped sharing");
                }
            }
            main.change_pending = true;
        });
    });
}

pub(super) fn body(ui: &mut egui::Ui, share: &mut Share, outcome: &mut Option<Outcome>) {
    if !share.loaded {
        return waiting(ui, share.error.as_deref(), outcome);
    }
    let now = jiff::Timestamp::now();
    let without: Vec<String> =
        share.items.iter().filter(|i| share.working_link(i, now).is_none()).map(|i| i.id.clone()).collect();
    if without.len() == share.items.len() || share.adding && !without.is_empty() {
        choose(ui, share, without, outcome);
    } else {
        links(ui, share, without.len(), now, outcome);
    }
}

/// How long the links of the items `without` a working one will last.
fn choose(ui: &mut egui::Ui, share: &mut Share, without: Vec<String>, outcome: &mut Option<Outcome>) {
    let t = widgets::tokens(ui);
    let ended = without.iter().filter(|id| share.links.contains_key(*id)).count();
    if ended > 0 {
        let (what, addresses) =
            if ended == 1 { ("link has", "its address") } else { ("links have", "their addresses") };
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(ph::WARNING_CIRCLE).size(14.0).color(t.warning_text));
            let text = format!("{ended} {what} expired. Sharing again keeps {addresses}.");
            ui.add(egui::Label::new(RichText::new(text).size(13.0).color(t.label)).wrap());
        });
        ui.add_space(6.0);
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label(RichText::new("Choose how long the link stays active for ").size(13.0).color(t.label_secondary));
        ui.label(RichText::new(crate::files::items_label(without.len())).size(13.0).semibold());
        ui.label(RichText::new(".").size(13.0).color(t.label_secondary));
    });
    ui.add_space(6.0);
    for (value, label) in [("7d", "7 days"), ("30d", "30 days"), ("never", "No expiration")] {
        if expiry_option(ui, share.expiry == value, label) {
            share.expiry = value;
        }
    }
    let label = if ended == without.len() { "Share again" } else { "Share" };
    if ended > 0 && !share.adding {
        // An expired link still keeps the item among the shared ones.
        ui.add_space(8.0);
        if stop_beside(ui, share, label, !share.busy, outcome) {
            share.busy = true;
            *outcome = Some(Outcome::ShareSet(without, true, share.expiry));
        }
        return;
    }
    widgets::dialog_footer(ui, |ui| {
        if widgets::primary_enabled(ui, !share.busy, label).clicked() {
            share.busy = true;
            *outcome = Some(Outcome::ShareSet(without, true, share.expiry));
        }
        if share.adding {
            share.adding = !widgets::secondary(ui, "Back").clicked();
        } else if widgets::secondary(ui, "Cancel").clicked() {
            *outcome = Some(Outcome::Close);
        }
    });
}

/// The working links, and how the other items stand.
fn links(ui: &mut egui::Ui, share: &mut Share, without: usize, now: jiff::Timestamp, outcome: &mut Option<Outcome>) {
    // Each of several says so itself, as they need not end together.
    let one = if let [item] = share.items.as_slice() { share.state(item, now) } else { String::new() };
    status(ui, &one);
    ui.add_space(12.0);
    egui::ScrollArea::vertical().auto_shrink([false, true]).max_height(ui.ctx().content_rect().height() * 0.45).show(
        ui,
        |ui| {
            for item in &share.items {
                if share.items.len() > 1 {
                    heading(ui, &item.name, share.state(item, now));
                }
                if let Some(link) = share.working_link(item, now)
                    && link_row(ui, &item.id, link)
                {
                    *outcome = Some(Outcome::Copied);
                }
                ui.add_space(8.0);
            }
        },
    );
    if without > 0 {
        let others = if without == 1 { "item".to_string() } else { format!("{without} items") };
        let label = format!("{}  Share the other {others}", ph::SHARE_NETWORK);
        share.adding = ui.add_enabled(!share.busy, widgets::Button::secondary(label)).clicked();
        ui.add_space(8.0);
    }
    ui.add_space(4.0);
    if stop_beside(ui, share, "Done", true, outcome) {
        *outcome = Some(Outcome::Close);
    }
}

/// Stop sharing and the main button; true when that one is pressed. They stand apart, at the two
/// ends or on rows of their own, so stopping is never hit by mistake.
fn stop_beside(
    ui: &mut egui::Ui,
    share: &mut Share,
    label: &str,
    enabled: bool,
    outcome: &mut Option<Outcome>,
) -> bool {
    let t = widgets::tokens(ui);
    let size = Vec2::new(ui.available_width(), 32.0);
    let right = Layout::right_to_left(Align::Center);
    let main = |ui: &mut egui::Ui| widgets::primary_enabled(ui, enabled, label).clicked();
    let narrow = size.x < 230.0;
    let pressed = narrow && ui.allocate_ui_with_layout(size, right, main).inner;
    let row = ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
        let stop = RichText::new(format!("{}  Stop sharing", ph::LINK_BREAK)).color(t.destructive_text);
        if ui.add_enabled(!share.busy, widgets::Button::quiet(stop)).clicked() {
            share.busy = true;
            *outcome = Some(Outcome::ShareSet(share.links.keys().cloned().collect(), false, "never"));
        }
        !narrow && ui.with_layout(right, main).inner
    });
    pressed || row.inner
}

/// Shown while the links of shared items are on their way, and when they did not come.
fn waiting(ui: &mut egui::Ui, error: Option<&str>, outcome: &mut Option<Outcome>) {
    let Some(error) = error else {
        ui.add_space(8.0);
        ui.vertical_centered(|ui| ui.spinner());
        ui.add_space(8.0);
        return;
    };
    widgets::error_text(ui, error);
    widgets::dialog_footer(ui, |ui| {
        if widgets::primary(ui, "Try again").clicked() {
            *outcome = Some(Outcome::ReloadLinks);
        }
        if widgets::secondary(ui, "Cancel").clicked() {
            *outcome = Some(Outcome::Close);
        }
    });
}

/// "Anyone with the link can open it · 6 days, 3 hours remaining"; `expiry` may be left out.
fn status(ui: &mut egui::Ui, expiry: &str) {
    let t = widgets::tokens(ui);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(ph::GLOBE_SIMPLE).size(14.0).color(t.positive_text));
        ui.label(RichText::new("Anyone with the link can open it").size(13.0).color(t.label));
        if !expiry.is_empty() {
            ui.label(RichText::new(format!("·  {expiry}")).size(13.0).color(t.label_tertiary));
        }
    });
}

/// One of several items: its name, cut short before how it stands.
fn heading(ui: &mut egui::Ui, name: &str, state: String) {
    let t = widgets::tokens(ui);
    let size = Vec2::new(ui.available_width(), 16.0);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        ui.label(RichText::new(state).size(12.0).color(t.label_tertiary));
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(name).size(12.0).color(t.label_secondary)).truncate());
        });
    });
    ui.add_space(2.0);
}

/// The link in a bordered field with Copy at its end, which turns into a
/// green "Copied" for a moment; true when clicked.
fn link_row(ui: &mut egui::Ui, id: &str, link: &str) -> bool {
    let t = widgets::tokens(ui);
    let key = egui::Id::unique(("share-copied", id));
    let now = ui.input(|i| i.time);
    let copied = ui.data(|d| d.get_temp::<f64>(key)).is_some_and(|at| now - at < COPIED_FOR);
    if copied {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
    let shown = widgets::ease(ui, key.with("shown"), copied, widgets::SNAP);
    let mut clicked = false;
    egui::Frame::new()
        .fill(t.fill_quaternary)
        .stroke(egui::Stroke::new(1.0, t.separator_strong))
        .corner_radius(egui::CornerRadius::same(crate::theme::RADIUS_FULL))
        .inner_margin(egui::Margin { left: 12, right: 4, top: 4, bottom: 4 })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(RichText::new(ph::LINK).size(14.0).color(t.label_tertiary));
                let text_width = (ui.available_width() - BUTTON.x - 8.0).max(40.0);
                ui.allocate_ui(Vec2::new(text_width, BUTTON.y), |ui| {
                    ui.set_width(text_width);
                    ui.add(egui::Label::new(RichText::new(link).size(13.0).color(t.label)).truncate().selectable(true));
                });
                let (icon, label) = if copied { (ph::CHECK, "Copied") } else { (ph::COPY, "Copy") };
                let fill = crate::theme::mix(t.accent, t.positive_fill, shown);
                let button = widgets::Button::filled(format!("{icon}  {label}"), Some(fill)).min_width(BUTTON.x);
                if ui.add(button).on_hover_text("Copy link").clicked() {
                    ui.ctx().copy_text(link.to_string());
                    ui.data_mut(|d| d.insert_temp(key, now));
                    clicked = true;
                }
            });
        });
    clicked
}

/// How long Copy says "Copied".
const COPIED_FOR: f64 = 1.6;
const BUTTON: Vec2 = Vec2::new(96.0, widgets::HEIGHT);

/// One link-expiry choice, a bordered pill; the chosen one is tinted.
fn expiry_option(ui: &mut egui::Ui, chosen: bool, label: &str) -> bool {
    let t = widgets::tokens(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), egui::Sense::click());
    let radius = rect.height() / 2.0;
    widgets::surface(ui, &response, rect, radius, label, widgets::Skin::choice(&t, chosen));
    let (stroke, color) = if chosen { (t.accent_text, t.accent_text) } else { (t.separator_strong, t.label) };
    if !response.has_focus() {
        ui.painter().rect_stroke(rect, radius, egui::Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    }
    crate::icons::glyph(ui.painter(), rect.left_center() + Vec2::new(20.0, 0.0), ph::CLOCK, 14.0, color);
    ui.painter().text(
        rect.left_center() + Vec2::new(36.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        egui::FontId::new(13.0, crate::theme::semibold()),
        color,
    );
    response.clicked()
}
