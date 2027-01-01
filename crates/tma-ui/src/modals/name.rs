//! New Folder and Rename: one name field, pre-selected the way file managers do,
//! checked as it is typed so a clash or a bad character shows before sending.

use std::sync::Arc;

use egui::text::{CCursor, CCursorRange};
use egui::{Id, Key, RichText, Ui};
use tma_client::ApiResult;
use tma_core::api::FileItem;

use super::{Modal, Outcome, dialog_with};
use crate::app::{App, Main, Screen};
use crate::icons::ph;
use crate::toast::Toasts;
use crate::widgets;

/// Which dialog sent a name: its answer may come when another one, even for the same item, is open.
pub(super) type Asking = Arc<()>;

/// A name being typed, kept until the server takes it.
pub struct Name {
    text: String,
    /// Not drawn yet: the name is selected on the first frame.
    fresh: bool,
    /// Sent, and no answer yet.
    busy: bool,
    /// Why the server refused it; gone once the name changes.
    refused: Option<String>,
    asking: Asking,
}

impl Name {
    pub(super) fn new(text: String) -> Self {
        Self { text, fresh: true, busy: false, refused: None, asking: Asking::default() }
    }

    fn refuse(&mut self, why: String) {
        (self.busy, self.refused) = (false, Some(why));
    }
}

/// The name field; true when Enter submits it. While `fresh`, the field takes the
/// focus and then has its first `selected` characters selected, so typing replaces them.
fn field(ui: &mut Ui, id: &str, name: &mut Name, selected: usize, problem: Option<&str>) -> bool {
    let t = widgets::tokens(ui);
    let Name { text, fresh, busy, refused, .. } = name;
    let id = Id::unique(id);
    // The Enter that opened the dialog is still there to be read in its first frame.
    let opening = *fresh;
    // Focus first: a field that just gained focus moves its cursor, so the
    // selection is set on the next frame, once the focus has settled.
    if *fresh {
        if ui.memory(|m| m.has_focus(id)) {
            let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(selected))));
            state.store(ui.ctx(), id);
            *fresh = false;
        } else {
            ui.memory_mut(|m| m.request_focus(id));
        }
        ui.ctx().request_repaint();
    }
    // Read before the field runs: on Enter it gives up its focus at once.
    let enter = !opening && ui.memory(|m| m.has_focus(id)) && widgets::new_enter(ui);
    let edit = egui::TextEdit::singleline(text)
        .id(id)
        .interactive(!*busy)
        .desired_width(f32::INFINITY)
        .margin(egui::Margin::symmetric(10, 8))
        .font(egui::FontId::proportional(14.0));
    let response = widgets::bordered_field(ui, edit);
    if response.changed() {
        *refused = None;
    }
    // The field takes the keyboard back when nothing has it, but Tab may leave for the buttons.
    if !*busy && ui.memory(|m| m.focused().is_none()) && !ui.input(|i| i.key_pressed(Key::Tab)) {
        response.request_focus();
    }
    // The line under the field keeps its height, so the dialog does not jump as a problem comes and goes.
    ui.add_space(4.0);
    let (text, color) = match problem.or(refused.as_deref()) {
        Some(problem) => (format!("{}  {problem}", ph::WARNING_CIRCLE), t.destructive_text),
        None => (String::new(), t.label_tertiary),
    };
    let line = egui::Vec2::new(ui.available_width(), 16.0);
    ui.allocate_ui_with_layout(line, egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).wrap());
    });
    enter
}

/// The two buttons; true when the main one is clicked or Enter pressed while it is enabled.
fn footer(ui: &mut Ui, label: &str, ok: bool, enter: bool, outcome: &mut Option<Outcome>) -> bool {
    let mut go = false;
    widgets::dialog_footer(ui, |ui| {
        go = (widgets::primary_enabled(ui, ok, label).clicked() || enter) && ok;
        if widgets::secondary(ui, "Cancel").clicked() {
            *outcome = Some(Outcome::Close);
        }
    });
    go
}

/// Where a new folder goes, for the dialog's subtitle.
pub(super) struct Place<'a> {
    pub name: &'a str,
    /// Names already in that folder, when its listing is open.
    pub taken: &'a [&'a str],
}

