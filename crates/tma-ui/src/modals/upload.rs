//! The upload dialog: gather files and folders by picking or dropping them,
//! check the list, then upload them together into the folder named in the header.

use std::collections::HashSet;

use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Align2, CornerRadius, FontId, Layout, Rect, RichText, Sense, Stroke, Ui, UiBuilder, Vec2};
use tma_client::UploadFile;

use super::Outcome;
use crate::icons::{self, ph};
use crate::platform::Picked;
use crate::theme::{Tokens, Weight};
use crate::widgets;

/// Rows shown at once; the list scrolls beyond them.
const LIST_ROWS: f32 = 7.0;
const ROW: f32 = 34.0;
/// Fits "Choose folder", the longer of the two; a button that has to grow is off centre.
const PICK_WIDTH: f32 = 144.0;

/// Where a staged file lands, relative to the open folder ("Photos/2026/a.jpg").
pub fn shown_path(file: &UploadFile) -> String {
    match &file.relative_dir {
        Some(dir) if !dir.is_empty() => format!("{dir}/{}", file.name),
        _ => file.name.clone(),
    }
}

/// Add newly picked files, skipping any already in the list at the same path.
pub fn add(staged: &mut Picked, picked: Picked) {
    let mut seen: HashSet<String> = staged.files.iter().map(shown_path).collect();
    staged.files.extend(picked.files.into_iter().filter(|f| seen.insert(shown_path(f))));
    let known: HashSet<(String, String)> = staged.left_out.iter().cloned().collect();
    staged.left_out.extend(picked.left_out.into_iter().filter(|item| !known.contains(item)));
}

/// Whether the server's limit (`max`, 0 for none) refuses this file.
fn too_large(file: &UploadFile, max: i64) -> bool {
    max > 0 && file.size as i64 > max
}

/// What the list adds up to: files that can go, their bytes, and those over the limit.
pub fn totals(staged: &[UploadFile], max: i64) -> (usize, u64, usize) {
    let over = staged.iter().filter(|f| too_large(f, max)).count();
    let bytes = staged.iter().filter(|f| !too_large(f, max)).map(|f| f.size).sum();
    (staged.len() - over, bytes, over)
}

fn dashed_border(ui: &Ui, rect: Rect, stroke: Stroke) {
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
    ui.painter().extend(egui::Shape::dashed_line(&corners, stroke, 6.0, 4.0));
}

/// A picker button of a given width, so a pair centres without measuring.
fn pick(ui: &mut Ui, width: f32, icon: &str, label: &str) -> bool {
    ui.add(widgets::Button::secondary(format!("{icon}  {label}")).min_width(width)).clicked()
}

/// The drop zone, tall and explanatory while the list is empty, a strip after.
fn zone(ui: &mut Ui, empty: bool, outcome: &mut Option<Outcome>) {
    let t = widgets::tokens(ui);
    let hovering = ui.input(|i| !i.raw.hovered_files.is_empty());
    let height = if empty { 190.0 } else { 52.0 };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    let active = hovering || response.hovered();
    let rest = if hovering { t.accent_fill } else { t.fill_quaternary };
    let skin = widgets::Skin { rest, selected: None, ..widgets::Skin::choice(&t, true) };
    widgets::surface(ui, &response, rect, crate::theme::RADIUS_MD, "Choose files to upload", skin);
    dashed_border(ui, rect.shrink(1.0), Stroke::new(1.5, if active { t.accent_text } else { t.separator_strong }));
    if empty {
        let top = rect.center_top();
        ui.painter().circle_filled(top + Vec2::new(0.0, 44.0), 24.0, t.accent_fill);
        crate::icons::glyph(ui.painter(), top + Vec2::new(0.0, 44.0), ph::CLOUD_ARROW_UP, 24.0, t.accent_text);
        let title = FontId::new(14.0, crate::theme::semibold());
        ui.painter().text(
            top + Vec2::new(0.0, 88.0),
            Align2::CENTER_CENTER,
            "Drop files or folders here",
            title,
            t.label,
        );
        let note = "or choose them from your computer";
        ui.painter().text(
            top + Vec2::new(0.0, 108.0),
            Align2::CENTER_CENTER,
            note,
            FontId::proportional(12.0),
            t.label_tertiary,
        );
        let width = PICK_WIDTH.min((rect.width() - 24.0) / 2.0);
        let row = Rect::from_center_size(top + Vec2::new(0.0, 150.0), Vec2::new(width * 2.0 + 8.0, 32.0));
        // A child that takes no room: the zone already did, and what follows goes below it.
        let mut child = ui.new_child(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)));
        child.spacing_mut().item_spacing.x = 8.0;
        pickers(&mut child, width, outcome);
    } else {
        let inner = rect.shrink2(Vec2::new(14.0, 10.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
        // A phone has no room for the words beside the buttons, and nothing to drop.
        let words = if rect.width() < 400.0 { "Add" } else { "Drop more here, or add" };
        if rect.width() >= 280.0 {
            let more = format!("{}  {words}", ph::PLUS);
            child.label(RichText::new(more).size(13.0).color(t.label_secondary));
        }
        child.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if widgets::secondary(ui, format!("{}  Folder", ph::FOLDER)).clicked() {
                *outcome = Some(Outcome::Pick(true));
            }
            if widgets::secondary(ui, format!("{}  Files", ph::FILE)).clicked() {
                *outcome = Some(Outcome::Pick(false));
            }
        });
    }
    // The buttons inside claim their own clicks; a click anywhere else picks files.
    if response.clicked() && outcome.is_none() {
        *outcome = Some(Outcome::Pick(false));
    }
}

