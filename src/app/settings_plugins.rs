//! Plugins settings section: installed plugins, what each one
//! contributes and declares, the enable switch, and folders that did not
//! load. Scanning runs in the background; this code only reads the installed
//! runtime and never touches the filesystem on the UI thread.

use super::add_plugin;
use super::external_tool::tool_program;
use super::platform;
use super::settings::setting_group;
use super::ui::theme;
use crate::core::i18n::{I18n, ResolvedLanguage};
use crate::core::plugin::host::{PluginHost, PluginStatus};
use crate::core::plugin::manifest::{FilesystemAccess, ManifestError, PluginManifest, SettingKind};
use crate::core::plugin::page_tool::{command_text, PageTool, PageToolKind};
use crate::core::plugin::protocol::method;
use crate::core::plugin::registry::{default_plugins_dir, InstalledPlugin, ProblemReason};
use crate::core::plugin::runtime::{self, PluginRuntime};
use crate::core::plugin::settings::SettingsProblem;
use crate::core::state::{AppSettings, RendererMode};
use egui::collapsing_header::CollapsingState;
use egui::RichText;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

static SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
struct ProgramCheck {
    path: String,
    exists: Option<bool>,
}

/// Background existence checks for user-chosen plugin programs so the UI thread
/// never touches the filesystem.
static PROGRAM_CHECKS: Mutex<BTreeMap<String, ProgramCheck>> = Mutex::new(BTreeMap::new());

fn program_is_missing(ctx: &egui::Context, plugin_id: &str, path: &str) -> bool {
    let mut checks = lock(&PROGRAM_CHECKS);
    if let Some(entry) = checks.get(plugin_id) {
        if entry.path == path {
            return entry.exists == Some(false);
        }
    }
    checks.insert(
        plugin_id.to_owned(),
        ProgramCheck {
            path: path.to_owned(),
            exists: None,
        },
    );
    drop(checks);
    let ctx = ctx.clone();
    let id = plugin_id.to_owned();
    let checked_path = path.to_owned();
    let _ = std::thread::Builder::new()
        .name("suisuiview-plugin-program-check".to_owned())
        .spawn(move || {
            let exists = std::path::Path::new(&checked_path).is_file();
            let mut checks = lock(&PROGRAM_CHECKS);
            if let Some(entry) = checks.get_mut(&id) {
                if entry.path == checked_path {
                    entry.exists = Some(exists);
                }
            }
            ctx.request_repaint();
        });
    false
}
/// Lists plugins and links the guide for authors.
const PLUGINS_URL: &str = "https://github.com/BK927/SuiSuiView#plugins";
/// Tall enough for the Details button, so the name is level with it.
const NAME_ROW_HEIGHT: f32 = 30.0;

pub(in crate::app) fn show_plugin_settings(
    ui: &mut egui::Ui,
    draft: &mut AppSettings,
    changed: &mut bool,
    i18n: I18n,
) {
    let runtime = runtime::current();
    let scanned = runtime.as_ref().is_some_and(|runtime| runtime.is_scanned());
    if !scanned {
        request_scan(ui.ctx());
    }

    setting_group(
        ui,
        &i18n.text("settings.plugins.installed.title"),
        &i18n.text("settings.plugins.installed.desc"),
        |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button(i18n.text("settings.plugins.add")).clicked() {
                    if let Some(path) = add_plugin::pick_plugin(i18n) {
                        add_plugin::request(ui.ctx(), path);
                    }
                }
                if ui
                    .button(i18n.text("settings.plugins.find"))
                    .on_hover_text(PLUGINS_URL)
                    .clicked()
                {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(PLUGINS_URL));
                }
            });
            ui.add_space(4.0);
            match runtime.as_deref().filter(|runtime| runtime.is_scanned()) {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(i18n.text("settings.plugins.scanning"));
                    });
                }
                Some(runtime) => {
                    let plugins = runtime.registry().map(|registry| registry.plugins());
                    match plugins {
                        Some(plugins) if !plugins.is_empty() => {
                            for plugin in plugins {
                                ui.separator();
                                show_plugin(ui, runtime, plugin, draft, changed, i18n);
                            }
                        }
                        _ => {
                            ui.label(muted(i18n.text("settings.plugins.none")));
                        }
                    }
                }
            }
            ui.separator();
            show_folder_row(ui, i18n);
        },
    );

    let problems = runtime
        .as_deref()
        .and_then(PluginRuntime::registry)
        .map(|registry| registry.problems())
        .unwrap_or_default();
    if !problems.is_empty() {
        ui.add_space(8.0);
        setting_group(
            ui,
            &i18n.text("settings.plugins.problems.title"),
            &i18n.text("settings.plugins.problems.desc"),
            |ui| {
                for problem in problems {
                    ui.label(format!(
                        "{}: {}",
                        problem.dir_name,
                        problem_text(&problem.reason, i18n)
                    ));
                }
            },
        );
    }
}

