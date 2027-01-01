//! The home screen: counts, quick actions and recently opened files.

use egui::{Align2, CornerRadius, FontId, RichText, Sense, Stroke, Ui, Vec2};
use tma_client::Client;
use tma_core::Permission;
use tma_core::api::{FileItem, FileStats};

use crate::app::{App, Screen, Section};
use crate::files::{Action, Place, run_action};
use crate::icons::{self, ph};
use crate::tasks::Tasks;
use crate::theme::{self, Weight};
use crate::widgets;

#[derive(Default)]
pub struct Dashboard {
    pub stats: Option<FileStats>,
    pub recent: Vec<FileItem>,
    pub loaded: bool,
    /// The recent files could not be read.
    pub failed: bool,
}

pub fn load(tasks: &Tasks, client: &Client, generation: u64) {
    let c = client.clone();
    tasks.run(async move { (c.stats().await, c.recent(5).await) }, move |app, (stats, recent)| {
        let Some(main) = app.main_mut(generation) else { return };
        if let Ok(stats) = stats {
            main.dashboard.stats = Some(stats);
        }
        main.dashboard.failed = recent.is_err();
        if let Ok(recent) = recent {
            main.dashboard.recent = recent;
        }
        main.dashboard.loaded = true;
    });
}

fn card_shape(ui: &Ui, rect: egui::Rect) {
    let t = widgets::tokens(ui);
    ui.painter().rect(
        rect,
        CornerRadius::same(theme::RADIUS_LG),
        t.surface,
        Stroke::new(1.0, t.separator),
        egui::StrokeKind::Inside,
    );
}

fn stat(ui: &mut Ui, value: Option<i64>, label: &str, width: f32) {
    let t = widgets::tokens(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 78.0), Sense::hover());
    card_shape(ui, rect);
    let text = value.map(|v| v.to_string()).unwrap_or_else(|| "—".into());
    ui.painter().text(
        rect.left_top() + Vec2::new(18.0, 14.0),
        Align2::LEFT_TOP,
        text,
        FontId::new(28.0, theme::bold()),
        t.label,
    );
    ui.painter().text(
        rect.left_bottom() + Vec2::new(18.0, -14.0),
        Align2::LEFT_BOTTOM,
        label,
        FontId::proportional(12.0),
        t.label_tertiary,
    );
}

fn quick(ui: &mut Ui, icon: &str, color: egui::Color32, label: &str, width: f32) -> bool {
    let t = widgets::tokens(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 80.0), Sense::click());
    card_shape(ui, rect);
    widgets::surface(ui, &response, rect, theme::RADIUS_LG, label, widgets::Skin::plain(&t));
    ui.painter().text(
        rect.left_top() + Vec2::new(18.0, 18.0),
        Align2::LEFT_TOP,
        icon,
        FontId::proportional(18.0),
        color,
    );
    ui.painter().text(
        rect.left_bottom() + Vec2::new(18.0, -18.0),
        Align2::LEFT_BOTTOM,
        label,
        FontId::new(14.0, theme::semibold()),
        t.label,
    );
    response.clicked()
}

/// Four cards to a row, or two when four would be narrower than this.
const MIN_CARD: f32 = 120.0;
/// The column the dashboard sits in, centred in wider windows.
const CONTENT_WIDTH: f32 = 832.0;

fn card_width(ui: &Ui) -> f32 {
    let (room, gap) = (ui.available_width(), ui.spacing().item_spacing.x);
    let four = (room - 3.0 * gap) / 4.0;
    if four >= MIN_CARD { four } else { ((room - gap) / 2.0).max(MIN_CARD) }
}

fn section_title(ui: &mut Ui, text: &str) {
    let t = widgets::tokens(ui);
    ui.label(RichText::new(text).size(18.0).semibold().color(t.label));
    ui.add_space(4.0);
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let t = app.t;
    let mut actions: Vec<Action> = Vec::new();
    let mut go: Option<(Section, Place)> = None;
    let Screen::Main(main) = &mut app.screen else { return };
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let width = ui.available_width().min(CONTENT_WIDTH);
        let inset = (ui.available_width() - width) / 2.0;
        ui.horizontal(|ui| {
            ui.add_space(inset);
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);
                ui.add_space(8.0);
                ui.label(RichText::new("Welcome back").size(28.0).bold().color(t.label));
                ui.add_space(-6.0);
                ui.label(RichText::new("Here is where your files stand today.").size(14.0).color(t.label_secondary));
                ui.add_space(16.0);
                let card = card_width(ui);
                let s = main.dashboard.stats;
                ui.horizontal_wrapped(|ui| {
                    stat(ui, s.map(|s| s.total_files), "Files", card);
                    stat(ui, s.map(|s| s.total_folders), "Folders", card);
                    stat(ui, s.map(|s| s.shared_count), "Shared", card);
                    stat(ui, s.map(|s| s.starred_count), "Starred", card);
                });
                ui.add_space(18.0);
                section_title(ui, "Quick actions");
                ui.horizontal_wrapped(|ui| {
                    if main.user.can(Permission::Upload)
                        && quick(ui, ph::UPLOAD_SIMPLE, t.accent_text, "Upload files", card)
                    {
                        actions.push(Action::OpenUpload);
                    }
                    if main.user.can(Permission::Upload)
                        && quick(ui, ph::FOLDER_PLUS, t.positive_text, "New folder", card)
                    {
                        go = Some((Section::Files, Place::Folder));
                        actions.push(Action::NewFolder);
                    }
                    if quick(ui, ph::SHARE_NETWORK, t.accent_text, "Shared", card) {
                        go = Some((Section::Shared, Place::Shared));
                    }
                    if quick(ui, ph::STAR, t.warning, "Starred", card) {
                        go = Some((Section::Starred, Place::Starred));
                    }
                });
                ui.add_space(18.0);
                recent(main, ui, &t, &mut actions);
                ui.add_space(24.0);
            });
        });
    });
    if let Some((section, place)) = go {
        crate::shell::navigate(app, section, place);
    }
    for action in actions {
        run_action(app, action);
    }
}

