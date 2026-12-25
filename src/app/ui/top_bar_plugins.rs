//! The one place of plugins in the toolbar: their book lists, their tools, and
//! the way to add and manage them. A plugin gets a line here, never a button of
//! its own.

use super::super::settings::SettingsSection;
use super::super::{add_plugin, catalog, SuiSuiViewApp};
use super::top_bar::icon_button;
use super::{icons, theme};
use crate::core::state::RendererMode;
use egui::containers::menu::{is_in_menu, MenuButton};
use egui::{self, RichText};

/// Where the text of a line with an icon starts, for the boxes between them.
const ICON_COLUMN: f32 = 26.0;

impl SuiSuiViewApp {
    pub(in crate::app::ui) fn show_plugin_group(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let name = self.i18n().text("topbar.plugins");
        // In the More menu a lone icon would say nothing.
        if is_in_menu(ui) {
            let label = icons::icon_text(icons::PUZZLE_PIECE, &name);
            ui.menu_button(label, |ui| self.show_plugin_menu(ctx, ui));
            return;
        }
        let button = icon_button(icons::PUZZLE_PIECE, icons::IconStyle::Regular, 20.0);
        let (response, _) =
            MenuButton::from_button(button).ui(ui, |ui| self.show_plugin_menu(ctx, ui));
        response.on_hover_text(name);
    }

    fn show_plugin_menu(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let i18n = self.i18n();
        self.hold_top_bar_open_for_menu();
        ui.set_min_width(260.0);
        ui.spacing_mut().icon_spacing = ICON_COLUMN - ui.spacing().icon_width;

        let lists = self.plugin_catalogs();
        let tools = self.tools_set_up(i18n);
        if lists.is_empty() && tools.is_empty() {
            ui.label(RichText::new(i18n.text("topbar.plugins.none")).color(theme::TEXT_MUTED));
        }
        let both = !lists.is_empty() && !tools.is_empty();
        for entry in lists {
            let label = icons::icon_text(icons::LIBRARY, &catalog::entry_label(&entry, i18n));
            if ui.button(label).clicked() {
                self.open_catalog_entry(ctx, Some(entry));
                ui.close();
            }
        }
        if both {
            ui.separator();
        }
        let usable = matches!(self.settings.renderer_mode, RendererMode::Wgpu);
        for (key, name) in tools {
            ui.add_enabled_ui(usable, |ui| self.show_tool_toggle(ctx, ui, key, name))
                .response
                .on_disabled_hover_text(i18n.text("settings.plugins.needs_wgpu"));
        }

        ui.separator();
        let add = icons::icon_text(icons::ADD, &i18n.text("settings.plugins.add"));
        if ui.button(add).clicked() {
            ui.close();
            if let Some(path) = add_plugin::pick_plugin(i18n) {
                add_plugin::request(ctx, path);
            }
        }
        let manage = icons::icon_text(icons::SETTINGS, &i18n.text("topbar.plugins.settings"));
        if ui.button(manage).clicked() {
            self.settings_section = SettingsSection::Plugins;
            self.settings_open = true;
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::icons;
    use crate::app::catalog::tests::{install_runtime, runtime_lock, wait_for};
    use crate::app::settings::SettingsSection;
    use crate::app::test_screen::Screen;
    use crate::core::plugin::runtime;

    #[test]
    fn the_plugin_menu_leads_to_the_lists_and_the_settings() {
        let _runtime = runtime_lock();
        let (root, _stats) = install_runtime();
        let mut screen = Screen::new(&root.join("profile"));
        let puzzle = icons::PUZZLE_PIECE.to_string();

        screen.click(&puzzle);
        assert!(screen.shows("Add plugin..."));
        assert!(!screen.shows("No plugins are turned on"));
        screen.click("Synth · Colors");
        assert!(screen.app.catalog_open());
        // The plugin starts on a thread; its state is looked at below.
        wait_for(&mut screen, |screen| screen.shows("red"));

        screen.click(&puzzle);
        screen.click("Plugin settings");
        assert!(screen.app.settings_open);
        assert_eq!(screen.app.settings_section, SettingsSection::Plugins);

        // What a plugin does is always there, how it runs only on request.
        assert!(screen.shows("Installed plugins"));
        assert!(!screen.shows("Running"));
        screen.click("Details");
        assert!(screen.shows("Running"));

        // The Open menu is for files again.
        screen.app.settings_open = false;
        screen.app.close_catalog();
        screen.click(&icons::FOLDER_OPEN.to_string());
        assert!(screen.shows("Open folder"));
        assert!(!screen.shows("Synth"));

        runtime::replace(None);
        drop(screen);
        let _ = std::fs::remove_dir_all(&root);
    }
}
