//! The signed-in frame: sidebar, header (search, upload, account) and the
//! section in the middle, plus dropped files, transfers and dialogs. Phones and
//! tablets get a tab bar and compact header instead (`mobile`).

use egui::{Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, RichText, Sense, Stroke, Vec2};

use crate::app::{App, Screen, Section};
use crate::files::{Action, Place, run_action};
use crate::icons::{self, ph};
use crate::theme::{self, ThemeChoice, Weight};
use crate::widgets::{self, Skin};

mod mobile;

/// Switch section, opening its listing.
pub fn navigate(app: &mut App, section: Section, place: Place) {
    let prefs = app.prefs.clone();
    let Screen::Main(main) = &mut app.screen else { return };
    main.section = section;
    let (client, generation) = (main.client.clone(), main.generation);
    match section {
        Section::Files | Section::Shared | Section::Starred | Section::Trash | Section::Search => {
            main.browser.open(place, Vec::new(), &app.tasks, &client, generation, &prefs);
        }
        Section::Dashboard => crate::dashboard::load(&app.tasks, &client, generation),
        Section::Settings => crate::settings::opened(main, &app.tasks),
    }
}

const SIDEBAR_WIDTH: f32 = 208.0;

/// A sidebar row: the active one is tinted and set in the accent colour.
fn nav_item(ui: &mut egui::Ui, icon: &str, label: &str, active: bool) -> bool {
    let t = widgets::tokens(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    // Tints fade in and out rather than switching, so moving along the list feels fluid.
    let picked = widgets::ease(ui, response.id.with("active"), active, widgets::SNAP);
    let skin = Skin { rest: theme::mix(Color32::TRANSPARENT, t.accent_fill, picked), ..Skin::choice(&t, active) };
    let feel = widgets::surface(ui, &response, rect, theme::RADIUS_SM, label, skin);
    let resting = theme::mix(t.label_secondary, t.label, feel.hover);
    let (icon_color, text_color) =
        (theme::mix(t.label_tertiary, t.accent_text, picked), theme::mix(resting, t.accent_text, picked));
    crate::icons::glyph(ui.painter(), rect.left_center() + Vec2::new(19.0, 0.0), icon, 18.0, icon_color);
    let font = FontId::new(14.0, if active { theme::semibold() } else { egui::FontFamily::Proportional });
    ui.painter().text(rect.left_center() + Vec2::new(38.0, 0.0), Align2::LEFT_CENTER, label, font, text_color);
    response.clicked()
}

fn sidebar(app: &mut App, root: &mut egui::Ui) {
    let t = app.t;
    let mut go = None;
    let mut to_updates = false;
    let mut page = None;
    let desktop = app.host.kind() == crate::host::HostKind::Desktop;
    let host_title = app.host.settings_title();
    let Screen::Main(main) = &mut app.screen else { return };
    egui::Panel::left("sidebar")
        .exact_size(SIDEBAR_WIDTH)
        .resizable(false)
        .show_separator_line(false)
        .frame(egui::Frame::new().fill(t.canvas))
        .show(root, |ui| {
            // A hairline on the right edge only, as in the web app.
            let edge = ui.max_rect();
            ui.painter().vline(edge.right() - 0.5, edge.y_range(), Stroke::new(1.0, t.separator));
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::Frame::new().inner_margin(Margin::symmetric(13, 13)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                    icons::logo(ui.painter(), rect, &t);
                    ui.add_space(2.0);
                    ui.label(RichText::new("TMA Cloud").size(18.0).semibold().color(t.label));
                });
            });
            let section = main.section;
            // Settings takes the sidebar over, so its pages need no column of their own.
            if section == Section::Settings {
                egui::Frame::new().inner_margin(Margin::symmetric(10, 0)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if nav_item(ui, ph::ARROW_LEFT, "Back to files", false) {
                        go = Some((Section::Files, Place::Folder));
                    }
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(RichText::new("Settings").size(12.0).semibold().color(t.label_tertiary));
                    });
                    ui.add_space(4.0);
                    for (p, icon, label) in crate::settings::pages(main, host_title) {
                        if nav_item(ui, icon, label, main.settings.page == p) {
                            page = Some(p);
                        }
                    }
                });
            } else {
                egui::Frame::new().inner_margin(Margin::symmetric(10, 0)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (sec, place, icon, label) in [
                        (Section::Dashboard, Place::Folder, ph::HOUSE, "Dashboard"),
                        (Section::Files, Place::Folder, ph::FOLDER_OPEN, "My Files"),
                        (Section::Shared, Place::Shared, ph::SHARE_NETWORK, "Shared"),
                        (Section::Starred, Place::Starred, ph::STAR, "Starred"),
                        (Section::Trash, Place::Trash, ph::TRASH, "Trash"),
                    ] {
                        if nav_item(ui, icon, label, section == sec) {
                            go = Some((sec, place));
                        }
                    }
                });
            }
            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                if section != Section::Settings {
                    egui::Frame::new().inner_margin(Margin::same(10)).show(ui, |ui| {
                        if nav_item(ui, ph::GEAR_SIX, "Settings", false) {
                            go = Some((Section::Settings, Place::Folder));
                        }
                    });
                    let line = ui.available_rect_before_wrap();
                    ui.painter().hline(line.x_range(), line.bottom(), Stroke::new(1.0, t.separator));
                }
                let newer = match (&main.settings.versions, &main.settings.latest) {
                    (Some(current), Some(latest)) => crate::settings::updates::available(current, latest, desktop),
                    _ => Vec::new(),
                };
                if !newer.is_empty() {
                    egui::Frame::new().inner_margin(Margin::same(10)).show(ui, |ui| {
                        to_updates = update_card(ui, &newer);
                    });
                }
            });
        });
    if let Some(p) = page
        && let Screen::Main(main) = &mut app.screen
    {
        crate::settings::switch_to(main, p, &app.tasks);
    }
    if let Some((section, place)) = go {
        navigate(app, section, place);
    }
    if to_updates && let Screen::Main(main) = &mut app.screen {
        main.settings.page = crate::settings::Page::Updates;
        navigate(app, Section::Settings, Place::Folder);
    }
}