fn recent(main: &crate::app::Main, ui: &mut Ui, t: &crate::theme::Tokens, actions: &mut Vec<Action>) {
    egui::Frame::new()
        .fill(t.surface)
        .stroke(Stroke::new(1.0, t.separator))
        .corner_radius(CornerRadius::same(theme::RADIUS_LG))
        .inner_margin(egui::Margin::same(20))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            section_title(ui, "Recent files");
            ui.add_space(4.0);
            if main.dashboard.failed && main.dashboard.recent.is_empty() {
                ui.label(RichText::new("Could not load your recent files.").size(13.0).color(t.destructive_text));
            } else if main.dashboard.loaded && main.dashboard.recent.is_empty() {
                ui.label(RichText::new("Files you open appear here.").size(13.0).color(t.label_tertiary));
            }
            if !main.dashboard.loaded {
                ui.spinner();
            }
            let now = jiff::Timestamp::now();
            for item in &main.dashboard.recent {
                let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 54.0), Sense::click());
                widgets::surface(ui, &response, rect, theme::RADIUS_MD, &item.name, widgets::Skin::plain(t));
                let opening = crate::files::opening::look(ui.ctx(), &item.id);
                let icon = egui::Rect::from_center_size(rect.left_center() + Vec2::new(21.0, 0.0), Vec2::splat(26.0));
                crate::files::opening::paint(ui.painter(), rect, theme::RADIUS_MD, icon, opening, t);
                let icon = crate::files::opening::icon_rect(icon, opening);
                icons::file(ui.painter(), icon, t, &item.name, item.mime_type.as_deref());
                let (left, right) = (rect.left_center() + Vec2::new(44.0, 0.0), rect.max.x - 12.0);
                let name = left - Vec2::new(0.0, 10.0);
                widgets::line(ui, name, right, item.name.clone(), FontId::new(14.0, theme::semibold()), t.label);
                let opened = opened_line(item, now, &main.user.id);
                let meta = format!("{}  ·  {opened}", item.size.map(tma_core::format::file_size).unwrap_or_default());
                let below = left + Vec2::new(0.0, 11.0);
                widgets::line(ui, below, right, meta, FontId::proportional(13.0), t.label_tertiary);
                if response.double_clicked() || response.clicked() {
                    actions.push(Action::Open(item.clone()));
                }
                let item = item.clone();
                response.context_menu(|ui| {
                    ui.set_width(200.0);
                    if widgets::menu_row(ui, ph::ARROW_SQUARE_OUT, "Open", false) {
                        actions.push(Action::Open(item.clone()));
                    }
                    if widgets::menu_row(ui, ph::FOLDER_OPEN, "Show in folder", false) {
                        actions.push(Action::OpenLocation(item.clone()));
                    }
                    if main.user.can(Permission::Download)
                        && widgets::menu_row(ui, ph::DOWNLOAD_SIMPLE, "Download", false)
                    {
                        actions.push(Action::Download(vec![item.clone()]));
                    }
                });
            }
        });
}

/// "Opened 2:18 AM by Sam Rivera": when, and which of the account's people
/// (the owner or a sub-user) opened it; "by you" for the one signed in.
fn opened_line(item: &FileItem, now: jiff::Timestamp, me: &str) -> String {
    let Some(at) = item.accessed_at else { return String::new() };
    let when = format!("Opened {}", tma_core::format::relative_date(at, now));
    match &item.opened_by {
        Some(o) if o.id == me => format!("{when} by you"),
        Some(o) if !o.name.is_empty() => format!("{when} by {}", o.name),
        _ => when,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tma_core::api::Opener;

    #[test]
    fn recent_files_say_who_opened_them() {
        let now = jiff::Timestamp::now();
        let mut item =
            FileItem { accessed_at: Some(now - jiff::SignedDuration::from_hours(24 * 30)), ..FileItem::default() };
        let when =
            format!("Opened {}", tma_core::format::relative_date(now - jiff::SignedDuration::from_hours(24 * 30), now));
        assert_eq!(opened_line(&item, now, "me"), when);
        item.opened_by = Some(Opener { id: "sub".into(), name: "Sam Rivera".into() });
        assert_eq!(opened_line(&item, now, "me"), format!("{when} by Sam Rivera"));
        assert_eq!(opened_line(&item, now, "sub"), format!("{when} by you"));
        item.accessed_at = None;
        assert_eq!(opened_line(&item, now, "me"), "");
    }
}
