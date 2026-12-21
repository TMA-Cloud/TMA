//! Dialogs over the file browser: new folder, rename, confirmations, Get Info,
//! sharing and the image viewer.

use std::collections::BTreeMap;

use egui::{Key, RichText};
use tma_core::api::{FileInfo, FileItem};

use crate::app::{App, Screen};
use crate::icons::ph;
use crate::theme::Weight;
use crate::widgets;

mod info;
mod name;
mod share;
mod upload;
mod viewer;

pub use upload::add as stage;
pub use viewer::Viewer;
use viewer::{decode, viewer_overlay};

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    Trash(Vec<FileItem>),
    Move(Vec<String>, String),
    DeleteForever(Vec<String>),
    EmptyTrash,
}

pub struct Confirm {
    pub title: String,
    pub body: String,
    pub button: String,
    pub action: ConfirmAction,
    /// The button in the destructive colour; a move is undone by moving back.
    pub danger: bool,
}

impl Confirm {
    pub fn new(title: &str, body: String, button: &str, action: ConfirmAction) -> Self {
        Self { title: title.into(), body, button: button.into(), action, danger: true }
    }

    pub fn safe(self) -> Self {
        Self { danger: false, ..self }
    }
}

pub struct Share {
    pub items: Vec<FileItem>,
    pub links: BTreeMap<String, String>,
    pub expiry: &'static str,
    pub busy: bool,
    /// Whether the links of items already shared have arrived; until then the
    /// dialog waits instead of offering to share them again.
    pub loaded: bool,
}

pub enum Modal {
    NewFolder {
        name: String,
        parent: Option<String>,
        /// Not drawn yet: the name is selected on the first frame.
        fresh: bool,
    },
    Rename {
        item: FileItem,
        name: String,
        fresh: bool,
    },
    Confirm(Confirm),
    Info {
        item: Box<FileItem>,
        info: Option<FileInfo>,
    },
    Share(Share),
    Viewer(Viewer),
    /// Files and folders gathered for upload, before they are sent.
    Upload(crate::platform::Picked),
    /// Items left out and uploads that failed, grouped by reason, kept until the user dismisses them.
    UploadIssues(Vec<(String, Vec<String>)>),
}

impl Modal {
    pub fn rename(item: &FileItem, hide_extensions: bool) -> Self {
        let name = tma_core::names::display_name(&item.name, !item.is_folder(), hide_extensions).to_string();
        Self::Rename { item: item.clone(), name, fresh: true }
    }

    /// A new folder under `parent`, named "New folder" or the first free "New folder (n)".
    pub fn new_folder<'a>(parent: Option<String>, names: impl IntoIterator<Item = &'a str> + Clone) -> Self {
        Self::NewFolder { name: tma_core::names::first_free("New folder", names, false), parent, fresh: true }
    }

    pub fn share(items: Vec<FileItem>) -> Self {
        let loaded = !items.iter().any(|i| i.shared);
        Self::Share(Share { items, links: BTreeMap::new(), expiry: "7d", busy: false, loaded })
    }

    pub fn viewer(items: Vec<FileItem>, index: usize) -> Self {
        Self::Viewer(Viewer::new(items, index))
    }
}

