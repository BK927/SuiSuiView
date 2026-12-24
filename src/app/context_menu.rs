use super::{
    commands::{app_command_for_id, AppCommand, DeleteMode},
    ui::view_mode_label,
    SuiSuiViewApp, ViewMode,
};
use crate::core::effects::ImageFilter;
use crate::core::state::{CommandId, FitMode, ReadingDirection};

impl SuiSuiViewApp {
    pub(in crate::app) fn show_context_menu(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
    ) {
        response.context_menu(|ui| self.context_menu_entries(ui, ctx));
    }

    /// egui menus do not scroll, so the first level has to fit a small window
    /// (about 600 points high on a 1080p laptop at 150 %). What people do with
    /// a single picture stays there: copy, delete, fullscreen.
    fn context_menu_entries(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        use AppCommand as A;
        ui.set_min_width(280.0);
        let has_book = self.session.source.is_some();
        let i18n = self.i18n();
        let text = |key: &str| i18n.text(key);

        self.context_action(ui, ctx, &text("context.open"), "F2", A::OpenFile, true);
        self.context_action(
            ui,
            ctx,
            &text("context.open_folder"),
            "F",
            A::OpenFolder,
            true,
        );
        // Shown only when an enabled plugin provides a catalog.
        let catalogs = self.plugin_catalogs();
        if !catalogs.is_empty() {
            let label = match catalogs.as_slice() {
                [only] => i18n.with_vars(
                    "catalog.open_named",
                    &[("name", super::catalog::entry_label(only, i18n))],
                ),
                _ => text("context.open_catalog"),
            };
            self.context_action(ui, ctx, &label, "", A::OpenCatalog, true);
        }

        ui.separator();
        let bookmark = if has_book && self.current_page_is_bookmarked() {
            "context.bookmark_remove"
        } else {
            "context.bookmark_add"
        };
        self.context_action(
            ui,
            ctx,
            &text(bookmark),
            "B",
            A::ToggleCurrentPageBookmark,
            has_book,
        );
        self.context_action(
            ui,
            ctx,
            &text("context.overview"),
            "T",
            A::ToggleOverview,
            has_book,
        );
        ui.menu_button(text("context.image_move"), |ui| {
            for (key, shortcut, command) in [
                ("context.next_image", "PgDn", A::NextPage),
                ("context.previous_image", "PgUp", A::PreviousPage),
                ("context.first_image", "Home", A::Home),
                ("context.last_image", "End", A::End),
            ] {
                self.context_action(ui, ctx, &text(key), shortcut, command, has_book);
            }
            ui.separator();
            for (key, shortcut, command) in [
                ("context.next_10", "Ctrl+PgDn", A::MovePages(10)),
                ("context.previous_10", "Ctrl+PgUp", A::MovePages(-10)),
                ("context.random_next", "Ctrl+Alt+PgDn", A::RandomForward),
                (
                    "context.random_previous",
                    "Ctrl+Alt+PgUp",
                    A::RandomBackward,
                ),
            ] {
                self.context_action(ui, ctx, &text(key), shortcut, command, has_book);
            }
            ui.separator();
            self.context_action(
                ui,
                ctx,
                &text("context.next_book"),
                "]",
                A::NextBook,
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &text("context.previous_book"),
                "[",
                A::PreviousBook,
                has_book,
            );
        });
        if has_book || self.slideshow_running() {
            let running = self.slideshow_running();
            self.context_toggle(
                ui,
                ctx,
                &text("context.slideshow"),
                "P",
                running,
                A::ToggleSlideshow,
            );
        }
        if has_book && self.has_visible_animated_page() {
            let playing = self.session.animations.playing;
            self.context_toggle(
                ui,
                ctx,
                &text("context.animation_playback"),
                "",
                playing,
                A::ToggleAnimationPlayback,
            );
        }

        ui.separator();
        ui.menu_button(text("context.view_mode"), |ui| {
            for (key, shortcut, mode) in [
                ("context.original_size", "0", FitMode::Original),
                ("context.fit_page", "1 / 9 / Z", FitMode::FitPage),
                ("context.fit_width", "8", FitMode::FitWidth),
                ("context.fit_height", "", FitMode::FitHeight),
            ] {
                self.context_fit_mode(ui, ctx, &text(key), shortcut, mode, has_book);
            }
            ui.separator();
            for mode in [
                ViewMode::Single,
                ViewMode::DoubleLeftToRight,
                ViewMode::DoubleRightToLeft,
                ViewMode::SmartDoubleLeftToRight,
                ViewMode::SmartDoubleRightToLeft,
                ViewMode::VerticalStrip,
            ] {
                self.context_view_mode(ui, mode, has_book);
            }
            ui.separator();
            let cropped = self.settings.auto_crop_margins;
            self.context_toggle(
                ui,
                ctx,
                &text("context.auto_crop"),
                "",
                cropped,
                A::ToggleAutoCrop,
            );
        });
        ui.menu_button(text("context.zoom_menu"), |ui| {
            for (key, shortcut, command) in [
                ("context.zoom_in", "+", A::Zoom(1.1)),
                ("context.zoom_out", "-", A::Zoom(0.9)),
                ("context.zoom_fine_in", "Ctrl++", A::ZoomFine(0.01)),
                ("context.zoom_fine_out", "Ctrl+-", A::ZoomFine(-0.01)),
            ] {
                self.context_action(ui, ctx, &text(key), shortcut, command, has_book);
            }
        });
        ui.menu_button(text("context.rotate_menu"), |ui| {
            for (key, shortcut, command) in [
                ("context.rotate_0", "Alt+↑", A::SetRotation(0)),
                ("context.rotate_left", "Alt+←", A::SetRotation(3)),
                ("context.rotate_right", "Alt+→", A::SetRotation(1)),
                ("context.rotate_180", "Alt+↓", A::SetRotation(2)),
            ] {
                self.context_action(ui, ctx, &text(key), shortcut, command, has_book);
            }
            ui.separator();
            self.context_action(
                ui,
                ctx,
                &text("context.rotate_ccw"),
                "Ctrl+L",
                A::RotateCounterClockwise,
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &text("context.rotate_cw"),
                "Ctrl+R",
                A::RotateClockwise,
                has_book,
            );
            ui.separator();
            let transform = self.session.effects.transform;
            self.context_toggle(
                ui,
                ctx,
                &text("context.flip_horizontal"),
                "Ctrl+M",
                transform.flip_horizontal,
                A::ToggleFlipHorizontal,
            );
            self.context_toggle(
                ui,
                ctx,
                &text("context.flip_vertical"),
                "Ctrl+F",
                transform.flip_vertical,
                A::ToggleFlipVertical,
            );
        });
        ui.menu_button(text("context.processing"), |ui| {
            for (shortcut, filter) in [
                ("U", ImageFilter::None),
                ("I", ImageFilter::Smooth),
                ("S", ImageFilter::SmoothSharpen),
            ] {
                self.context_filter(
                    ui,
                    ctx,
                    &filter.label_i18n(i18n),
                    shortcut,
                    filter,
                    has_book,
                );
            }
            ui.separator();
            let (inverted, gamma) = (
                self.session.effects.invert_colors,
                self.session.effects.gamma,
            );
            self.context_toggle(
                ui,
                ctx,
                &text("context.invert"),
                "Ctrl+I",
                inverted,
                A::ToggleInvert,
            );
            self.context_toggle(
                ui,
                ctx,
                &text("context.gamma"),
                "Ctrl+G",
                gamma,
                A::ToggleGamma,
            );
        });

        ui.separator();
        self.context_action(
            ui,
            ctx,
            &text("context.copy_page"),
            "Ctrl+C",
            A::CopyPageImage,
            has_book,
        );
        ui.menu_button(text("context.copy_menu"), |ui| {
            self.context_action(
                ui,
                ctx,
                &text("context.copy_display"),
                "Ctrl+Alt+C",
                A::CopyDisplayImage,
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &text("context.copy_path"),
                "Ctrl+Alt+Shift+C",
                A::CopyPath,
                has_book,
            );
        });
        self.context_action(
            ui,
            ctx,
            &text("context.delete_file"),
            "Del",
            A::Delete(DeleteMode::Recycle),
            has_book,
        );
        ui.menu_button(text("context.file_menu"), |ui| {
            for (key, shortcut, command) in [
                ("context.open_explorer", "Ctrl+Enter", A::OpenExplorer),
                ("context.external_editor", "Ctrl+E", A::OpenInExternalEditor),
                ("context.print", "Ctrl+P", A::Print),
                ("context.close", "F4", A::CloseBook),
            ] {
                self.context_action(ui, ctx, &text(key), shortcut, command, has_book);
            }
            ui.separator();
            self.context_action(
                ui,
                ctx,
                &text("context.delete_permanent"),
                "Shift+Del",
                A::Delete(DeleteMode::Permanent),
                has_book,
            );
        });

        ui.separator();
        self.context_action(
            ui,
            ctx,
            &text("context.fullscreen"),
            "F11",
            A::ToggleFullscreen,
            true,
        );
        ui.menu_button(text("context.window_menu"), |ui| {
            self.context_action(
                ui,
                ctx,
                &text("context.maximize"),
                "M",
                A::ToggleMaximized,
                true,
            );
            self.context_action(ui, ctx, &text("context.minimize"), "Q", A::Minimize, true);
            let shortcut = self.context_shortcut(A::ToggleAlwaysOnTop, "Ctrl+A");
            let on_top = self.settings.always_on_top;
            if context_selectable(ui, on_top, &text("context.always_on_top"), &shortcut, true)
                .clicked()
            {
                self.apply_command(ctx, A::ToggleAlwaysOnTop);
                ui.close();
            }
        });
        self.context_action(
            ui,
            ctx,
            &text("topbar.settings"),
            "F5",
            A::OpenSettings,
            true,
        );
        self.context_action(ui, ctx, &text("topbar.info"), "F1", A::OpenAbout, true);
        self.context_action(ui, ctx, &text("context.quit"), "X", A::Quit, true);
    }

