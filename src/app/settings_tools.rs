//! Connected image tools in the Plugins settings section: what a tool does,
//! where to get it, the program the user chose, the exact command it is run
//! with, a trial on a generated picture, and the switch.

use super::external_tool::connection::{built_in, Connection};
use super::external_tool::{start_trial, tool_error_text, tool_program, trial_state, TrialState};
use super::platform;
use super::settings::setting_group;
use super::ui::theme;
use crate::core::i18n::I18n;
use crate::core::state::{AppSettings, RendererMode};
use egui::RichText;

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
            for connection in built_in() {
                show_tool(ui, connection, draft, changed, i18n);
            }
        },
    );
}

fn show_tool(
    ui: &mut egui::Ui,
    connection: &'static Connection,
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
    ui.label(muted(
        i18n.text(&format!("settings.tools.{}.about", connection.id)),
    ));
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

    let trial = program.as_deref().and_then(trial_state);
    ui.horizontal_wrapped(|ui| {
        if ui.button(i18n.text("settings.tools.homepage")).clicked() {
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
        let Some(program) = &program else {
            return;
        };
        let running = trial == Some(TrialState::Running);
        if ui
            .add_enabled(
                !running,
                egui::Button::new(i18n.text("settings.tools.trial")),
            )
            .clicked()
        {
            start_trial(ui.ctx(), connection, program.clone());
        }
        if ui.button(i18n.text("settings.tools.disconnect")).clicked() {
            draft.tool_programs.remove(&connection.id);
            if draft.upscale_tool == connection.id {
                draft.upscale_tool.clear();
            }
            *changed = true;
        }
    });
    if let Some(trial) = trial {
        ui.label(trial_text(&trial, i18n));
    }
    if program.is_some() {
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