enum Outcome {
    Close,
    CreateFolder(String, Option<String>),
    Rename(String, String),
    Confirmed(ConfirmAction),
    ShareSet(Vec<String>, bool, &'static str),
    /// A share link was copied.
    Copied,
    LoadImage(String),
    // Boxed: a whole FileItem would make every outcome as large as it.
    Download(Box<FileItem>),
    /// Add files (`true`: a folder) to the upload dialog.
    Pick(bool),
    Upload,
}

/// A dialog with the standard header; true when it should close (Esc, backdrop or the close button).
fn dialog(ctx: &egui::Context, id: &str, width: f32, title: &str, add: impl FnOnce(&mut egui::Ui)) -> bool {
    dialog_with(ctx, id, width, title, "", add)
}

/// A dialog whose header also says where or what it acts on.
fn dialog_with(
    ctx: &egui::Context,
    id: &str,
    width: f32,
    title: &str,
    subtitle: &str,
    add: impl FnOnce(&mut egui::Ui),
) -> bool {
    let mut closed = false;
    let width = widgets::dialog_width(ctx, width);
    let response = widgets::modal(ctx, id).show(ctx, |ui| {
        ui.set_min_width(width);
        ui.set_max_width(width);
        closed = widgets::dialog_header_with(ui, title, subtitle);
        add(ui);
    });
    response.should_close() || closed
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    let t = app.t;
    let Screen::Main(main) = &mut app.screen else { return };
    let Some(modal) = &mut main.modal else { return };
    let mut outcome = None;
    let hide_ext = main.instance.hide_extensions;
    match modal {
        Modal::NewFolder { name: typed, parent, fresh } => {
            // The open listing knows the folder's names only when it is that folder.
            let b = &main.browser;
            let here = b.place == crate::files::Place::Folder && b.folder_id() == *parent;
            let taken: Vec<&str> = if here { b.items.iter().map(|i| i.name.as_str()).collect() } else { Vec::new() };
            let folder = if here { b.title() } else { "My Files".to_string() };
            let place = name::Place { name: &folder, taken: &taken };
            outcome = name::new_folder(ctx, typed, parent, fresh, &place);
        }
        Modal::Rename { item, name: typed, fresh } => {
            let taken: Vec<&str> = main.browser.items.iter().map(|i| i.name.as_str()).collect();
            outcome = name::rename(ctx, item, typed, fresh, hide_ext, &taken);
        }
        Modal::Confirm(c) => {
            let close = dialog(ctx, "confirm", 400.0, &c.title.clone(), |ui| {
                ui.label(widgets::muted(ui, &c.body));
                // Enter is a yes only from the dialog itself; on a control, Tab brought it there.
                let enter = ui.memory(|m| m.focused().is_none()) && ui.input(|i| i.key_pressed(Key::Enter));
                widgets::dialog_footer(ui, |ui| {
                    let button =
                        if c.danger { widgets::danger(ui, &c.button) } else { widgets::primary(ui, &c.button) };
                    if button.clicked() || enter {
                        outcome = Some(Outcome::Confirmed(c.action.clone()));
                    }
                    if widgets::secondary(ui, "Cancel").clicked() {
                        outcome = Some(Outcome::Close);
                    }
                });
            });
            if close && outcome.is_none() {
                outcome = Some(Outcome::Close);
            }
        }
        Modal::Info { item, info } => {
            let close = dialog(ctx, "info", 420.0, "Get Info", |ui| info::info_body(ui, item, info.as_ref()));
            if close {
                outcome = Some(Outcome::Close);
            }
        }
        Modal::Share(share) => {
            let subtitle = match share.items.as_slice() {
                [one] => one.name.clone(),
                many => crate::files::items_label(many.len()),
            };
            let close =
                dialog_with(ctx, "share", 440.0, "Share", &subtitle, |ui| share::share_body(ui, share, &mut outcome));
            if close && outcome.is_none() {
                outcome = Some(Outcome::Close);
            }
        }
        Modal::Viewer(viewer) => viewer_overlay(ctx, &t, viewer, &mut outcome),
        Modal::Upload(staged) => {
            // Uploads go to the open folder, or to My Files from anywhere else.
            let b = &main.browser;
            let into_folder = main.section == crate::app::Section::Files && b.place == crate::files::Place::Folder;
            let to = format!("To {}", if into_folder { b.title() } else { "My Files".into() });
            let max = main.instance.max_upload;
            let close =
                dialog_with(ctx, "upload", 540.0, "Upload", &to, |ui| upload::body(ui, staged, max, &mut outcome));
            if close && outcome.is_none() {
                outcome = Some(Outcome::Close);
            }
        }
        Modal::UploadIssues(groups) => {
            let count: usize = groups.iter().map(|(_, names)| names.len()).sum();
            let title = format!("{} not uploaded", crate::files::items_label(count));
            let close = dialog(ctx, "upload-issues", 460.0, &title, |ui| issues_body(ui, groups, &mut outcome));
            if close && outcome.is_none() {
                outcome = Some(Outcome::Close);
            }
        }
    }
    if let Some(outcome) = outcome {
        apply(app, outcome);
    }
}

/// Enough names to see the shape of the problem; the dialog still opens at once after a huge folder.
const ISSUE_NAMES: usize = 50;

fn issues_body(ui: &mut egui::Ui, groups: &[(String, Vec<String>)], outcome: &mut Option<Outcome>) {
    let t = widgets::tokens(ui);
    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
        for (reason, names) in groups {
            ui.label(RichText::new(reason).semibold());
            for name in names.iter().take(ISSUE_NAMES) {
                ui.add(egui::Label::new(RichText::new(name).size(12.0).color(t.label_secondary)).truncate());
            }
            if names.len() > ISSUE_NAMES {
                ui.label(widgets::muted(ui, format!("and {} more", names.len() - ISSUE_NAMES)));
            }
            ui.add_space(8.0);
        }
    });
    widgets::dialog_footer(ui, |ui| {
        if widgets::primary(ui, "OK").clicked() {
            *outcome = Some(Outcome::Close);
        }
        if widgets::secondary(ui, format!("{}  Copy details", ph::COPY)).clicked() {
            let details: Vec<String> =
                groups.iter().flat_map(|(reason, names)| names.iter().map(move |n| format!("{n}: {reason}"))).collect();
            ui.ctx().copy_text(details.join("\n"));
        }
    });
}

