//! Connected image tools in the Plugins settings section: adding a connection
//! file, what a tool does, where to get it, the program the user chose, the
//! exact command it is run with, a trial on a generated picture, and the switch.

use super::external_tool::{
    connection_file, start_trial, tool_error_text, tool_program, trial_state, TrialState,
};
use super::settings::{setting_group, SettingsSection};
use super::ui::theme;
use super::{platform, SuiSuiViewApp};
use crate::core::i18n::{I18n, ResolvedLanguage};
use crate::core::state::{AppSettings, RendererMode, ToolConnection};
use egui::RichText;
use std::path::Path;

/// Lists connection files and explains how to write one.
const CONNECTIONS_URL: &str = "https://github.com/BK927/SuiSuiView#image-tools";

impl SuiSuiViewApp {
    /// A connection file dropped on the window is added from anywhere in the
    /// app, and the settings show the result. Returns false for other files.
    pub(in crate::app) fn add_dropped_connection(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
    ) -> bool {
        let json = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
        if !json || path.is_dir() {
            return false;
        }
        let read = connection_file::read(path);
        let settings_shown =
            self.settings_open && self.settings_section == SettingsSection::Plugins;
        if !settings_shown
            && read
                .as_ref()
                .is_err_and(connection_file::ConnectionFileError::is_some_other_file)
        {
            return false;
        }
        let mut settings = self.settings.clone();
        let (changed, message) = connection_file::add(&mut settings, read, self.i18n());
        if changed {
            self.apply_settings(ctx, settings);
        }
        set_message(ctx, Some(message));
        self.settings_section = SettingsSection::Plugins;
        self.settings_open = true;
        true
    }
}

pub(in crate::app) fn show_tool_settings(
    ui: &mut egui::Ui,
    draft: &mut AppSettings,
    changed: &mut bool,
    i18n: I18n,
) {
    setting_group(
        ui,
        &i18n.text("settings.tools.title"),
        &i18n.text("settings.tools.desc"),
        |ui| {
            if !matches!(draft.renderer_mode, RendererMode::Wgpu) {
                ui.label(muted(i18n.text("settings.tools.needs_wgpu")));
            }
            ui.label(muted(i18n.text("settings.tools.trust")));
            ui.horizontal_wrapped(|ui| {
                if ui.button(i18n.text("settings.tools.add")).clicked() {
                    let picked = platform::file_dialog()
                        .add_filter(i18n.text("settings.tools.files"), &["json"])
                        .pick_file();
                    if let Some(path) = picked {
                        let read = connection_file::read(&path);
                        let (added, message) = connection_file::add(draft, read, i18n);
                        *changed |= added;
                        set_message(ui.ctx(), Some(message));
                    }
                }
                if ui
                    .button(i18n.text("settings.tools.find"))
                    .on_hover_text(CONNECTIONS_URL)
                    .clicked()
                {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(CONNECTIONS_URL));
                }
            });
            if let Some(message) = message(ui.ctx()) {
                ui.label(RichText::new(message).color(theme::TEXT_PRIMARY));
            }
            if draft.tool_connections.is_empty() {
                ui.label(muted(i18n.text("settings.tools.none")));
            }
            let mut edited = false;
            for connection in draft.tool_connections.clone().values() {
                ui.push_id(&connection.id, |ui| {
                    show_tool(ui, connection, draft, &mut edited, i18n);
                });
            }
            if edited {
                *changed = true;
                set_message(ui.ctx(), None);
            }
        },
    );
}

fn show_tool(
    ui: &mut egui::Ui,
    connection: &ToolConnection,
    draft: &mut AppSettings,
    changed: &mut bool,
    i18n: I18n,
) {
    let program = tool_program(draft, &connection.id);
    ui.separator();
    ui.label(
        RichText::new(&connection.name)
            .size(14.0)
            .color(theme::TEXT_PRIMARY)
            .strong(),
    );
    if let Some(description) = &connection.description {
        let locale = match i18n.language() {
            ResolvedLanguage::KoKr => "ko-KR",
            ResolvedLanguage::EnUs => "en-US",
        };
        ui.label(muted(description.resolve(locale).to_owned()));
    }
    ui.label(match &program {
        Some(program) => RichText::new(program.display().to_string())
            .size(13.0)
            .color(theme::TEXT_PRIMARY),
        None => muted(i18n.with_vars(
            "settings.tools.not_chosen",
            &[("program", connection.program.clone())],
        )),
    });
    ui.label(muted(i18n.with_vars(
        "settings.tools.command",
        &[("command", connection.command_text())],
    )));
    ui.label(muted(i18n.text(if connection.network {
        "settings.tools.network"
    } else {
        "settings.tools.local"
    })));
    ui.add_space(4.0);

    let trial = program
        .as_deref()
        .and_then(|program| trial_state(connection, program));
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(i18n.text("settings.tools.homepage"))
            .on_hover_text(&connection.homepage)
            .clicked()
        {
            ui.ctx()
                .open_url(egui::OpenUrl::new_tab(&connection.homepage));
        }
        if ui.button(i18n.text("settings.tools.choose")).clicked() {
            let dialog = platform::file_dialog();
            #[cfg(target_os = "windows")]
            let dialog = dialog.add_filter(i18n.text("settings.tools.programs"), &["exe"]);
            if let Some(path) = dialog.pick_file() {
                draft
                    .tool_programs
                    .insert(connection.id.clone(), path.display().to_string());
                *changed = true;
            }
        }
        if let Some(program) = &program {
            let running = trial == Some(TrialState::Running);
            if ui
                .add_enabled(
                    !running,
                    egui::Button::new(i18n.text("settings.tools.trial")),
                )
                .clicked()
            {
                start_trial(ui.ctx(), connection.clone(), program.clone());
            }
        }
        if ui.button(i18n.text("settings.tools.remove")).clicked() {
            draft.remove_tool_connection(&connection.id);
            *changed = true;
        }
    });
    if let Some(trial) = trial {
        ui.label(trial_text(&trial, i18n));
    }
    if program.is_some() && draft.tool_connections.contains_key(&connection.id) {
        let mut on = draft.upscale_tool == connection.id;
        if ui
            .checkbox(&mut on, i18n.text("settings.tools.use"))
            .changed()
        {
            draft.upscale_tool = if on {
                connection.id.clone()
            } else {
                String::new()
            };
            *changed = true;
        }
    }
}

fn message_id() -> egui::Id {
    egui::Id::new("image_tool_message")
}

fn message(ctx: &egui::Context) -> Option<String> {
    ctx.data(|data| data.get_temp(message_id()))
}

/// What happened to the last connection file, until the next change.
fn set_message(ctx: &egui::Context, message: Option<String>) {
    ctx.data_mut(|data| match message {
        Some(message) => data.insert_temp(message_id(), message),
        None => data.remove::<String>(message_id()),
    });
}

fn trial_text(trial: &TrialState, i18n: I18n) -> String {
    match trial {
        TrialState::Running => i18n.text("settings.tools.trial.running"),
        TrialState::Worked { millis, scale_pct } => i18n.with_vars(
            "settings.tools.trial.worked",
            &[
                ("scale", scale_pct.to_string()),
                ("seconds", format!("{:.1}", *millis as f64 / 1000.0)),
            ],
        ),
        TrialState::Failed(error) => i18n.with_vars(
            "settings.tools.trial.failed",
            &[("reason", tool_error_text(error, i18n))],
        ),
    }
}

fn muted(text: String) -> RichText {
    RichText::new(text).size(12.0).color(theme::TEXT_MUTED)
}