/// The sidebar's notice that newer releases exist, as the web app had; it opens Updates.
fn update_card(ui: &mut egui::Ui, newer: &[(&str, String)]) -> bool {
    let t = widgets::tokens(ui);
    // The text's height is known up front, so the card can be drawn under it in the state it is in.
    let height = 40.0 + 20.0 * newer.len() as f32;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    let skin = Skin { selected: None, ..Skin::choice(&t, true) };
    widgets::surface(ui, &response, rect, theme::RADIUS_MD, "Updates available", skin);
    let line = |at: f32, text: String, font: FontId, color: Color32| {
        ui.painter().text(rect.left_top() + Vec2::new(10.0, at), Align2::LEFT_CENTER, text, font, color);
    };
    let title = format!("{}  Updates available", ph::ARROW_CIRCLE_UP);
    line(20.0, title, FontId::new(14.0, theme::semibold()), t.accent_text);
    for (i, (name, version)) in newer.iter().enumerate() {
        let at = 42.0 + 20.0 * i as f32;
        line(at, format!("{name} → {version}"), FontId::proportional(12.0), t.label_secondary);
    }
    response.on_hover_text("See Updates in Settings").clicked()
}

/// A round, borderless icon button for the header.
fn round_icon(ui: &mut egui::Ui, icon: &str, tip: &str) -> egui::Response {
    ui.add(widgets::IconButton::new(icon, tip).large().round())
}

