//! What the user asked the browser to do. Views only record an `Action`; it
//! runs after the frame with the whole app at hand.

use tma_client::UploadFile;
use tma_core::Permission;
use tma_core::api::{FileItem, SortBy, SortOrder};

use super::{Clip, Place};
use crate::app::{App, Section};
use crate::modals::{Confirm, Modal};
use crate::platform::Picked;

#[derive(Debug, Clone)]
pub enum Action {
    Open(FileItem),
    /// Jump to a crumb: `None` is the root, `Some(i)` keeps the first `i + 1` crumbs.
    Crumb(Option<usize>),
    NewFolder,
    Rename(FileItem),
    Trash(Vec<FileItem>),
    Restore(Vec<String>),
    DeleteForever(Vec<String>),
    EmptyTrash,
    Star(Vec<String>, bool),
    Clip(Vec<String>, bool),
    Back,
    Forward,
    Paste,
    MoveTo(Vec<String>, Option<String>),
    /// Items dragged onto a folder: confirmed before they move.
    DropOnto(Vec<String>, String),
    Download(Vec<FileItem>),
    Share(Vec<FileItem>),
    Info(FileItem),
    /// Open the upload dialog.
    OpenUpload,
    /// Turn the touch selection mode on or off.
    SelectMode(bool),
    /// Show an image in the built-in viewer (the desktop app opens files in their own apps).
    Preview(FileItem),
    /// Copy the share links of shared items.
    CopyLinks(Vec<String>),
    /// Add items to the share of the folder they are in (no new link).
    LinkToFolderShare(Vec<String>),
    PickUpload,
    PickFolder,
    Refresh,
    LoadMore,
    Sort(SortBy),
    Order(SortOrder),
    Grid(bool),
    EditInApp(FileItem),
    OpenLocation(FileItem),
}

/// The items an action names: “Report.pdf” for one, "3 items" for more.
pub(super) fn subject(names: &[&str]) -> String {
    match names {
        [one] => format!("“{one}”"),
        _ => items_label(names.len()),
    }
}

/// "1 item", "3 items".
pub(crate) fn items_label(n: usize) -> String {
    tma_core::format::count(n, "item", "items")
}

pub(super) fn ids(items: &[FileItem]) -> Vec<String> {
    items.iter().map(|i| i.id.clone()).collect()
}

/// Whether this account may upload; says so when not, as dropping and pasting files cannot be hidden.
fn may_upload(app: &mut App) -> bool {
    let crate::app::Screen::Main(main) = &app.screen else { return false };
    let may = main.user.can(Permission::Upload);
    if !may {
        app.toasts.error("You don't have permission to upload files. Ask the account owner.");
    }
    may
}

const ANSWER_FIRST: &str = "Close the open dialog first, then add the files again";

/// Queue uploads into the current folder (the root outside My Files).
/// Picked or dropped files go to the upload dialog, opened for them if need be,
/// so the list is checked before anything is sent. What was left out stays with them.
pub fn stage_files(app: &mut App, picked: Picked) {
    if picked.files.is_empty() && picked.left_out.is_empty() || !may_upload(app) {
        return;
    }
    let crate::app::Screen::Main(main) = &mut app.screen else { return };
    // The question about taken names is a dialog too, and its answer decides about its files.
    let asking = main.browser.conflicts.is_some();
    match &mut main.modal {
        Some(Modal::Upload(staged)) => crate::modals::stage(staged, picked),
        None if !asking => {
            let mut staged = Picked::default();
            crate::modals::stage(&mut staged, picked);
            main.modal = Some(Modal::Upload(staged));
        }
        _ => app.toasts.info(ANSWER_FIRST),
    }
    // With nothing to send, the reasons are all there is to show.
    if let Some(Modal::Upload(staged)) = &main.modal
        && staged.files.is_empty()
    {
        main.modal = Some(Modal::UploadIssues(crate::transfers::group_failures(&staged.left_out)));
    }
}

