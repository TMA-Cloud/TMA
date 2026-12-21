//! How the app looks on this device: light or dark, and how large it draws.

use egui::RichText;

use crate::app::Prefs;
use crate::icons::ph;
use crate::theme::{TextSize, ThemeChoice};
use crate::widgets::{self, row_frame, setting_row};

use super::section;

/// A sample of what file names look like: codes, and letters other faces mix up.
const SAMPLE: &str = "Quarterly Plan QP_K482-ZT0715.xlsx  ·  Il1 O0 5S 8B";

pub fn show(prefs: &mut Prefs, ui: &mut egui::Ui) {
    widgets::heading(ui, ph::TEXT_AA, "Appearance", "How TMA Cloud looks on this device");
    section(ui, "Display", "", |ui| {
        setting_row(ui, "Theme", "Light, dark, or the same as your system", |ui| {
            for (choice, label) in
                [(ThemeChoice::Dark, "Dark"), (ThemeChoice::Light, "Light"), (ThemeChoice::System, "System")]
            {
                widgets::option(ui, &mut prefs.theme, choice, label);
            }
        });
        setting_row(ui, "Text size", "Text, icons and spacing grow or shrink together", |ui| {
            for size in TextSize::ALL.iter().rev() {
                widgets::option(ui, &mut prefs.text_size, *size, size.label());
            }
        });
        let note = "Things appear in place instead of sliding or growing. Also on while your system asks for it";
        setting_row(ui, "Reduce motion", note, |ui| {
            widgets::toggle_with_id(ui, egui::Id::unique("less-motion"), "Reduce motion", &mut prefs.less_motion);
        });
        row_frame(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let t = widgets::tokens(ui);
            ui.label(RichText::new(SAMPLE).size(16.0).color(t.label));
        });
    });
}
