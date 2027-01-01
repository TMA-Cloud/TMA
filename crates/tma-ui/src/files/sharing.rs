//! Details and sharing: the info and share dialogs, copying links, and adding
//! items to the share of the folder they are in.

use tma_core::api::FileItem;

use super::actions::ids;
use crate::app::{App, Screen};
use crate::modals::Modal;

pub(super) fn info(app: &mut App, item: FileItem) {
    let Screen::Main(main) = &mut app.screen else { return };
    let (client, generation) = (main.client.clone(), main.generation);
    main.modal = Some(Modal::Info { item: Box::new(item.clone()), info: None });
    let id = item.id.clone();
    app.tasks.run(async move { client.info(&id).await }, move |app, result| {
        app.settle(generation, result, |main, _, result| {
            if let Some(Modal::Info { info, item: shown }) = &mut main.modal
                && shown.id == item.id
            {
                *info = Some(result.map_err(|err| err.message));
            }
        });
    });
}

pub(super) fn share(app: &mut App, items: Vec<FileItem>) {
    let Screen::Main(main) = &mut app.screen else { return };
    let (client, generation) = (main.client.clone(), main.generation);
    let ids = ids(&items);
    main.modal = Some(Modal::share(items));
    let asked = ids.clone();
    app.tasks.run(async move { client.share_links(&asked).await }, move |app, result| {
        app.settle(generation, result, |main, _, result| {
            let Some(open) = crate::modals::open_share(main, &ids) else { return };
            match result {
                Ok(links) => {
                    // Links made in the dialog meanwhile are newer than this answer.
                    let newer = std::mem::replace(&mut open.links, links.links);
                    open.links.extend(newer);
                    open.loaded = true;
                }
                Err(err) => open.error = Some(err.message),
            }
        });
    });
}

pub(super) fn copy_links(app: &mut App, ids: Vec<String>) {
    let Screen::Main(main) = &app.screen else { return };
    let (client, generation) = (main.client.clone(), main.generation);
    app.tasks.run(async move { client.share_links(&ids).await }, move |app, result| {
        let ctx = app.tasks.ctx().clone();
        app.finish(generation, result, |_, toasts, links| {
            let list: Vec<String> = links.links.into_values().collect();
            if list.is_empty() {
                toasts.error("No link of its own to copy. If it is in a shared folder, copy that folder's link.");
            } else {
                ctx.copy_text(list.join("\n"));
                toasts.success(if list.len() == 1 {
                    "Link copied".to_string()
                } else {
                    format!("{} links copied", list.len())
                });
            }
        });
    });
}

pub(super) fn link_to_folder_share(app: &mut App, ids: Vec<String>) {
    let Screen::Main(main) = &app.screen else { return };
    let (client, generation) = (main.client.clone(), main.generation);
    app.tasks.run(async move { client.link_parent_share(&ids).await }, move |app, result| {
        app.finish(generation, result, |main, toasts, _| {
            toasts.success("Linked to the folder's share");
            main.change_pending = true;
        });
    });
}