pub fn upload_files(app: &mut App, picked: Picked) {
    let crate::app::Screen::Main(main) = &mut app.screen else { return };
    let Picked { files, left_out } = picked;
    if files.is_empty() && left_out.is_empty() {
        return;
    }
    // A pasted folder is read for a while, and other files may have brought up a question since.
    if main.browser.conflicts.is_some() {
        return app.toasts.info(ANSWER_FIRST);
    }
    let max = main.instance.max_upload;
    let (ok, too_big): (Vec<UploadFile>, Vec<UploadFile>) =
        files.into_iter().partition(|f| max <= 0 || f.size as i64 <= max);
    if !too_big.is_empty() {
        app.toasts.error(format!(
            "{} larger than the {} upload limit",
            tma_core::format::count(too_big.len(), "file is", "files are"),
            tma_core::format::file_size(max)
        ));
    }
    let parent = if main.section == Section::Files { main.browser.folder_id() } else { None };
    // Names are checked against the open folder, which is where these uploads go.
    let here = main.section == Section::Files && main.browser.place == Place::Folder;
    let (clean, clashes) = if here { super::conflicts::split(ok, &main.browser.items) } else { (ok, Vec::new()) };
    if clashes.is_empty() {
        main.transfers.queue_uploads(clean, parent);
        main.transfers.leave_out(left_out);
        return;
    }
    let clashes = clashes
        .into_iter()
        .map(|(file, existing)| super::conflicts::Clash { file, existing, replace: false })
        .collect();
    main.browser.conflicts = Some(super::conflicts::Pending { parent, clean, clashes, left_out });
}