fn apply(app: &mut App, outcome: Outcome) {
    let Screen::Main(main) = &mut app.screen else { return };
    let (client, generation) = (main.client.clone(), main.generation);
    match outcome {
        Outcome::Close => main.modal = None,
        Outcome::Copied => app.toasts.success("Link copied"),
        Outcome::CreateFolder(name, parent) => {
            main.modal = None;
            app.tasks.run(async move { client.create_folder(&name, parent.as_deref()).await }, move |app, result| {
                app.finish(generation, result, |main, toasts, folder| {
                    toasts.success(format!("Created “{}”", folder.name));
                    main.change_pending = true;
                });
            });
        }
        Outcome::Rename(id, name) => {
            main.modal = None;
            app.tasks.run(async move { client.rename(&id, &name).await }, move |app, result| {
                app.finish(generation, result, |main, _, item| {
                    if let Some(row) = main.browser.items.iter_mut().find(|i| i.id == item.id) {
                        row.name = item.name;
                    }
                    main.change_pending = true;
                });
            });
        }
        Outcome::Confirmed(ConfirmAction::Trash(items)) => {
            main.modal = None;
            crate::files::trash(app, items);
        }
        Outcome::Confirmed(ConfirmAction::Move(ids, target)) => {
            main.modal = None;
            crate::files::move_to(app, ids, Some(target));
        }
        Outcome::Confirmed(action) => {
            main.modal = None;
            // Some ids delete those items forever, none empties the trash.
            let (title, ids) = match action {
                ConfirmAction::DeleteForever(ids) => {
                    (format!("Deleting {} forever", crate::files::items_label(ids.len())), Some(ids))
                }
                ConfirmAction::EmptyTrash => ("Emptying the trash".to_string(), None),
                ConfirmAction::Trash(_) | ConfirmAction::Move(..) => return,
            };
            let row = main.transfers.start_job(title, ph::TRASH);
            app.tasks.run(
                async move {
                    let queued = match &ids {
                        Some(ids) => client.delete_forever(ids).await?,
                        None => client.empty_trash().await?,
                    };
                    if let Some(job) = &queued.job_id {
                        client.wait_for_job(job).await?;
                    }
                    Ok(queued.message)
                },
                move |app, result: tma_client::ApiResult<String>| {
                    crate::files::settle_job(app, generation, row, &result);
                    app.finish(generation, result, |main, _, _| main.change_pending = true);
                },
            );
        }
        Outcome::ShareSet(ids, shared, expiry) => {
            app.tasks.run(async move { client.share(&ids, shared, Some(expiry)).await }, move |app, result| {
                app.finish(generation, result, |main, toasts, links| {
                    if shared {
                        if let Some(Modal::Share(share)) = &mut main.modal {
                            share.links = links.links;
                            share.busy = false;
                            share.loaded = true;
                        }
                    } else {
                        main.modal = None;
                        toasts.success("Stopped sharing");
                    }
                    main.change_pending = true;
                });
            });
        }
        Outcome::LoadImage(id) => {
            let ctx = app.tasks.ctx().clone();
            app.tasks.run(
                async move {
                    let bytes = client.file_bytes(&id).await.map_err(|e| e.message)?;
                    decode(&bytes).map(|image| (id, image)).map_err(|e| e.to_string())
                },
                move |app, result: Result<(String, egui::ColorImage), String>| {
                    let Some(main) = app.main_mut(generation) else { return };
                    let Some(Modal::Viewer(viewer)) = &mut main.modal else { return };
                    let id = viewer.loading.take().unwrap_or_default();
                    match result {
                        Ok((id, image)) => {
                            let texture = ctx.load_texture(format!("viewer-{id}"), image, egui::TextureOptions::LINEAR);
                            viewer.textures.insert(id, texture);
                        }
                        Err(err) => {
                            viewer.failed.insert(id, err);
                        }
                    }
                },
            );
        }
        Outcome::Download(item) => crate::files::download(app, vec![*item]),
        Outcome::Pick(folder) => {
            let pick = if folder { crate::files::Action::PickFolder } else { crate::files::Action::PickUpload };
            crate::files::run_action(app, pick);
        }
        Outcome::Upload => {
            let Some(Modal::Upload(staged)) = main.modal.take() else { return };
            crate::files::upload_files(app, staged);
        }
    }
}