fn header(app: &mut App, root: &mut egui::Ui) {
    let t = app.t;
    let mut search = None;
    let mut sign_out = false;
    let mut upload = None;
    let Screen::Main(main) = &mut app.screen else { return };
    egui::Panel::top("header")
        .exact_size(52.0)
        .show_separator_line(false)
        .frame(egui::Frame::new().fill(t.canvas).inner_margin(Margin::symmetric(20, 10)))
        .show(root, |ui| {
            ui.horizontal_centered(|ui| {
                let menu_tip = if app.prefs.sidebar_hidden { "Show sidebar" } else { "Hide sidebar" };
                if round_icon(ui, ph::LIST, menu_tip).clicked() {
                    app.prefs.sidebar_hidden = !app.prefs.sidebar_hidden;
                }
                ui.add_space(4.0);
                // The buttons on the right are placed first; the search box takes the room left.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let name =
                        main.user.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| main.user.email.clone());
                    let (name_font, email_font) = (FontId::new(12.0, theme::semibold()), FontId::proportional(12.0));
                    let measure =
                        |s: &str, font: FontId| ui.painter().layout_no_wrap(s.to_string(), font, t.label).size().x;
                    let text_width =
                        measure(&name, name_font.clone()).max(measure(&main.user.email, email_font.clone()));
                    // Fits the name and email; a very long one ends in "…" rather than crowding the search box.
                    let width = (text_width + 64.0).clamp(170.0, 260.0);
                    let (rect, menu) = ui.allocate_exact_size(Vec2::new(width, 36.0), Sense::click());
                    let account = format!("Account: {name}");
                    widgets::surface(ui, &menu, rect, rect.height() / 2.0, &account, Skin::plain(&t));
                    icons::avatar(ui.painter(), rect.left_center() + Vec2::new(17.0, 0.0), 13.0, &name, &t);
                    let (left, right) = (rect.left_center() + Vec2::new(36.0, 0.0), rect.max.x - 20.0);
                    widgets::line(ui, left - Vec2::new(0.0, 7.0), right, name, name_font, t.label);
                    let email = main.user.email.clone();
                    widgets::line(ui, left + Vec2::new(0.0, 8.0), right, email, email_font, t.label_tertiary);
                    crate::icons::glyph(
                        ui.painter(),
                        rect.right_center() - Vec2::new(10.0, 0.0),
                        ph::CARET_DOWN,
                        12.0,
                        t.label_tertiary,
                    );
                    // As wide as the account button and under its right edge, not the header's width.
                    egui::Popup::menu(&menu).align(egui::RectAlign::BOTTOM_END).width(rect.width()).show(|ui| {
                        sign_out = widgets::menu_row(ui, ph::SIGN_OUT, "Sign out", true);
                    });
                    if main.user.can(tma_core::Permission::Upload) {
                        ui.add_space(4.0);
                        if widgets::primary(ui, format!("{}  Upload", ph::UPLOAD_SIMPLE)).clicked() {
                            upload = Some(Action::OpenUpload);
                        }
                    }
                    ui.add_space(4.0);
                    let (icon, tip, next) = if t.dark {
                        (ph::SUN, "Light mode", ThemeChoice::Light)
                    } else {
                        (ph::MOON, "Dark mode", ThemeChoice::Dark)
                    };
                    if round_icon(ui, icon, tip).clicked() {
                        app.prefs.theme = next;
                    }
                    // The drive status is the first thing to go when the window is narrow.
                    if ui.available_width() > 320.0 {
                        app.host.header_status(ui);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let hint = format!("{}  Search files and folders", ph::MAGNIFYING_GLASS);
                        let width = (ui.available_width() - 16.0).clamp(120.0, 260.0);
                        let (r, query) = widgets::search_field(ui, &mut main.search, &hint, width, &t);
                        if query.is_some() {
                            search = query;
                        }
                        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
                            r.request_focus();
                        }
                    });
                });
            });
        });
    if let Some(q) = search {
        navigate(app, Section::Search, Place::Search(q));
    }
    if let Some(action) = upload {
        run_action(app, action);
    }
    if sign_out {
        app.sign_out();
    }
}