/// Upload files copied in another app (desktop): folders keep their structure.
pub(super) fn paste_system_files(app: &mut App) {
    #[cfg(not(target_arch = "wasm32"))]
    if may_upload(app) {
        let paths = app.host.clipboard_files();
        if paths.is_empty() {
            match app.host.clipboard_contents() {
                Ok(files) if files.is_empty() => {}
                Ok(files) => upload_files(app, Picked { files, ..Picked::default() }),
                Err(err) => app.toasts.error(format!("Nothing was pasted. {err}")),
            }
            return;
        }
        // Walking a large copied folder reads the disk, so it runs off the frame.
        app.tasks.run(async move { crate::platform::uploads_from_paths(&paths) }, upload_files);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = app;
}

pub fn download(app: &mut App, items: Vec<FileItem>) {
    run(app, Action::Download(items));
}

pub fn run(app: &mut App, action: Action) {
    let crate::app::Screen::Main(main) = &mut app.screen else { return };
    let (client, generation) = (main.client.clone(), main.generation);
    let tasks = &app.tasks;
    let prefs = &app.prefs;
    match action {
        Action::Open(item) if item.is_folder() => {
            if main.section == Section::Trash {
                return;
            }
            let path_known = main.browser.place == Place::Folder;
            main.section = Section::Files;
            main.browser.enter_folder(&item.id, &item.name, tasks, &client, generation, prefs);
            if !path_known {
                super::open::complete_path(app, item.id);
            }
        }
        Action::Open(item) => super::open::file(app, item),
        Action::OpenLocation(item) => super::open::location(app, item),
        Action::Crumb(depth) => {
            let path = match depth {
                None => Vec::new(),
                Some(i) => main.browser.path.iter().take(i + 1).cloned().collect(),
            };
            main.section = Section::Files;
            main.browser.open(Place::Folder, path, tasks, &client, generation, prefs);
        }
        Action::NewFolder => {
            let names = main.browser.items.iter().map(|i| i.name.as_str());
            main.modal = Some(Modal::new_folder(main.browser.folder_id(), names));
        }
        Action::Rename(item) => main.modal = Some(Modal::rename(&item, main.instance.hide_extensions)),
        Action::Info(item) => super::sharing::info(app, item),
        Action::Share(items) => super::sharing::share(app, items),
        Action::Trash(items) => {
            let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
            let body =
                format!("{} will move to the trash, where it stays for 15 days before it is deleted.", subject(&names));
            main.modal = Some(Modal::Confirm(Confirm::new(
                "Move to trash?",
                body,
                "Move to trash",
                crate::modals::ConfirmAction::Trash(items),
            )));
        }
        Action::Restore(ids) => super::jobs::restore(app, ids),
        Action::DeleteForever(ids) => {
            let body = format!("{} will be deleted permanently. This cannot be undone.", items_label(ids.len()));
            main.modal = Some(Modal::Confirm(Confirm::new(
                "Delete forever?",
                body,
                "Delete",
                crate::modals::ConfirmAction::DeleteForever(ids),
            )));
        }
        Action::EmptyTrash => {
            main.modal = Some(Modal::Confirm(Confirm::new(
                "Empty trash?",
                "Everything in the trash will be deleted permanently. This cannot be undone.".into(),
                "Empty trash",
                crate::modals::ConfirmAction::EmptyTrash,
            )));
        }
        Action::Star(ids, starred) => super::jobs::star(app, ids, starred),
        Action::Clip(ids, cut) => {
            let n = ids.len();
            let items: Vec<FileItem> = main.browser.items.iter().filter(|i| ids.contains(&i.id)).cloned().collect();
            main.browser.clip = Some(Clip { ids, cut, seq: app.host.clipboard_sequence() });
            if !app.host.clipboard_copy(&client, &items, cut, tasks) {
                let done = if cut { "cut" } else { "copied" };
                app.toasts.info(format!("{} {done}. Paste them in another folder.", items_label(n)));
            }
        }
        Action::Back | Action::Forward => {
            let back = matches!(action, Action::Back);
            if let Some((place, _)) =
                (if back { main.browser.back.last() } else { main.browser.forward.last() }).cloned()
            {
                main.section = match place {
                    Place::Folder => Section::Files,
                    Place::Starred => Section::Starred,
                    Place::Shared => Section::Shared,
                    Place::Trash => Section::Trash,
                    Place::Search(_) => Section::Search,
                };
            }
            main.browser.go(back, tasks, &client, generation, prefs);
        }
        Action::Paste => super::jobs::paste(app),
        Action::MoveTo(ids, target) => super::jobs::move_to(app, ids, target),
        Action::DropOnto(ids, target) => {
            let b = &main.browser;
            let names: Vec<&str> = b.items.iter().filter(|i| ids.contains(&i.id)).map(|i| i.name.as_str()).collect();
            let folder = b.items.iter().find(|i| i.id == target).map_or("the folder", |i| i.name.as_str());
            let body = format!("{} will move into “{folder}”.", subject(&names));
            let action = crate::modals::ConfirmAction::Move(ids, target);
            let title =
                if names.len() == 1 { "Move item?".to_string() } else { format!("Move {}?", items_label(names.len())) };
            main.modal = Some(Modal::Confirm(Confirm::new(&title, body, "Move", action).safe()));
        }
        Action::Download(items) => super::download::start_download(app, items),
        Action::OpenUpload => main.modal = Some(Modal::Upload(Picked::default())),
        Action::Preview(item) => {
            let images: Vec<FileItem> =
                main.browser.items.iter().filter(|i| super::open::is_image(i)).cloned().collect();
            let images = if images.iter().any(|i| i.id == item.id) { images } else { vec![item.clone()] };
            let index = images.iter().position(|i| i.id == item.id).unwrap_or(0);
            main.modal = Some(Modal::viewer(images, index));
        }
        Action::CopyLinks(ids) => super::sharing::copy_links(app, ids),
        Action::LinkToFolderShare(ids) => super::sharing::link_to_folder_share(app, ids),
        Action::SelectMode(on) => {
            main.browser.select_mode = on;
            if !on {
                main.browser.selected.clear();
            }
        }
        Action::PickUpload => tasks.run(crate::platform::pick_files(), stage_files),
        Action::PickFolder => tasks.run(crate::platform::pick_folder(), stage_files),
        // Asked for by the person: at once, also instead of a read that gets no answer.
        Action::Refresh => main.browser.load(tasks, &client, generation, prefs),
        Action::LoadMore => main.browser.load_more(tasks, &client, generation, prefs),
        Action::Sort(sort) => {
            app.prefs.sort = sort;
            let prefs = app.prefs.clone();
            main.browser.load(&app.tasks, &client, generation, &prefs);
        }
        Action::Order(order) => {
            app.prefs.order = order;
            let prefs = app.prefs.clone();
            main.browser.load(&app.tasks, &client, generation, &prefs);
        }
        Action::Grid(grid) => app.prefs.grid_view = grid,
        Action::EditInApp(item) => {
            if !app.host.edit_in_app(&client, &item, &app.tasks) {
                app.toasts.info("Editing in a desktop app needs the TMA Cloud desktop app");
            }
        }
    }
}