fn show_folder_row(ui: &mut egui::Ui, i18n: I18n) {
    ui.horizontal(|ui| {
        if let Some(folder) = default_plugins_dir() {
            if ui
                .button(i18n.text("settings.plugins.open_folder"))
                .on_hover_text(folder.display().to_string())
                .clicked()
            {
                // Creating the folder is file I/O, so it runs off the UI thread.
                let _ = std::thread::Builder::new()
                    .name("suisuiview-plugin-folder".to_owned())
                    .spawn(move || {
                        if std::fs::create_dir_all(&folder).is_ok() {
                            let _ = platform::reveal_in_file_manager(&folder);
                        }
                    });
            }
        }
        let scanning = SCAN_IN_FLIGHT.load(Ordering::Acquire);
        if ui
            .add_enabled(
                !scanning,
                egui::Button::new(i18n.text("settings.plugins.reload")),
            )
            .clicked()
        {
            request_scan(ui.ctx());
        }
    });
}

fn show_plugin(
    ui: &mut egui::Ui,
    runtime: &PluginRuntime,
    plugin: &InstalledPlugin,
    draft: &mut AppSettings,
    changed: &mut bool,
    i18n: I18n,
) {
    let manifest = &plugin.manifest;
    let locale = plugin_locale(i18n);
    let id = plugin.id();
    let known = draft.enabled_plugins.iter().any(|enabled| enabled == id);
    // One upscaler works at a time, so the box of a plugin that is nothing else
    // says whether it is the one, like its box in the scale menu.
    let upscaler = plugin
        .page_tools()
        .find(|tool| tool.tool.kind == PageToolKind::Upscale)
        .filter(|_| !manifest.has_conversation());
    let mut on = known
        && upscaler
            .as_ref()
            .is_none_or(|tool| draft.upscale_tool == tool.key());
    let mut details = CollapsingState::load_with_default_open(
        ui.ctx(),
        ui.make_persistent_id(("plugin_details", id)),
        false,
    );
    let row = egui::vec2(ui.available_width(), NAME_ROW_HEIGHT);
    let level = egui::Layout::left_to_right(egui::Align::Center);
    let switched = ui
        .allocate_ui_with_layout(row, level, |ui| {
            let name = RichText::new(manifest.name.resolve(locale)).strong();
            let switched = ui.checkbox(&mut on, name).changed();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let button = egui::Button::new(i18n.text("settings.plugins.details"));
                if ui.add(button.selected(details.is_open())).clicked() {
                    details.toggle(ui);
                }
            });
            switched
        })
        .inner;
    let program_missing = manifest.program.is_some()
        && draft
            .tool_programs
            .get(id)
            .map(|path| path.trim())
            .filter(|path| !path.is_empty())
            .is_some_and(|path| program_is_missing(ui.ctx(), id, path));
    if switched {
        match &upscaler {
            Some(tool)
                if on && !(known && tool_program(draft, tool).is_some() && !program_missing) =>
            {
                // Not agreed to yet, or its program is missing.
                add_plugin::request(ui.ctx(), plugin.dir.clone());
            }
            Some(tool) => {
                draft.upscale_tool = if on { tool.key() } else { String::new() };
                *changed = true;
            }
            None => {
                draft.enabled_plugins.retain(|enabled| enabled != id);
                if on {
                    draft.enabled_plugins.push(id.to_owned());
                    draft.enabled_plugins.sort();
                }
                *changed = true;
            }
        }
    }
    ui.visuals_mut().indent_has_left_vline = false;
    ui.indent(("plugin", id), |ui| {
        let summary = manifest.description.as_ref().map_or_else(
            || contributions_text(manifest, locale, i18n),
            |description| description.resolve(locale).to_owned(),
        );
        let summary = egui::Label::new(muted(summary));
        ui.add(if details.is_open() {
            summary.wrap()
        } else {
            summary.truncate()
        });
        if upscaler.is_some() && !matches!(draft.renderer_mode, RendererMode::Wgpu) {
            ui.label(muted(i18n.text("settings.plugins.needs_wgpu")));
        }
        if program_missing {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(i18n.text("settings.plugins.program_not_found"))
                        .color(egui::Color32::from_rgb(240, 164, 142)),
                );
                if ui.button(i18n.text("plugin.add.program.choose")).clicked() {
                    if let Some(program) = add_plugin::pick_program(i18n) {
                        add_plugin::request_with_program(ui.ctx(), plugin.dir.clone(), program);
                    }
                }
            });
        }
        if !manifest.ignored_extensions.is_empty() {
            ui.label(muted(i18n.with_vars(
                "settings.plugins.ignored_extensions",
                &[(
                    "extensions",
                    format_ignored_extensions(&manifest.ignored_extensions),
                )],
            )));
        }
        if let Some(problem) = plugin.settings_problem {
            ui.label(muted(settings_problem_text(problem, i18n)));
        }
        let existing_host = runtime.existing_host(id);
        let status = existing_host.as_ref().map(|host| host.status());
        // Running is the normal state of a plugin in use; trouble is news.
        if let Some(status) = status.filter(|status| *status != PluginStatus::Running) {
            if let Some(status) = status_text(status, i18n) {
                ui.label(RichText::new(status).color(theme::TEXT_PRIMARY));
            }
        }
        show_plugin_options(ui, plugin, locale, i18n);
        show_plugin_actions(ui, runtime.is_enabled(id), plugin, locale, i18n);
        details.show_body_unindented(ui, |ui| {
            if status == Some(PluginStatus::Running) {
                ui.label(muted(i18n.text("settings.plugins.status.running")));
            }
            show_plugin_details(ui, plugin, draft, changed, i18n);
            if let Some(host) = existing_host.as_ref().filter(|host| host.has_stderr()) {
                show_plugin_log(ui, id, host, i18n);
            }
        });
    });
}

