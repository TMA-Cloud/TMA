//! Integrations (first user only): the share link address, as a collapsible card.

use super::parts::{self, FormAction, Tone};
use super::{fetch, save};
use crate::app::Main;
use crate::icons::ph;
use crate::tasks::Tasks;
use crate::widgets;

pub fn load(main: &mut Main, tasks: &Tasks) {
    fetch(tasks, main, |c| async move { c.share_base_url().await }, |s, v| s.share_url = Some(v));
}

pub fn show(main: &mut Main, ui: &mut egui::Ui, tasks: &Tasks) {
    share_url(main, ui, tasks);
}

fn share_url(main: &mut Main, ui: &mut egui::Ui, tasks: &Tasks) {
    let saved = main.settings.share_url.clone();
    let url = saved.as_ref().and_then(|s| s.url.clone()).filter(|u| !u.is_empty());
    let status = saved.as_ref().map(|_| match &url {
        Some(_) => (Tone::Success, "Set up".to_string()),
        None => (Tone::Info, "Server address".to_string()),
    });
    let open = main.settings.open.contains("share");
    let busy = main.settings.busy == Some("share-url");
    let mut action = None;
    let clicked = parts::config_card(
        ui,
        ph::LINK,
        "Share link address",
        "Use a separate address for public share links",
        status,
        open,
        |ui| {
            widgets::field(
                ui,
                "Share base URL",
                &mut main.settings.forms.share_url,
                false,
                "https://share.example.com",
            );
            parts::hint(ui, "Public share links use this address. Leave it empty to use the server address.");
            action = parts::form_actions(ui, busy, "Save", "Saving…");
        },
    );
    if clicked && main.settings.toggle_card("share") {
        main.settings.forms.share_url = url.unwrap_or_default();
    }
    match action {
        Some(FormAction::Cancel) => {
            main.settings.open.remove("share");
        }
        Some(FormAction::Save) => {
            let url = main.settings.forms.share_url.trim().to_string();
            save(
                tasks,
                main,
                "share-url",
                move |c| async move { c.save_share_base_url(&url).await },
                |main, toasts, v| {
                    main.settings.share_url = Some(v);
                    main.settings.open.remove("share");
                    toasts.success("Share link address saved");
                },
            );
        }
        None => {}
    }
}