pub(super) fn new_folder(
    ctx: &egui::Context,
    name: &mut Name,
    parent: &Option<String>,
    place: &Place,
) -> Option<Outcome> {
    let mut outcome = None;
    let subtitle = format!("In {}", place.name);
    let close = dialog_with(ctx, "new-folder", 380.0, "New folder", &subtitle, |ui| {
        let problem = tma_core::names::name_problem(&name.text, place.taken.iter().copied());
        let selected = name.text.chars().count();
        let enter = field(ui, "new-folder-name", name, selected, problem);
        let ok = !name.busy && !name.text.trim().is_empty() && problem.is_none();
        if footer(ui, if name.busy { "Creating…" } else { "Create" }, ok, enter, &mut outcome) {
            name.busy = true;
            outcome = Some(Outcome::CreateFolder(name.text.trim().to_string(), parent.clone(), name.asking.clone()));
        }
    });
    if close && outcome.is_none() { Some(Outcome::Close) } else { outcome }
}

pub(super) fn rename(
    ctx: &egui::Context,
    item: &FileItem,
    name: &mut Name,
    hide_ext: bool,
    taken: &[&str],
) -> Option<Outcome> {
    let mut outcome = None;
    let close = dialog_with(ctx, "rename", 400.0, "Rename", &item.name, |ui| {
        let full = if hide_ext && !item.is_folder() {
            tma_core::names::full_name_for_rename(name.text.trim(), &item.name)
        } else {
            name.text.trim().to_string()
        };
        let unchanged = full == item.name;
        // Only the item itself may keep its name; a change of case alone is a rename too.
        let others = taken.iter().copied().filter(|n| *n != item.name);
        let problem = if unchanged { None } else { tma_core::names::name_problem(&full, others) };
        // As in Explorer and Finder, the extension stays out of the selection.
        let stem = if item.is_folder() { name.text.as_str() } else { tma_core::names::split_ext(&name.text).0 };
        let selected = stem.chars().count();
        let enter = field(ui, "rename-name", name, selected, problem);
        let ok = !name.busy && !name.text.trim().is_empty() && problem.is_none();
        if footer(ui, if name.busy { "Renaming…" } else { "Rename" }, ok, enter, &mut outcome) {
            name.busy = !unchanged;
            let sent = Outcome::Rename(item.id.clone(), full, name.asking.clone());
            outcome = Some(if unchanged { Outcome::Close } else { sent });
        }
    });
    if close && outcome.is_none() { Some(Outcome::Close) } else { outcome }
}

pub(super) fn create(app: &mut App, name: String, parent: Option<String>, asking: Asking) {
    let Screen::Main(main) = &app.screen else { return };
    let (client, generation) = (main.client.clone(), main.generation);
    app.tasks.run(async move { client.create_folder(&name, parent.as_deref()).await }, move |app, result| {
        app.settle(generation, result, |main, toasts, result| {
            if let Some(folder) = answered(main, toasts, &asking, result) {
                toasts.success(format!("Created “{}”", folder.name));
            }
        });
    });
}

pub(super) fn send_rename(app: &mut App, id: String, name: String, asking: Asking) {
    let Screen::Main(main) = &app.screen else { return };
    let (client, generation) = (main.client.clone(), main.generation);
    app.tasks.run(async move { client.rename(&id, &name).await }, move |app, result| {
        app.settle(generation, result, |main, toasts, result| {
            let Some(item) = answered(main, toasts, &asking, result) else { return };
            if let Some(row) = main.browser.items.iter_mut().find(|i| i.id == item.id) {
                row.name = item.name;
            }
        });
    });
}

/// The answer to a new or changed name: taken closes the dialog that asked, refused leaves it open
/// to say why. With that dialog gone a refusal is a notice.
fn answered(main: &mut Main, toasts: &mut Toasts, asking: &Asking, result: ApiResult<FileItem>) -> Option<FileItem> {
    let waiting = match &mut main.modal {
        Some(Modal::NewFolder { name, .. } | Modal::Rename { name, .. }) if Arc::ptr_eq(&name.asking, asking) => {
            Some(name)
        }
        _ => None,
    };
    match (result, waiting) {
        (Ok(item), waiting) => {
            if waiting.is_some() {
                main.modal = None;
            }
            main.change_pending = true;
            return Some(item);
        }
        (Err(err), Some(name)) => name.refuse(err.message),
        (Err(err), None) => toasts.error(err.message),
    }
    None
}