fn show_plugin_details(
    ui: &mut egui::Ui,
    plugin: &InstalledPlugin,
    draft: &mut AppSettings,
    changed: &mut bool,
    i18n: I18n,
) {
    let manifest = &plugin.manifest;
    let id = plugin.id();
    // Without a description this is the summary above.
    if manifest.description.is_some() {
        let locale = plugin_locale(i18n);
        ui.label(muted(contributions_text(manifest, locale, i18n)));
    }
    ui.label(muted(format!("{id} {}", manifest.version)));
    ui.label(muted(permissions_text(manifest, i18n)));
    if manifest.content_warning {
        ui.label(muted(i18n.text("settings.plugins.content_warning")));
    }
    for tool in plugin.page_tools() {
        show_page_tool_details(ui, manifest, &tool, draft, i18n);
    }
    ui.horizontal_wrapped(|ui| {
        if let Some(homepage) = &manifest.homepage {
            if ui
                .button(i18n.text("settings.plugins.homepage"))
                .on_hover_text(homepage)
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(homepage));
            }
        }
        if !manifest.contributes.page_tools.is_empty()
            && ui
                .button(i18n.text("settings.plugins.set_up_again"))
                .clicked()
        {
            add_plugin::request(ui.ctx(), plugin.dir.clone());
        }
        if ui
            .button(i18n.text("settings.plugins.remove"))
            .on_hover_text(i18n.text("settings.plugins.remove.hint"))
            .clicked()
        {
            draft.enabled_plugins.retain(|enabled| enabled != id);
            draft.tool_programs.remove(id);
            if plugin
                .page_tools()
                .any(|tool| tool.key() == draft.upscale_tool)
            {
                draft.upscale_tool.clear();
            }
            *changed = true;
            remove_in_background(ui.ctx(), plugin);
        }
        if let Some((plugin_id, error)) = lock(&REMOVE_ERROR).clone() {
            if plugin_id == id {
                let text = i18n.with_vars("settings.plugins.remove_failed", &[("error", error)]);
                ui.label(RichText::new(text).color(theme::TEXT_PRIMARY));
            }
        }
    });
}

