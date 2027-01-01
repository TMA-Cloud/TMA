//! The right-click menu for the selected items, in the web app's order:
//! sharing and downloads, then starring, the clipboard, details and delete.

use egui::{RichText, Ui};
use tma_core::Permission;
use tma_core::api::FileItem;

use super::Place;
use super::actions::Action;
use crate::app::Main;
use crate::icons::ph;
use crate::theme::Weight;
use crate::widgets;

/// A small grey heading over a group of menu rows.
pub(super) fn heading(ui: &mut Ui, text: &str) {
    let t = widgets::tokens(ui);
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.label(RichText::new(text).size(12.0).semibold().color(t.label_tertiary));
    });
    ui.add_space(2.0);
}

pub(super) fn context_menu(main: &Main, ui: &mut Ui, items: &[FileItem], desktop: bool, actions: &mut Vec<Action>) {
    let t = widgets::tokens(ui);
    ui.set_min_width(210.0);
    ui.set_max_width(230.0);
    ui.spacing_mut().item_spacing.y = 1.0;
    let n = items.len();
    let title = format!("{} selected", super::items_label(n));
    // In line with the rows' icons.
    egui::Frame::new().inner_margin(egui::Margin { left: 8, right: 8, top: 4, bottom: 0 }).show(ui, |ui| {
        ui.label(RichText::new(title).size(12.0).medium().color(t.label_tertiary));
    });
    ui.separator();
    let user = &main.user;
    let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
    let mut item = |ui: &mut Ui, icon: &str, label: &str, action: Action| {
        if widgets::menu_row(ui, icon, label, false) {
            actions.push(action);
        }
    };
    if main.browser.place == Place::Trash {
        if user.can(Permission::Restore) {
            item(ui, ph::ARROW_COUNTER_CLOCKWISE, "Restore", Action::Restore(ids.clone()));
        }
        if user.can(Permission::Purge) && widgets::menu_row(ui, ph::TRASH, "Delete forever", true) {
            actions.push(Action::DeleteForever(ids));
        }
        return;
    }
    let single = items.first().filter(|_| n == 1).cloned();
    if let Some(first) = single.clone() {
        item(ui, ph::ARROW_SQUARE_OUT, "Open", Action::Open(first.clone()));
        if desktop && super::open::is_image(&first) && user.can(Permission::Download) {
            item(ui, ph::EYE, "Preview", Action::Preview(first.clone()));
        }
        if matches!(main.browser.place, Place::Search(_) | Place::Starred | Place::Shared) {
            item(ui, ph::FOLDER_OPEN, "Show in folder", Action::OpenLocation(first.clone()));
        }
    }
    if user.can(Permission::Share) {
        item(ui, ph::SHARE_NETWORK, "Share", Action::Share(items.to_vec()));
        if items.iter().any(super::is_shared) {
            item(
                ui,
                ph::LINK,
                "Copy link",
                Action::CopyLinks(items.iter().filter(|i| super::is_shared(i)).map(|i| i.id.clone()).collect()),
            );
        }
        if main.browser.in_shared_folder() && !items.iter().any(super::is_shared) {
            item(ui, ph::LINK_SIMPLE, "Link to folder share", Action::LinkToFolderShare(ids.clone()));
        }
    }
    if user.can(Permission::Download) {
        item(ui, ph::DOWNLOAD_SIMPLE, "Download", Action::Download(items.to_vec()));
    }
    if user.can(Permission::Edit) {
        let all_starred = items.iter().all(|i| i.starred);
        let label = if all_starred { "Remove from Starred" } else { "Add to Starred" };
        item(ui, ph::STAR, label, Action::Star(ids.clone(), !all_starred));
    }
    // On the desktop, Copy also puts the files on the system clipboard for other apps.
    if user.can(Permission::Upload) || (desktop && user.can(Permission::Download)) {
        item(ui, ph::COPY, "Copy", Action::Clip(ids.clone(), false));
    }
    if user.can(Permission::Edit) && main.browser.place == Place::Folder {
        item(ui, ph::SCISSORS, "Cut", Action::Clip(ids.clone(), true));
    }
    if let Some(first) = single.clone() {
        item(ui, ph::INFO, "Get info", Action::Info(first));
    }
    if let Some(first) = single.filter(|_| user.can(Permission::Edit)) {
        item(ui, ph::PENCIL_SIMPLE, "Rename", Action::Rename(first));
    }
    if user.can(Permission::Delete) && widgets::menu_row(ui, ph::TRASH, "Delete", true) {
        actions.push(Action::Trash(items.to_vec()));
    }
}

/// The right-click menu on empty space: what the open place itself can do.
pub(super) fn background_menu(main: &Main, ui: &mut Ui, actions: &mut Vec<Action>) {
    ui.set_min_width(210.0);
    ui.set_max_width(230.0);
    ui.spacing_mut().item_spacing.y = 1.0;
    let b = &main.browser;
    let paste = super::paste::can_paste(&main.user, b);
    let upload = b.place == Place::Folder && main.user.can(Permission::Upload);
    if paste && widgets::menu_row(ui, ph::CLIPBOARD_TEXT, "Paste", false) {
        actions.push(Action::Paste);
    }
    if upload {
        if widgets::menu_row(ui, ph::FOLDER_PLUS, "New folder", false) {
            actions.push(Action::NewFolder);
        }
        if widgets::menu_row(ui, ph::UPLOAD_SIMPLE, "Upload", false) {
            actions.push(Action::OpenUpload);
        }
    }
    if paste || upload {
        ui.separator();
    }
    if widgets::menu_row(ui, ph::ARROWS_CLOCKWISE, "Refresh", false) {
        actions.push(Action::Refresh);
    }
}
