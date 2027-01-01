//! Profile and Security: who you are signed in as, and what it takes to sign
//! in: password, two-factor authentication and signed-in devices.

use egui::{CornerRadius, Frame, Margin, RichText, Sense, Stroke, Vec2};

use super::dialogs::{Dialog, PasswordForm};
use super::parts::{self, Tone};
use super::{fetch, fetch_shown, save, section};
use crate::app::Main;
use crate::icons::{self, ph};
use crate::tasks::Tasks;
use crate::theme::Weight;
use crate::widgets;

pub fn load_security(main: &mut Main, tasks: &Tasks) {
    fetch(tasks, main, |c| async move { c.mfa_status().await }, |s, v| s.mfa = Some(v.enabled));
    super::admin::load_policies(main, tasks);
    load_sessions(main, tasks);
    if main.settings.mfa.unwrap_or(main.user.mfa_enabled) {
        fetch(tasks, main, |c| async move { c.mfa_backup_count().await }, |s, v| s.backup_codes = Some(v));
    }
}

pub fn load_sessions(main: &mut Main, tasks: &Tasks) {
    fetch_shown(
        tasks,
        main,
        "sessions",
        |c| async move { c.sessions(true).await },
        |s, v| s.sessions = Some(v.sessions),
    );
}

fn row(ui: &mut egui::Ui, label: &str, description: &str, value: &str) {
    widgets::setting_row(ui, label, description, |ui| {
        ui.label(RichText::new(value).color(widgets::tokens(ui).label_secondary));
    });
}

fn account_kind(main: &Main) -> &'static str {
    if main.user.is_sub_user { "Sub-user" } else { "Account owner" }
}

/// Identity as a card: name and address (the rows below say what kind of account).
fn identity_card(ui: &mut egui::Ui, main: &Main) {
    let t = widgets::tokens(ui);
    Frame::new()
        .fill(t.surface_raised)
        .stroke(Stroke::new(1.0, t.separator))
        .corner_radius(CornerRadius::same(crate::theme::RADIUS_LG))
        .inner_margin(Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let name = main.user.name.clone().filter(|n| !n.is_empty());
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                icons::avatar(ui.painter(), rect.center(), 28.0, name.as_deref().unwrap_or(&main.user.email), &t);
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.set_max_width((ui.available_width() - 130.0).max(120.0));
                    ui.add_space(6.0);
                    let title = name.unwrap_or_else(|| "Unnamed account".into());
                    ui.add(egui::Label::new(RichText::new(title).size(18.0).bold().color(t.label)).truncate());
                    ui.add(
                        egui::Label::new(RichText::new(&main.user.email).size(13.0).color(t.label_secondary))
                            .truncate(),
                    );
                });
            });
        });
}

pub fn profile(main: &mut Main, ui: &mut egui::Ui) {
    widgets::heading(ui, ph::USER, "Profile", "Your name, email and account type");
    identity_card(ui, main);
    let user = main.user.clone();
    // The card already shows the address; two-factor authentication lives on the Security page.
    section(ui, "Account details", "", |ui| {
        let since = user.created_at.map(|c| c.strftime("%B %-d, %Y").to_string()).unwrap_or_else(|| "Unknown".into());
        row(ui, "Member since", "", &since);
        let description = if user.is_sub_user {
            "You work in the account owner's files and storage, with the permissions they gave you"
        } else {
            "You own this storage and can add sub-users"
        };
        row(ui, "Account type", description, account_kind(main));
        if main.instance.is_first_user {
            row(ui, "Role", "You manage users and settings for this server", "Administrator");
        }
    });
}

pub fn security(main: &mut Main, ui: &mut egui::Ui, tasks: &Tasks) {
    widgets::heading(ui, ph::SHIELD, "Security", "Sign-in protection and the devices signed in to your account");
    let allowed = main.settings.signup.as_ref().map(|s| s.allow_password_change);
    let mfa = main.settings.mfa.unwrap_or(main.user.mfa_enabled);
    let mut open = None;
    let mut sign_out_all = false;
    section(ui, "Sign-in", "", |ui| {
        let description = match (mfa, main.settings.backup_codes) {
            (true, Some(n)) => {
                format!("On, with {} left", tma_core::format::count(n as usize, "backup code", "backup codes"))
            }
            (true, None) => "On, sign-in asks for a code from your app".into(),
            (false, _) => "Ask for a code from an authenticator app when you sign in".into(),
        };
        widgets::setting_row(ui, "Two-factor authentication", &description, |ui| {
            if widgets::secondary(ui, format!("{}  Manage", ph::KEY)).clicked() {
                open = Some(Dialog::Mfa(Default::default()));
            }
            if mfa {
                parts::chip(ui, Tone::Success, "On");
            }
        });
        match allowed {
            Some(true) => widgets::setting_row(ui, "Password", "Change the password you use to sign in", |ui| {
                if widgets::secondary(ui, format!("{}  Change password", ph::LOCK)).clicked() {
                    open = Some(Dialog::Password(PasswordForm::default()));
                }
            }),
            Some(false) => widgets::setting_row(ui, "Password", "Your admin has turned off password changes", |_| {}),
            None => {
                let failed = main.settings.not_loaded.contains("policies");
                if parts::awaited_row(ui, "Password", "Change the password you use to sign in", failed) {
                    super::admin::load_policies(main, tasks);
                }
            }
        }
    });
    section(ui, "Devices", "", |ui| {
        let description = match &main.settings.sessions {
            None if main.settings.not_loaded.contains("sessions") => "Could not count the active sessions".to_string(),
            None => "Counting active sessions…".to_string(),
            Some(list) if list.is_empty() => "Only this device is signed in".to_string(),
            Some(list) => format!(
                "{}, including this one",
                tma_core::format::count(list.len(), "active session", "active sessions")
            ),
        };
        widgets::setting_row(ui, "Active sessions", &description, |ui| {
            if widgets::secondary(ui, format!("{}  View sessions", ph::DEVICES)).clicked() {
                open = Some(Dialog::Sessions);
            }
        });
        let busy = main.settings.busy == Some("logout-all");
        let note = "Signs out every device, including this one";
        widgets::setting_row(ui, "Sign out everywhere", note, |ui| {
            let label = if busy { "Signing out…" } else { "Sign out everywhere" };
            sign_out_all = ui.add_enabled_ui(!busy, |ui| widgets::danger(ui, label)).inner.clicked();
        });
    });
    if let Some(dialog) = open {
        if matches!(dialog, Dialog::Sessions) {
            main.settings.sessions = None;
            load_sessions(main, tasks);
        }
        if matches!(dialog, Dialog::Mfa(_)) && mfa {
            fetch(tasks, main, |c| async move { c.mfa_backup_count().await }, |s, v| s.backup_codes = Some(v));
        }
        main.settings.dialog = Some(dialog);
    }
    if sign_out_all {
        save(
            tasks,
            main,
            "logout-all",
            |c| async move { c.logout_all().await },
            |main, _, _| super::sign_out_after_now(main, "Signed out on all devices"),
        );
    }
}