fn show_page_tool_details(
    ui: &mut egui::Ui,
    manifest: &PluginManifest,
    tool: &PageTool,
    draft: &AppSettings,
    i18n: I18n,
) {
    let program = tool_program(draft, tool).map_or_else(
        || i18n.text("settings.plugins.program.missing"),
        |program| program.display().to_string(),
    );
    ui.label(muted(
        i18n.with_vars("settings.plugins.program", &[("path", program)]),
    ));
    let name = manifest.program.as_ref().or(manifest.command.as_ref());
    let command = command_text(name.map_or("", String::as_str), &tool.tool.run);
    ui.label(muted(
        i18n.with_vars("settings.plugins.command", &[("command", command)]),
    ));
}

/// The plugin whose folder could not be removed last, and why.
static REMOVE_ERROR: Mutex<Option<(String, String)>> = Mutex::new(None);

/// The folder goes to the recycle bin: it may hold the user's own settings.
fn remove_in_background(ctx: &egui::Context, plugin: &InstalledPlugin) {
    let (ctx, id, dir) = (ctx.clone(), plugin.id().to_owned(), plugin.dir.clone());
    let _ = std::thread::Builder::new()
        .name("suisuiview-plugin-remove".to_owned())
        .spawn(move || {
            // Windows keeps a folder whose program is running.
            let host = runtime::current().and_then(|runtime| runtime.existing_host(&id));
            if let Some(host) = host {
                host.shutdown();
            }
            // Another window may be running it.
            let error = trash::delete(&dir).err().map(|error| error.to_string());
            *lock(&REMOVE_ERROR) = error.map(|error| (id, error));
            runtime::rescan();
            ctx.request_repaint();
        });
}

#[derive(Default, Clone)]
struct ActionState {
    running: Option<String>,
    message: Option<String>,
}

/// Per plugin: the action in flight and the last action's message.
static ACTION_STATES: Mutex<BTreeMap<String, ActionState>> = Mutex::new(BTreeMap::new());
/// An action may wait on the user (a login window), so it gets minutes.
const ACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Buttons for the plugin's declared actions. A press sends `action/run`
/// on a background thread; the plugin's `message` is shown below.
fn show_plugin_actions(
    ui: &mut egui::Ui,
    enabled: bool,
    plugin: &InstalledPlugin,
    locale: &str,
    i18n: I18n,
) {
    let actions = &plugin.manifest.contributes.actions;
    if actions.is_empty() {
        return;
    }
    let id = plugin.id();
    let state = lock(&ACTION_STATES).get(id).cloned().unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        for action in actions {
            let button = egui::Button::new(action.title.resolve(locale));
            let response = ui
                .add_enabled(enabled && state.running.is_none(), button)
                .on_disabled_hover_text(i18n.text("settings.plugins.action_needs_enable"));
            if response.clicked() {
                run_action(ui.ctx(), id, &action.id);
            }
        }
        if state.running.is_some() {
            ui.spinner();
        }
    });
    if let Some(message) = state.message {
        ui.label(RichText::new(message).color(theme::TEXT_PRIMARY));
    }
}

fn run_action(ctx: &egui::Context, plugin_id: &str, action_id: &str) {
    let ctx = ctx.clone();
    let plugin_id = plugin_id.to_owned();
    let action_id = action_id.to_owned();
    lock(&ACTION_STATES).insert(
        plugin_id.clone(),
        ActionState {
            running: Some(action_id.clone()),
            message: None,
        },
    );
    let finish_id = plugin_id.clone();
    let spawned = std::thread::Builder::new()
        .name("suisuiview-plugin-action".to_owned())
        .spawn(move || {
            let message = match runtime::current().and_then(|runtime| runtime.host(&plugin_id)) {
                Some(host) => match host.request(
                    method::ACTION_RUN,
                    serde_json::json!({ "actionId": action_id }),
                    ACTION_TIMEOUT,
                ) {
                    Ok(reply) => reply
                        .result
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    Err(error) => error.to_string(),
                },
                None => String::new(),
            };
            lock(&ACTION_STATES).insert(
                plugin_id,
                ActionState {
                    running: None,
                    message: (!message.is_empty()).then_some(message),
                },
            );
            ctx.request_repaint();
        });
    if spawned.is_err() {
        lock(&ACTION_STATES).remove(&finish_id);
    }
}