    fn context_view_mode(&mut self, ui: &mut egui::Ui, mode: ViewMode, enabled: bool) {
        let shortcut = match mode {
            ViewMode::DoubleLeftToRight => {
                self.context_shortcut(AppCommand::SetDouble(ReadingDirection::LeftToRight), "7")
            }
            ViewMode::DoubleRightToLeft => {
                self.context_shortcut(AppCommand::SetDouble(ReadingDirection::RightToLeft), "6")
            }
            ViewMode::VerticalStrip => self.context_shortcut(AppCommand::ToggleVerticalStrip, "3"),
            _ => String::new(),
        };
        let label = view_mode_label(mode, self.i18n());
        if context_selectable(ui, self.view_mode == mode, &label, &shortcut, enabled).clicked() {
            self.set_view_mode(mode);
            ui.close();
        }
    }

    /// The chord actually bound to `command` right now, falling back to the
    /// factory literal when the command has no `CommandId` or the user unbound it.
    /// The menu used to print the literal unconditionally, so every rebinding left
    /// it advertising a key that no longer did anything.
    fn context_shortcut(&self, command: AppCommand, fallback: &str) -> String {
        let Some(id) = CommandId::ALL
            .into_iter()
            .find(|id| app_command_for_id(*id) == Some(command))
        else {
            return fallback.to_owned();
        };
        // All of them, matching the settings table and the multi-chord literals
        // this replaced (Fit Page really is bound three ways by default).
        let bound = self
            .settings
            .key_bindings
            .iter()
            .filter(|binding| binding.command == id)
            .map(|binding| binding.shortcut.label())
            .collect::<Vec<_>>();
        if bound.is_empty() {
            // Unbound: neither the factory key nor a dash, which would read as
            // the zoom-out key.
            return String::new();
        }
        bound.join(" / ")
    }