/// Shown everywhere but Settings while no bucket is connected, since every upload
/// and download fails until one is; only the first user gets the button to fix it.
fn storage_banner(app: &mut App, ui: &mut egui::Ui) {
    let t = app.t;
    let Screen::Main(main) = &mut app.screen else { return };
    if main.instance.storage_configured
        || main.section == Section::Settings
        || main.instance.max_upload == 0 && !main.instance.is_first_user
    {
        return;
    }
    let mut set_up = false;
    egui::Frame::new()
        .fill(t.warning.gamma_multiply(0.15))
        .corner_radius(theme::RADIUS_MD)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            let first = main.instance.is_first_user;
            let words = |ui: &mut egui::Ui| {
                ui.label(RichText::new(ph::WARNING).color(t.warning_text));
                let text = if first {
                    "Connect a storage bucket before anyone can upload or open files."
                } else {
                    "Storage is not set up yet, so files cannot be uploaded or opened. Ask your administrator to connect a bucket."
                };
                ui.label(RichText::new(text).color(t.warning_text));
            };
            let mut button = |ui: &mut egui::Ui| set_up = widgets::secondary(ui, "Set up storage").clicked();
            // Both fit on one row from here on.
            if first && ui.available_width() >= 620.0 {
                ui.horizontal(|ui| widgets::row_with_end(ui, button, words));
            } else {
                ui.horizontal_wrapped(words);
                if first {
                    button(ui);
                }
            }
        });
    ui.add_space(8.0);
    if set_up {
        main.section = Section::Settings;
        main.settings.page = crate::settings::Page::Storage;
        crate::settings::opened(main, &app.tasks);
    }
}

/// The search box shows the search on screen: leaving it empties the box and
/// Back to it fills it again, while text not yet sent stays where it is.
fn follow_search(ctx: &egui::Context, main: &mut crate::app::Main) {
    let shown = match (main.section, &main.browser.place) {
        (Section::Dashboard | Section::Settings, _) => None,
        (_, Place::Search(q)) => Some(q.clone()),
        _ => None,
    };
    let key = egui::Id::unique("shown-search");
    if ctx.data(|d| d.get_temp::<Option<String>>(key)).flatten() != shown {
        main.search = shown.clone().unwrap_or_default();
        ctx.data_mut(|d| d.insert_temp(key, shown));
    }
}

pub fn show(app: &mut App, root: &mut egui::Ui) {
    let ctx = &root.ctx().clone();
    if let Screen::Main(main) = &mut app.screen {
        follow_search(ctx, main);
        // Looked at first: Escape closes a menu of the header or the bar before the listing is drawn.
        main.browser.menu_open = egui::Popup::is_any_open(ctx);
    }
    let phone = widgets::mobile(ctx);
    if phone {
        mobile::tab_bar(app, root);
        mobile::top_bar(app, root);
    } else {
        if !app.prefs.sidebar_hidden {
            sidebar(app, root);
        }
        header(app, root);
    }
    let dropped = ctx.input(|i| i.raw.dropped_files.clone());
    if !dropped.is_empty() {
        app.tasks.run(crate::platform::dropped(dropped), crate::files::stage_files);
    }
    let can_upload = matches!(&app.screen, Screen::Main(main) if main.user.can(tma_core::Permission::Upload));
    let hovering_files = can_upload && ctx.input(|i| !i.raw.hovered_files.is_empty());
    let t = app.t;
    let margin = if phone {
        Margin { left: 12, right: 12, top: 8, bottom: 8 }
    } else {
        Margin { left: 26, right: 26, top: 28, bottom: 12 }
    };
    egui::CentralPanel::default().frame(egui::Frame::new().fill(t.canvas).inner_margin(margin)).show(root, |ui| {
        storage_banner(app, ui);
        let section = match &app.screen {
            Screen::Main(main) => main.section,
            _ => return,
        };
        match section {
            Section::Dashboard => crate::dashboard::show(app, ui),
            Section::Settings => crate::settings::show(app, ui),
            _ => crate::files::show(app, ui),
        }
        if hovering_files {
            let rect = ui.max_rect();
            ui.painter().rect(
                rect,
                CornerRadius::same(theme::RADIUS_LG),
                t.accent_fill,
                Stroke::new(2.0, t.accent_text),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                format!("{}  Drop to upload", ph::UPLOAD_SIMPLE),
                FontId::proportional(18.0),
                t.accent_text,
            );
        }
    });
    let Screen::Main(main) = &mut app.screen else { return };
    crate::transfers::pump(main, &app.tasks);
    crate::transfers::show(main, ctx);
    crate::modals::show(app, ctx);
    crate::settings::modals(app, ctx);
}