#[derive(Clone)]
struct PendingOptions {
    revision: u64,
    values: Map<String, Value>,
    saving: bool,
}

static NEXT_OPTION_REVISION: AtomicU64 = AtomicU64::new(1);
/// Edits in flight per plugin: shown instead of the scanned values until the
/// save job for the same revision finishes and rescans.
static PENDING_OPTIONS: Mutex<BTreeMap<String, PendingOptions>> = Mutex::new(BTreeMap::new());
static OPTIONS_ERROR: Mutex<Option<(String, String)>> = Mutex::new(None);

/// The plugin's own settings from its manifest schema. Enum and bool
/// changes save at once; numbers when a drag ends; text when the field
/// loses focus. Saving restarts the plugin; open books reconnect by
/// themselves.
fn show_plugin_options(ui: &mut egui::Ui, plugin: &InstalledPlugin, locale: &str, i18n: I18n) {
    let specs = &plugin.manifest.contributes.settings;
    if specs.is_empty() {
        return;
    }
    let id = plugin.id();
    let existing = lock(&PENDING_OPTIONS).get(id).cloned();
    let mut values = existing
        .as_ref()
        .map_or_else(|| plugin.settings.clone(), |pending| pending.values.clone());
    let mut edited = false;
    let mut commit = false;
    ui.add_space(2.0);
    egui::Grid::new(("plugin_options", id))
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            for spec in specs {
                ui.label(spec.title.resolve(locale));
                let current = values.get(&spec.key).cloned().unwrap_or(Value::Null);
                let next = match spec.kind {
                    SettingKind::Enum => {
                        let selected = current.as_str().unwrap_or_default().to_owned();
                        let selected_title = spec
                            .options
                            .iter()
                            .find(|option| option.value == selected)
                            .map_or_else(String::new, |option| {
                                option.title.resolve(locale).to_owned()
                            });
                        let mut chosen = None;
                        egui::ComboBox::from_id_salt(("plugin_option", id, &spec.key))
                            .selected_text(selected_title)
                            .show_ui(ui, |ui| {
                                for option in &spec.options {
                                    let title = option.title.resolve(locale);
                                    if ui
                                        .selectable_label(option.value == selected, title)
                                        .clicked()
                                        && option.value != selected
                                    {
                                        chosen = Some(Value::from(option.value.clone()));
                                    }
                                }
                            });
                        commit |= chosen.is_some();
                        chosen
                    }
                    SettingKind::Bool => {
                        let mut on = current.as_bool().unwrap_or(false);
                        let clicked = ui.checkbox(&mut on, "").changed();
                        commit |= clicked;
                        clicked.then(|| Value::from(on))
                    }
                    SettingKind::Number => {
                        let integer = [spec.default.as_ref(), Some(&current)]
                            .into_iter()
                            .flatten()
                            .all(|value| value.is_i64() || value.is_u64());
                        let mut number = current.as_f64().or(spec.min).unwrap_or(0.0);
                        let range = spec.min.unwrap_or(f64::MIN)..=spec.max.unwrap_or(f64::MAX);
                        let mut drag = egui::DragValue::new(&mut number).range(range);
                        if integer {
                            drag = drag.fixed_decimals(0).speed(1.0);
                        }
                        let response = ui.add(drag);
                        commit |= response.drag_stopped()
                            || response.lost_focus()
                            || (response.changed() && !response.dragged() && !response.has_focus());
                        response.changed().then(|| {
                            if integer {
                                Value::from(number.round() as i64)
                            } else {
                                Value::from(number)
                            }
                        })
                    }
                    SettingKind::String | SettingKind::Path => {
                        let mut text = current.as_str().unwrap_or_default().to_owned();
                        let response = ui.text_edit_singleline(&mut text);
                        commit |= response.lost_focus();
                        response.changed().then(|| Value::from(text))
                    }
                };
                if let Some(next) = next {
                    values.insert(spec.key.clone(), next);
                    edited = true;
                }
                ui.end_row();
            }
        });
    if edited || commit {
        let had_save_in_flight = existing.as_ref().is_some_and(|pending| pending.saving);
        let revision = NEXT_OPTION_REVISION.fetch_add(1, Ordering::AcqRel);
        if commit && (values != plugin.settings || had_save_in_flight) {
            lock(&PENDING_OPTIONS).insert(
                id.to_owned(),
                PendingOptions {
                    revision,
                    values: values.clone(),
                    saving: true,
                },
            );
            save_options(ui.ctx(), id, revision, values);
        } else if commit {
            lock(&PENDING_OPTIONS).remove(id);
        } else {
            lock(&PENDING_OPTIONS).insert(
                id.to_owned(),
                PendingOptions {
                    revision,
                    values,
                    saving: had_save_in_flight,
                },
            );
        }
    }
    ui.label(muted(i18n.text("settings.plugins.options_hint")));
    if let Some((plugin_id, error)) = lock(&OPTIONS_ERROR).clone() {
        if plugin_id == id {
            ui.label(
                RichText::new(
                    i18n.with_vars("settings.plugins.options_failed", &[("error", error)]),
                )
                .color(theme::TEXT_PRIMARY),
            );
        }
    }
}