    fn context_action(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        label: &str,
        shortcut: &str,
        command: AppCommand,
        enabled: bool,
    ) {
        let shortcut = self.context_shortcut(command, shortcut);
        if context_button(ui, label, &shortcut, enabled).clicked() {
            self.apply_command(ctx, command);
            ui.close();
        }
    }

    fn context_filter(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        label: &str,
        shortcut: &str,
        filter: ImageFilter,
        enabled: bool,
    ) {
        let command = AppCommand::SetFilter(filter);
        let shortcut = self.context_shortcut(command, shortcut);
        if context_selectable(
            ui,
            self.session.effects.filter == filter,
            label,
            &shortcut,
            enabled,
        )
        .clicked()
        {
            self.apply_command(ctx, command);
            ui.close();
        }
    }

    fn context_fit_mode(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        label: &str,
        shortcut: &str,
        mode: FitMode,
        enabled: bool,
    ) {
        let command = AppCommand::SetFitMode(mode);
        let shortcut = self.context_shortcut(command, shortcut);
        if context_selectable(ui, self.fit_mode == mode, label, &shortcut, enabled).clicked() {
            self.apply_command(ctx, command);
            ui.close();
        }
    }

    fn context_toggle(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        label: &str,
        shortcut: &str,
        selected: bool,
        command: AppCommand,
    ) {
        let enabled = self.session.source.is_some();
        let shortcut = self.context_shortcut(command, shortcut);
        if context_selectable(ui, selected, label, &shortcut, enabled).clicked() {
            self.apply_command(ctx, command);
            ui.close();
        }
    }
}

fn context_button(ui: &mut egui::Ui, label: &str, shortcut: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(label).shortcut_text(shortcut.to_owned()),
    )
}

fn context_selectable(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    shortcut: &str,
    enabled: bool,
) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(label)
            .selected(selected)
            .shortcut_text(shortcut.to_owned()),
    )
}

#[cfg(test)]
mod tests {
    use crate::app::runtime::{AppRuntime, StartupReveal};
    use crate::app::SuiSuiViewApp;
    use crate::core::state::{Language, StateStore};

    /// The first level must fit the window a 1080p laptop at 150 % starts with.
    #[test]
    fn the_first_level_fits_a_small_laptop_window() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("suisuiview-app-menu-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = egui::Context::default();
        let mut app = SuiSuiViewApp::new(
            AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
            StateStore::open_in(&dir),
            None,
            None,
            None,
        );
        crate::app::ui::theme::apply_app_theme(&ctx);
        for language in [Language::KoKr, Language::EnUs] {
            app.settings.language = language;
            let mut height = 0.0;
            for _ in 0..3 {
                let _ = ctx.run(egui::RawInput::default(), |ctx| {
                    let menu = egui::Area::new("menu".into()).show(ctx, |ui| {
                        egui::containers::menu::menu_style(ui.style_mut());
                        egui::Frame::menu(ui.style())
                            .show(ui, |ui| app.context_menu_entries(ui, ctx));
                    });
                    height = menu.response.rect.height();
                });
            }
            assert!((300.0..600.0).contains(&height), "{language:?}: {height}");
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
