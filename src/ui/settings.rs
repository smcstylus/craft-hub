// Craft Hub – settings page.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use crate::{i18n::t, update_schedule::Interval};
use eframe::egui;

pub(super) fn window(
    ctx: &egui::Context,
    open: &mut bool,
    interval: &mut Interval,
    tray_available: bool,
) -> bool {
    let mut quit = false;
    egui::Window::new(t("Settings")).id(egui::Id::new("hub-settings"))
        .open(open).resizable(false).default_width(480.0).show(ctx, |ui| {
            ui.heading(t("Automatic update checks"));
            egui::ComboBox::from_id_salt("update-interval")
                .selected_text(t(interval.label())).width(200.0).show_ui(ui, |ui| {
                    for choice in Interval::ALL { ui.selectable_value(interval, choice, t(choice.label())); }
                });
            ui.label(t("Checks run at startup and at this interval while Craft Hub is running, including in the system tray."));
            ui.label(t("Disabled stops startup and periodic release checks. Check now remains available. Updates are never installed automatically."));
            ui.separator();
            ui.heading(t("System tray"));
            ui.label(t(if tray_available {
                "Closing the window keeps Craft Hub in the system tray. Right-click the icon for Show, About or Quit."
            } else {
                "System tray unavailable. Closing the window will exit Craft Hub."
            }));
            quit = ui.button(t("Quit Craft Hub")).clicked();
        });
    quit
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_render_both_languages_and_do_not_mutate_the_interval() {
        for language in crate::i18n::Language::all() {
            crate::i18n::set_current(language);
            for available in [false, true] {
                let ctx = egui::Context::default();
                let mut interval = Interval::Week;
                let _ = ctx.run(egui::RawInput::default(), |ctx| {
                    assert!(!window(ctx, &mut true, &mut interval, available));
                });
                assert_eq!(interval, Interval::Week);
            }
        }
    }
}