fn save_options(ctx: &egui::Context, plugin_id: &str, revision: u64, values: Map<String, Value>) {
    let ctx = ctx.clone();
    let id = plugin_id.to_owned();
    lock(&OPTIONS_ERROR).take();
    runtime::save_settings_in_background(id.clone(), values, move |result| {
        {
            let mut pending = lock(&PENDING_OPTIONS);
            if pending
                .get(&id)
                .is_some_and(|entry| entry.revision == revision)
            {
                pending.remove(&id);
            }
        }
        if let Err(error) = result {
            *lock(&OPTIONS_ERROR) = Some((id, error));
        }
        ctx.request_repaint();
    });
}

fn show_plugin_log(ui: &mut egui::Ui, plugin_id: &str, host: &PluginHost, i18n: I18n) {
    ui.add_space(2.0);
    ui.push_id(("plugin_stderr_log", plugin_id), |ui| {
        egui::CollapsingHeader::new(i18n.text("settings.plugins.log.title"))
            .default_open(false)
            .show(ui, |ui| {
                let log = host.stderr_tail();
                if ui.button(i18n.text("settings.plugins.log.copy")).clicked() {
                    let _ = platform::copy_text_to_clipboard(&log);
                }
                ui.add_space(4.0);
                egui::ScrollArea::both()
                    .id_salt(("plugin_stderr_scroll", plugin_id))
                    .max_height(160.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(log).monospace()).selectable(true),
                        );
                    });
            });
    });
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn format_ignored_extensions(extensions: &[String]) -> String {
    let mut extensions = extensions
        .iter()
        .map(|extension| extension.trim_start_matches('.').to_ascii_lowercase())
        .collect::<Vec<_>>();
    extensions.sort();
    extensions.dedup();
    extensions
        .into_iter()
        .map(|extension| format!(".{extension}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(in crate::app) fn contributions_text(
    manifest: &PluginManifest,
    locale: &str,
    i18n: I18n,
) -> String {
    let mut parts = Vec::new();
    for source in &manifest.contributes.sources {
        if source.scheme.is_some() {
            parts.push(i18n.text("settings.plugins.remote_source"));
        } else {
            let extensions = source
                .extensions
                .iter()
                .map(|extension| format!(".{extension}"))
                .collect::<Vec<_>>()
                .join(" ");
            parts.push(i18n.with_vars(
                "settings.plugins.file_source",
                &[("extensions", extensions)],
            ));
        }
    }
    for catalog in &manifest.contributes.catalogs {
        parts.push(i18n.with_vars(
            "settings.plugins.catalog",
            &[("title", catalog.title.resolve(locale).to_owned())],
        ));
    }
    for tool in &manifest.contributes.page_tools {
        let scales: Vec<String> = tool
            .scales
            .iter()
            .map(|scale| format!("{scale}x"))
            .collect();
        parts.push(i18n.with_vars(
            "settings.plugins.page_tool",
            &[("scales", scales.join(", "))],
        ));
    }
    if parts.is_empty() {
        i18n.text("settings.plugins.no_contributions")
    } else {
        parts.join(" · ")
    }
}

pub(in crate::app) fn permissions_text(manifest: &PluginManifest, i18n: I18n) -> String {
    let permissions = &manifest.permissions;
    let network = if permissions.network.is_empty() {
        i18n.text("settings.plugins.permission.none")
    } else {
        permissions.network.join(", ")
    };
    let filesystem = match permissions.filesystem {
        FilesystemAccess::None => i18n.text("settings.plugins.permission.none"),
        FilesystemAccess::OpenedBook => i18n.text("settings.plugins.permission.opened_book"),
        FilesystemAccess::Full => i18n.text("settings.plugins.permission.full"),
    };
    let mut text = i18n.with_vars(
        "settings.plugins.permissions",
        &[("network", network), ("filesystem", filesystem)],
    );
    if !permissions.spawn.is_empty() {
        text.push_str(" · ");
        text.push_str(&i18n.with_vars(
            "settings.plugins.permission.spawn",
            &[("programs", permissions.spawn.join(", "))],
        ));
    }
    text
}

fn status_text(status: PluginStatus, i18n: I18n) -> Option<String> {
    let key = match status {
        PluginStatus::Running => "settings.plugins.status.running",
        PluginStatus::Backoff => "settings.plugins.status.backoff",
        PluginStatus::Disabled => "settings.plugins.status.disabled",
        PluginStatus::NotRunning | PluginStatus::Stopped => return None,
    };
    Some(i18n.text(key))
}

fn settings_problem_text(problem: SettingsProblem, i18n: I18n) -> String {
    let reason_key = match problem {
        SettingsProblem::TooLarge => "settings.plugins.settings_unreadable.too_large",
        SettingsProblem::Io => "settings.plugins.settings_unreadable.io",
        SettingsProblem::Invalid => "settings.plugins.settings_unreadable.invalid",
    };
    i18n.with_vars(
        "settings.plugins.settings_unreadable",
        &[("reason", i18n.text(reason_key))],
    )
}

pub(in crate::app) fn problem_text(reason: &ProblemReason, i18n: I18n) -> String {
    match reason {
        ProblemReason::Unreadable(detail) => i18n.with_vars(
            "settings.plugins.problem.unreadable",
            &[("detail", detail.clone())],
        ),
        ProblemReason::Manifest(ManifestError::IncompatibleProtocol(protocol)) => i18n.with_vars(
            "settings.plugins.problem.incompatible",
            &[("protocol", protocol.clone())],
        ),
        ProblemReason::Manifest(ManifestError::Invalid(detail)) => i18n.with_vars(
            "settings.plugins.problem.invalid",
            &[("detail", detail.clone())],
        ),
        ProblemReason::IdMismatch { id } => i18n.with_vars(
            "settings.plugins.problem.id_mismatch",
            &[("id", id.clone())],
        ),
        ProblemReason::MissingCommand => i18n.text("settings.plugins.problem.missing_command"),
        ProblemReason::Conflict { claim, owner } => i18n.with_vars(
            "settings.plugins.problem.conflict",
            &[("claim", claim.clone()), ("owner", owner.clone())],
        ),
    }
}

fn request_scan(ctx: &egui::Context) {
    lock(&PROGRAM_CHECKS).clear();
    if SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    let ctx = ctx.clone();
    runtime::rescan_in_background(move || {
        SCAN_IN_FLIGHT.store(false, Ordering::Release);
        ctx.request_repaint();
    });
}

pub(in crate::app) fn plugin_locale(i18n: I18n) -> &'static str {
    match i18n.language() {
        ResolvedLanguage::KoKr => "ko-KR",
        ResolvedLanguage::EnUs => "en-US",
    }
}

fn muted(text: String) -> RichText {
    RichText::new(text).color(theme::TEXT_MUTED)
}

#[cfg(test)]
mod tests {
    use super::show_plugin_options;
    use crate::core::i18n::{I18n, Language};
    use crate::core::plugin::manifest::PluginManifest;
    use crate::core::plugin::registry::InstalledPlugin;
    use serde_json::json;

    #[test]
    fn plugin_options_render_every_setting_kind_without_saving() {
        let manifest = PluginManifest::parse(
            json!({
                "id": "demo", "name": "Demo", "version": "1", "protocol": "1",
                "command": "demo.exe",
                "contributes": { "settings": [
                    { "key": "variant", "type": "enum", "title": "Quality", "default": "a",
                      "options": [{ "value": "a", "title": "A" }, { "value": "b", "title": "B" }] },
                    { "key": "cache_mb", "type": "number", "title": "Cache", "min": 32, "max": 4096, "default": 256 },
                    { "key": "blur", "type": "bool", "title": "Blur", "default": true },
                    { "key": "token", "type": "string", "title": "Token" }
                ],
                "actions": [{ "id": "login", "title": "Log in" }] }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let settings = json!({ "variant": "a", "cache_mb": 256, "blur": true })
            .as_object()
            .unwrap()
            .clone();
        let plugin = InstalledPlugin {
            dir: std::env::temp_dir(),
            manifest,
            settings,
            settings_problem: None,
            program: Some(std::env::temp_dir().join("demo.exe")),
        };
        let ctx = egui::Context::default();
        let i18n = I18n::from_language(Language::KoKr);
        for _ in 0..2 {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    show_plugin_options(ui, &plugin, "ko-KR", i18n);
                    // A disabled plugin shows its actions without running them.
                    super::show_plugin_actions(ui, false, &plugin, "ko-KR", i18n);
                });
            });
        }
        assert!(super::lock(&super::PENDING_OPTIONS).get("demo").is_none());
    }

    #[test]
    fn ignored_extensions_are_sorted_deduplicated_and_dotted() {
        let extensions = ["heic", ".AVIF", "heic", "nef", ".avif"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(
            super::format_ignored_extensions(&extensions),
            ".avif, .heic, .nef"
        );
    }

    #[test]
    fn missing_chosen_program_is_shown_outside_details() {
        let manifest = PluginManifest::parse(
            json!({
                "id": "upscaler-missing-test",
                "name": "Upscaler",
                "version": "1.0.0",
                "protocol": "1",
                "homepage": "https://example.com/upscaler",
                "program": "upscaler.exe",
                "contributes": {
                    "pageTools": [{
                        "id": "upscale",
                        "kind": "upscale",
                        "scales": [2],
                        "run": ["{in}", "{out}"]
                    }]
                }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let plugin = InstalledPlugin {
            dir: std::env::temp_dir(),
            manifest,
            settings: serde_json::Map::new(),
            settings_problem: None,
            program: None,
        };
        let runtime = crate::core::plugin::runtime::PluginRuntime::with_registry(
            None,
            std::collections::BTreeSet::new(),
            Language::EnUs,
        );
        let mut draft = crate::core::state::AppSettings::default();
        draft.tool_programs.insert(
            "upscaler-missing-test".to_owned(),
            std::env::temp_dir()
                .join("definitely-missing-upscaler-999999.exe")
                .display()
                .to_string(),
        );
        let ctx = egui::Context::default();
        let i18n = I18n::from_language(Language::EnUs);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut shown = String::new();
        while std::time::Instant::now() < deadline {
            let mut changed = false;
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    super::show_plugin(ui, &runtime, &plugin, &mut draft, &mut changed, i18n);
                });
            });
            shown.clear();
            fn collect(shape: &egui::Shape, out: &mut String) {
                match shape {
                    egui::Shape::Text(text) => {
                        out.push_str(text.galley.text());
                        out.push('\n');
                    }
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                    _ => {}
                }
            }
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut shown);
            }
            if shown.contains("Program not found") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(shown.contains("Program not found"), "{shown}");
        assert!(shown.contains("Choose location..."), "{shown}");
        assert!(
            !shown.contains("Change program or test again..."),
            "set_up_again must stay collapsed inside Details: {shown}"
        );
    }
}