fn pickers(ui: &mut Ui, width: f32, outcome: &mut Option<Outcome>) {
    // On the narrowest phones the line above them has to say what they do.
    let (files, folder) = if width < PICK_WIDTH { ("Files", "Folder") } else { ("Choose files", "Choose folder") };
    if pick(ui, width, ph::FILE, files) {
        *outcome = Some(Outcome::Pick(false));
    }
    if pick(ui, width, ph::FOLDER, folder) {
        *outcome = Some(Outcome::Pick(true));
    }
}

/// One file: its type's icon, the folders it lands in greyed before its name,
/// its size (red when over the limit) and a remove button.
fn row(ui: &mut Ui, t: &Tokens, file: &UploadFile, max: i64) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW), Sense::hover());
    if response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(crate::theme::RADIUS_SM), t.fill_quaternary);
    }
    let icon = Rect::from_center_size(rect.left_center() + Vec2::new(18.0, 0.0), Vec2::splat(20.0));
    icons::file(ui.painter(), icon, t, &file.name, None);
    let over = too_large(file, max);
    let size = tma_core::format::file_size(file.size as i64);
    let size_font = FontId::proportional(12.0);
    let size_galley =
        ui.painter().layout_no_wrap(size, size_font, if over { t.destructive_text } else { t.label_tertiary });
    let right = rect.right() - 40.0;
    ui.painter().galley(
        egui::pos2(right - size_galley.size().x, rect.center().y - size_galley.size().y / 2.0),
        size_galley.clone(),
        t.label,
    );
    let mut job = LayoutJob::default();
    if let Some(dir) = file.relative_dir.as_deref().filter(|d| !d.is_empty()) {
        job.append(&format!("{dir}/"), 0.0, TextFormat::simple(FontId::proportional(13.0), t.label_tertiary));
    }
    job.append(&file.name, 0.0, TextFormat::simple(FontId::proportional(13.0), t.label));
    job.wrap = egui::text::TextWrapping::truncate_at_width(right - size_galley.size().x - 12.0 - (rect.left() + 36.0));
    let name = ui.painter().layout_job(job);
    ui.painter().galley(egui::pos2(rect.left() + 36.0, rect.center().y - name.size().y / 2.0), name, t.label);
    if over {
        let limit = tma_core::format::file_size(max);
        response.on_hover_text(format!("Larger than the {limit} upload limit; it will be skipped"));
    }
    let remove = Rect::from_center_size(egui::pos2(rect.right() - 16.0, rect.center().y), Vec2::splat(28.0));
    ui.put(remove, widgets::IconButton::new(ph::X, "Remove")).clicked()
}

