use super::{
    commands::{app_command_for_id, AppCommand, DeleteMode},
    SuiSuiViewApp,
};
use crate::core::effects::ImageFilter;
use crate::core::state::{CommandId, FitMode, ReadingDirection};

impl SuiSuiViewApp {
    pub(in crate::app) fn show_context_menu(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
    ) {
        response.context_menu(|ui| {
            ui.set_min_width(280.0);
            let has_book = self.session.source.is_some();
            let i18n = self.i18n();

            self.context_action(
                ui,
                ctx,
                &i18n.text("context.open"),
                "F2",
                AppCommand::OpenFile,
                true,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.open_folder"),
                "F",
                AppCommand::OpenFolder,
                true,
            );
            // Shown only when an enabled plugin provides a catalog.
            if self.has_plugin_catalogs() {
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.open_catalog"),
                    "",
                    AppCommand::OpenCatalog,
                    true,
                );
            }
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.close"),
                "F4",
                AppCommand::CloseBook,
                has_book,
            );

            ui.separator();
            self.context_filter(
                ui,
                ctx,
                &ImageFilter::None.label_i18n(i18n),
                "U",
                ImageFilter::None,
                has_book,
            );
            self.context_filter(
                ui,
                ctx,
                &ImageFilter::Smooth.label_i18n(i18n),
                "I",
                ImageFilter::Smooth,
                has_book,
            );
            self.context_filter(
                ui,
                ctx,
                &ImageFilter::SmoothSharpen.label_i18n(i18n),
                "S",
                ImageFilter::SmoothSharpen,
                has_book,
            );

            ui.separator();
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.overview"),
                "T",
                AppCommand::ToggleOverview,
                has_book,
            );
            if has_book || self.slideshow_running() {
                self.context_toggle(
                    ui,
                    ctx,
                    &i18n.text("context.slideshow"),
                    "P",
                    self.slideshow_running(),
                    AppCommand::ToggleSlideshow,
                );
            }
            if has_book && self.has_visible_animated_page() {
                self.context_toggle(
                    ui,
                    ctx,
                    &i18n.text("context.animation_playback"),
                    "",
                    self.session.animations.playing,
                    AppCommand::ToggleAnimationPlayback,
                );
            }
            self.context_toggle(
                ui,
                ctx,
                &i18n.text("context.auto_crop"),
                "",
                self.settings.auto_crop_margins,
                AppCommand::ToggleAutoCrop,
            );
            ui.menu_button(i18n.text("context.image_move"), |ui| {
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.next_image"),
                    "PgDn",
                    AppCommand::NextPage,
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.previous_image"),
                    "PgUp",
                    AppCommand::PreviousPage,
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.first_image"),
                    "Home",
                    AppCommand::Home,
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.last_image"),
                    "End",
                    AppCommand::End,
                    has_book,
                );
                ui.separator();
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.next_10"),
                    "Ctrl+PgDn",
                    AppCommand::MovePages(10),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.previous_10"),
                    "Ctrl+PgUp",
                    AppCommand::MovePages(-10),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.random_next"),
                    "Ctrl+Alt+PgDn",
                    AppCommand::RandomForward,
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.random_previous"),
                    "Ctrl+Alt+PgUp",
                    AppCommand::RandomBackward,
                    has_book,
                );
                ui.separator();
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.next_book"),
                    "]",
                    AppCommand::NextBook,
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.previous_book"),
                    "[",
                    AppCommand::PreviousBook,
                    has_book,
                );
            });

            ui.menu_button(i18n.text("context.view_mode"), |ui| {
                self.context_fit_mode(
                    ui,
                    ctx,
                    &i18n.text("context.original_size"),
                    "0",
                    FitMode::Original,
                    has_book,
                );
                self.context_fit_mode(
                    ui,
                    ctx,
                    &i18n.text("context.fit_page"),
                    "1 / 9 / Z",
                    FitMode::FitPage,
                    has_book,
                );
                self.context_fit_mode(
                    ui,
                    ctx,
                    &i18n.text("context.fit_width"),
                    "8",
                    FitMode::FitWidth,
                    has_book,
                );
                ui.separator();
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.double_ltr"),
                    "7",
                    AppCommand::SetDouble(ReadingDirection::LeftToRight),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.double_rtl"),
                    "6",
                    AppCommand::SetDouble(ReadingDirection::RightToLeft),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.toggle_double"),
                    "2",
                    AppCommand::ToggleDouble,
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.vertical_strip"),
                    "3",
                    AppCommand::ToggleVerticalStrip,
                    has_book,
                );
            });

            ui.menu_button(i18n.text("context.zoom_menu"), |ui| {
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.zoom_in"),
                    "+",
                    AppCommand::Zoom(1.1),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.zoom_out"),
                    "-",
                    AppCommand::Zoom(0.9),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.zoom_fine_in"),
                    "Ctrl++",
                    AppCommand::ZoomFine(0.01),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.zoom_fine_out"),
                    "Ctrl+-",
                    AppCommand::ZoomFine(-0.01),
                    has_book,
                );
            });

            ui.menu_button(i18n.text("context.rotate_menu"), |ui| {
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.rotate_0"),
                    "Alt+↑",
                    AppCommand::SetRotation(0),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.rotate_left"),
                    "Alt+←",
                    AppCommand::SetRotation(3),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.rotate_right"),
                    "Alt+→",
                    AppCommand::SetRotation(1),
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.rotate_180"),
                    "Alt+↓",
                    AppCommand::SetRotation(2),
                    has_book,
                );
                ui.separator();
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.rotate_ccw"),
                    "Ctrl+L",
                    AppCommand::RotateCounterClockwise,
                    has_book,
                );
                self.context_action(
                    ui,
                    ctx,
                    &i18n.text("context.rotate_cw"),
                    "Ctrl+R",
                    AppCommand::RotateClockwise,
                    has_book,
                );
            });

            ui.menu_button(i18n.text("context.processing"), |ui| {
                self.context_toggle(
                    ui,
                    ctx,
                    &i18n.text("context.invert"),
                    "Ctrl+I",
                    self.session.effects.invert_colors,
                    AppCommand::ToggleInvert,
                );
                self.context_toggle(
                    ui,
                    ctx,
                    &i18n.text("context.gamma"),
                    "Ctrl+G",
                    self.session.effects.gamma,
                    AppCommand::ToggleGamma,
                );
                self.context_toggle(
                    ui,
                    ctx,
                    &i18n.text("context.flip_vertical"),
                    "Ctrl+F",
                    self.session.effects.transform.flip_vertical,
                    AppCommand::ToggleFlipVertical,
                );
                self.context_toggle(
                    ui,
                    ctx,
                    &i18n.text("context.flip_horizontal"),
                    "Ctrl+M",
                    self.session.effects.transform.flip_horizontal,
                    AppCommand::ToggleFlipHorizontal,
                );
            });

            ui.separator();
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.open_explorer"),
                "Ctrl+Enter",
                AppCommand::OpenExplorer,
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.external_editor"),
                "Ctrl+E",
                AppCommand::OpenInExternalEditor,
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.print"),
                "Ctrl+P",
                AppCommand::Print,
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.delete_file"),
                "Del",
                AppCommand::Delete(DeleteMode::Recycle),
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.delete_permanent"),
                "Shift+Del",
                AppCommand::Delete(DeleteMode::Permanent),
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.copy_page"),
                "Ctrl+C",
                AppCommand::CopyPageImage,
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.copy_display"),
                "Ctrl+Alt+C",
                AppCommand::CopyDisplayImage,
                has_book,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.copy_path"),
                "Ctrl+Alt+Shift+C",
                AppCommand::CopyPath,
                has_book,
            );

            ui.separator();
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.fullscreen"),
                "F11",
                AppCommand::ToggleFullscreen,
                true,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.maximize"),
                "M",
                AppCommand::ToggleMaximized,
                true,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.minimize"),
                "Q",
                AppCommand::Minimize,
                true,
            );
            if context_selectable(
                ui,
                self.settings.always_on_top,
                &i18n.text("context.always_on_top"),
                "Ctrl+A",
                true,
            )
            .clicked()
            {
                self.apply_command(ctx, AppCommand::ToggleAlwaysOnTop);
                ui.close();
            }
            self.context_action(
                ui,
                ctx,
                &i18n.text("topbar.settings"),
                "F5",
                AppCommand::OpenSettings,
                true,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("topbar.info"),
                "F1",
                AppCommand::OpenAbout,
                true,
            );
            self.context_action(
                ui,
                ctx,
                &i18n.text("context.quit"),
                "X",
                AppCommand::Quit,
                true,
            );
        });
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
            // Deliberately unbound: say so rather than advertise the factory key.
            return String::from("-");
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