fn list(ui: &mut Ui, staged: &mut Vec<UploadFile>, max: i64) {
    let t = widgets::tokens(ui);
    let mut remove = None;
    egui::Frame::new()
        .fill(t.surface_raised)
        .stroke(Stroke::new(1.0, t.separator))
        .corner_radius(CornerRadius::same(crate::theme::RADIUS_MD))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            // Only the rows in view are laid out, so a dropped folder of thousands stays smooth.
            egui::ScrollArea::vertical().max_height(ROW * LIST_ROWS).auto_shrink([false, true]).show_rows(
                ui,
                ROW,
                staged.len(),
                |ui, range| {
                    for index in range {
                        if row(ui, &t, &staged[index], max) {
                            remove = Some(index);
                        }
                    }
                },
            );
        });
    if let Some(index) = remove {
        staged.remove(index);
    }
}

/// Totals on the left, the buttons on the right.
fn footer(ui: &mut Ui, staged: &mut Vec<UploadFile>, max: i64, outcome: &mut Option<Outcome>) {
    let t = widgets::tokens(ui);
    let (count, bytes, over) = totals(staged, max);
    ui.add_space(12.0);
    let words = |ui: &mut Ui| {
        if !staged.is_empty() {
            let files = if count == 1 { "1 file".to_string() } else { format!("{count} files") };
            let summary = format!("{files} · {}", tma_core::format::file_size(bytes as i64));
            ui.label(RichText::new(summary).size(13.0).semibold().color(t.label_secondary));
            if over > 0 {
                ui.label(RichText::new(format!("· {over} too large")).size(13.0).color(t.destructive_text));
            }
            if widgets::ghost(ui, RichText::new("Clear").size(13.0).color(t.accent_text)).clicked() {
                staged.clear();
            }
        }
    };
    widgets::dialog_footer_with(ui, words, |ui| {
        let label = match count {
            0 => "Upload".to_string(),
            1 => "Upload 1 file".to_string(),
            n => format!("Upload {n} files"),
        };
        if widgets::primary_enabled(ui, count > 0, label).clicked() {
            *outcome = Some(Outcome::Upload);
        }
        if widgets::secondary(ui, "Cancel").clicked() {
            *outcome = Some(Outcome::Close);
        }
    });
}

/// Says before anything is sent that part of what was picked will be missing.
fn left_out_note(ui: &mut Ui, count: usize) {
    let t = widgets::tokens(ui);
    let items = crate::files::items_label(count);
    let note = format!("{}  {items} will be left out. The reasons are listed after the upload.", ph::WARNING);
    ui.add_space(8.0);
    ui.label(RichText::new(note).size(13.0).color(t.warning_text));
}

pub(super) fn body(ui: &mut Ui, staged: &mut Picked, max: i64, outcome: &mut Option<Outcome>) {
    zone(ui, staged.files.is_empty(), outcome);
    if !staged.files.is_empty() {
        ui.add_space(10.0);
        list(ui, &mut staged.files, max);
    }
    if !staged.left_out.is_empty() {
        left_out_note(ui, staged.left_out.len());
    }
    footer(ui, &mut staged.files, max, outcome);
    // Emptying the list drops the pick, so nothing is left to report about it.
    if staged.files.is_empty() {
        staged.left_out.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, dir: Option<&str>) -> UploadFile {
        UploadFile {
            name: name.into(),
            size: 1,
            source: tma_client::Source::Bytes(bytes::Bytes::new()),
            modified_ms: None,
            relative_dir: dir.map(String::from),
        }
    }

    #[test]
    fn picking_again_does_not_duplicate() {
        let link = || vec![("Photos/link".to_string(), "Links are not followed".to_string())];
        let mut staged = Picked { files: vec![file("a.txt", None)], left_out: link() };
        let again = vec![file("a.txt", None), file("a.txt", Some("Photos")), file("b.txt", None)];
        add(&mut staged, Picked { files: again, left_out: link() });
        assert_eq!(staged.left_out, link());
        let paths: Vec<String> = staged.files.iter().map(shown_path).collect();
        assert_eq!(paths, ["a.txt", "Photos/a.txt", "b.txt"]);
    }

    #[test]
    fn files_over_the_limit_are_counted_apart() {
        let mut big = file("big.iso", None);
        big.size = 50;
        let staged = vec![file("a.txt", None), big];
        assert_eq!(totals(&staged, 10), (1, 1, 1));
        assert_eq!(totals(&staged, 0), (2, 51, 0));
    }
}
