//! The one window that adds a plugin: what it is, which program it starts, one
//! button that tests it and turns it on, and the next step when something is
//! missing. It opens for a dropped `plugin.json` or plugin folder, from the
//! Plugins settings and from the scale menu.
//!
//! No program starts before the user presses a button here.

use super::background_job::{BackgroundJob, BackgroundJobError};
use super::external_tool::{test_tool, tool_error_text, TestResults, ToolError};
use super::settings_plugins::{contributions_text, permissions_text, plugin_locale, problem_text};
use super::ui::theme;
use super::{platform, SuiSuiViewApp};
use crate::core::i18n::I18n;
use crate::core::plugin::install::{self, Candidate};
use crate::core::plugin::manifest::MANIFEST_FILE_NAME;
use crate::core::plugin::page_tool::{command_text, tool_key, PageToolKind};
use crate::core::plugin::registry::default_plugins_dir;
use crate::core::plugin::runtime;
use egui::RichText;
use std::path::{Path, PathBuf};

const WIDTH: f32 = 440.0;

pub(in crate::app) enum PluginWindow {
    /// Not a plugin this version can add, and why.
    Refused(String),
    Add(Box<AddPlugin>),
}

pub(in crate::app) struct AddPlugin {
    candidate: Candidate,
    /// The program the user installed; plugins that bring one need none.
    pub(in crate::app) program: Option<PathBuf>,
    pub(in crate::app) step: Step,
    /// Whether one-time setup has already been started in this window.
    pub(in crate::app) setup_ran: bool,
    /// Whether the collapsible Details section is open.
    pub(in crate::app) details_open: bool,
    job: BackgroundJob<Done>,
    pub(in crate::app) plugins_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
pub(in crate::app) enum Step {
    Searching,
    Ready,
    Testing,
    /// First check failed on a plugin with `setup`; offer one-time setup
    /// without framing it as a failure.
    NeedsSetup(TestResults),
    TestFailed(TestResults),
    /// The program gets ready in a window of its own.
    SettingUp,
    Installing(TestResults),
    Failed(String),
}

enum Done {
    Program(Option<PathBuf>),
    Tested(TestResults),
    SetUp(Result<(), String>),
    Installed(Result<(), String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    Cancel,
    Confirm,
    Setup,
    ChooseProgram,
    Homepage,
}

/// Lets the user pick a plugin's `plugin.json`.
pub(in crate::app) fn pick_plugin(i18n: I18n) -> Option<PathBuf> {
    platform::file_dialog()
        .add_filter(i18n.text("settings.plugins.files"), &["json"])
        .pick_file()
}

/// Lets the user pick the external program a plugin needs.
pub(in crate::app) fn pick_program(i18n: I18n) -> Option<PathBuf> {
    let dialog = platform::file_dialog();
    #[cfg(target_os = "windows")]
    let dialog = dialog.add_filter(i18n.text("plugin.add.programs"), &["exe"]);
    dialog.pick_file()
}

#[derive(Clone, Default)]
struct AddRequest {
    path: PathBuf,
    program: Option<PathBuf>,
}

/// Opens the window on the next frame, from code without the app at hand.
pub(in crate::app) fn request(ctx: &egui::Context, path: PathBuf) {
    ctx.data_mut(|data| {
        data.insert_temp(
            request_id(),
            AddRequest {
                path,
                program: None,
            },
        );
    });
    ctx.request_repaint();
}

/// Opens the window on the next frame with a program location already chosen.
pub(in crate::app) fn request_with_program(ctx: &egui::Context, path: PathBuf, program: PathBuf) {
    ctx.data_mut(|data| {
        data.insert_temp(
            request_id(),
            AddRequest {
                path,
                program: Some(program),
            },
        );
    });
    ctx.request_repaint();
}

fn request_id() -> egui::Id {
    egui::Id::new("add_plugin_request")
}

impl AddPlugin {
    fn needs_program(&self) -> bool {
        self.candidate.manifest.program.is_some()
    }

    fn tests_first(&self) -> bool {
        !self.candidate.manifest.contributes.page_tools.is_empty()
    }

    fn busy(&self) -> bool {
        matches!(
            self.step,
            Step::Searching | Step::Testing | Step::SettingUp | Step::Installing(_)
        )
    }

    fn can_confirm(&self) -> bool {
        !self.busy() && (!self.needs_program() || self.program.is_some())
    }

    /// The primary button action for the current state, also triggered by Enter.
    fn primary_press(&self) -> Option<Press> {
        if self.busy() {
            return None;
        }
        match &self.step {
            Step::NeedsSetup(_) => Some(Press::Setup),
            Step::Ready | Step::TestFailed(_) | Step::Failed(_) => {
                self.can_confirm().then_some(Press::Confirm)
            }
            Step::Searching | Step::Testing | Step::SettingUp | Step::Installing(_) => None,
        }
    }

    /// What is started: the user's program or the plugin's own.
    fn program_path(&self) -> Option<PathBuf> {
        let candidate = &self.candidate;
        candidate
            .manifest
            .command_path(&candidate.dir)
            .or_else(|| self.program.clone())
    }

    fn start_test(&mut self, ctx: &egui::Context) {
        let Some(program) = self.program_path() else {
            return;
        };
        let tools = self.candidate.manifest.contributes.page_tools.clone();
        self.step = Step::Testing;
        // Closing the window ends the program.
        self.job.request_cancellable(ctx, move |cancellation| {
            let cancelled = || cancellation.cancelled();
            Done::Tested(
                tools
                    .iter()
                    .flat_map(|tool| test_tool(tool, &program, &cancelled))
                    .collect(),
            )
        });
    }

    fn start_setup(&mut self, ctx: &egui::Context) {
        let Some(program) = self.program_path() else {
            return;
        };
        let arguments = self.candidate.manifest.setup.clone();
        self.setup_ran = true;
        self.step = Step::SettingUp;
        self.job
            .request(ctx, move || Done::SetUp(run_setup(&program, &arguments)));
    }

    fn start_install(&mut self, ctx: &egui::Context, tested: TestResults, i18n: I18n) {
        let Some(plugins_dir) = self.plugins_dir.clone() else {
            self.step = Step::Failed("no profile folder".to_owned());
            return;
        };
        let candidate = self.candidate.clone();
        self.step = Step::Installing(tested);
        self.job.request(ctx, move || {
            // Better now than a plugin that is on and does nothing.
            if let Some(problem) = candidate.problem(&plugins_dir) {
                return Done::Installed(Err(problem_text(&problem, i18n)));
            }
            // A running program keeps Windows from replacing its folder.
            let running = runtime::current()
                .and_then(|runtime| runtime.existing_host(&candidate.manifest.id));
            if let Some(host) = running {
                host.shutdown();
            }
            let installed = candidate.install(&plugins_dir);
            // Also after an error: the earlier version is still there, and its
            // program was stopped. Tests read their own folder; the runtime is
            // the whole process's.
            if !cfg!(test) {
                runtime::rescan();
            }
            Done::Installed(installed.map_err(|error| error.to_string()))
        });
    }
}

/// Runs the tool's own preparation in a console window the user can follow.
fn run_setup(program: &Path, arguments: &[String]) -> Result<(), String> {
    let mut command = std::process::Command::new(program);
    command.args(arguments);
    if let Some(folder) = program.parent() {
        command.current_dir(folder);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        command.creation_flags(CREATE_NEW_CONSOLE);
    }
    // Whether it helped shows the test, not the exit code: a console that the
    // user closes when everything is done also ends with an error.
    command
        .status()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

impl SuiSuiViewApp {
    /// Opens the window if `path` is a plugin. Returns false for other files.
    pub(in crate::app) fn open_plugin_window(&mut self, ctx: &egui::Context, path: &Path) -> bool {
        self.open_plugin_window_with_program(ctx, path, None)
    }

    fn open_plugin_window_with_program(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        chosen_program: Option<PathBuf>,
    ) -> bool {
        let Some(manifest) = install::manifest_path(path) else {
            return false;
        };
        let i18n = self.i18n();
        let candidate = match install::read_candidate(&manifest) {
            Ok(candidate) => candidate,
            Err(problem) => {
                self.plugin_window = Some(PluginWindow::Refused(problem_text(&problem, i18n)));
                return true;
            }
        };
        let known = chosen_program.or_else(|| {
            self.settings
                .tool_programs
                .get(&candidate.manifest.id)
                .map(PathBuf::from)
                .filter(|program| program.is_file())
        });
        let mut add = AddPlugin {
            program: known,
            step: Step::Ready,
            setup_ran: false,
            details_open: false,
            job: BackgroundJob::default(),
            plugins_dir: default_plugins_dir(),
            candidate,
        };
        if add.needs_program() && add.program.is_none() {
            let candidate = add.candidate.clone();
            add.step = Step::Searching;
            add.job
                .request(ctx, move || Done::Program(candidate.find_program()));
        }
        self.plugin_window = Some(PluginWindow::Add(Box::new(add)));
        true
    }

    pub(in crate::app) fn show_plugin_window(&mut self, ctx: &egui::Context) {
        let requested = ctx.data_mut(|data| data.remove_temp::<AddRequest>(request_id()));
        if let Some(request) = requested {
            if !self.open_plugin_window_with_program(ctx, &request.path, request.program) {
                let text = self.i18n().with_vars(
                    "plugin.add.not_plugin",
                    &[("file", MANIFEST_FILE_NAME.into())],
                );
                self.plugin_window = Some(PluginWindow::Refused(text));
            }
        }
        let Some(mut window) = self.plugin_window.take() else {
            return;
        };
        let i18n = self.i18n();
        let press = match &mut window {
            PluginWindow::Refused(reason) => show_refused(ctx, reason, i18n),
            PluginWindow::Add(add) => {
                if self.advance_plugin_window(ctx, add) {
                    return;
                }
                show_add(ctx, add, i18n)
            }
        };
        match (press, &mut window) {
            (Some(Press::Cancel), _) => return,
            (Some(press), PluginWindow::Add(add)) => press_in_window(ctx, add, press, i18n),
            _ => {}
        }
        self.plugin_window = Some(window);
    }

    /// Takes the result of the step that ended and starts the next one.
    /// Returns true when the plugin is on and the window is done.
    pub(in crate::app) fn advance_plugin_window(
        &mut self,
        ctx: &egui::Context,
        add: &mut AddPlugin,
    ) -> bool {
        let done = match add.job.poll_detailed() {
            None => return false,
            Some(Ok(done)) => done,
            Some(Err(BackgroundJobError::Start(error))) => {
                add.step = Step::Failed(error);
                return false;
            }
            Some(Err(error)) => {
                add.step = Step::Failed(error.to_string());
                return false;
            }
        };
        match done {
            Done::Program(found) => {
                add.program = found;
                add.step = Step::Ready;
            }
            Done::Tested(results) if results.iter().any(|(_, result)| result.is_ok()) => {
                let i18n = self.i18n();
                add.start_install(ctx, results, i18n);
            }
            Done::Tested(results) => {
                let started = results
                    .iter()
                    .any(|(_, result)| !matches!(result, Err(ToolError::Start(_))));
                if started && !add.candidate.manifest.setup.is_empty() && !add.setup_ran {
                    add.step = Step::NeedsSetup(results);
                } else {
                    add.step = Step::TestFailed(results);
                }
            }
            Done::SetUp(Ok(())) => add.start_test(ctx),
            Done::SetUp(Err(error)) => add.step = Step::Failed(error),
            Done::Installed(Err(error)) => add.step = Step::Failed(error),
            Done::Installed(Ok(())) => {
                self.turn_plugin_on(ctx, add);
                return true;
            }
        }
        false
    }

    fn turn_plugin_on(&mut self, ctx: &egui::Context, add: &AddPlugin) {
        let manifest = &add.candidate.manifest;
        let mut settings = self.settings.clone();
        if !settings.enabled_plugins.contains(&manifest.id) {
            settings.enabled_plugins.push(manifest.id.clone());
            settings.enabled_plugins.sort();
        }
        if let Some(program) = &add.program {
            settings
                .tool_programs
                .insert(manifest.id.clone(), program.display().to_string());
        }
        let upscaler = manifest
            .contributes
            .page_tools
            .iter()
            .find(|tool| tool.kind == PageToolKind::Upscale);
        if let Some(tool) = upscaler {
            settings.upscale_tool = tool_key(&manifest.id, &tool.id);
        }
        self.apply_settings(ctx, settings);
        // A tool that rested after errors, or gave up on pages, starts afresh.
        self.restart_external_tool();

        let i18n = self.i18n();
        let name = manifest.name.resolve(plugin_locale(i18n)).to_owned();
        let failed: Vec<String> = match &add.step {
            Step::Installing(results) => results
                .iter()
                .filter(|(_, result)| result.is_err())
                .map(|(scale, _)| format!("{scale}x"))
                .collect(),
            _ => Vec::new(),
        };
        self.notify(if failed.is_empty() {
            i18n.with_vars("plugin.add.done", &[("name", name)])
        } else {
            i18n.with_vars(
                "plugin.add.done_partly",
                &[("name", name), ("scales", failed.join(", "))],
            )
        });
    }

    #[cfg(test)]
    pub(in crate::app) fn confirm_plugin_window(&mut self, ctx: &egui::Context) {
        let i18n = self.i18n();
        if let Some(PluginWindow::Add(add)) = &mut self.plugin_window {
            press_in_window(ctx, add, Press::Confirm, i18n);
        }
    }
}

fn press_in_window(ctx: &egui::Context, add: &mut AddPlugin, press: Press, i18n: I18n) {
    match press {
        Press::Cancel => {}
        Press::Confirm if add.tests_first() => add.start_test(ctx),
        Press::Confirm => add.start_install(ctx, Vec::new(), i18n),
        Press::Setup => add.start_setup(ctx),
        Press::Homepage => {
            if let Some(homepage) = &add.candidate.manifest.homepage {
                ctx.open_url(egui::OpenUrl::new_tab(homepage));
            }
        }
        Press::ChooseProgram => {
            if let Some(program) = pick_program(i18n) {
                add.program = Some(program);
                add.setup_ran = false;
                add.step = Step::Ready;
            }
        }
    }
}

fn modal(ctx: &egui::Context, contents: impl FnOnce(&mut egui::Ui)) {
    let frame = egui::Frame::new()
        .fill(theme::POPOVER_FILL)
        .stroke(theme::subtle_stroke())
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(18));
    egui::Modal::new(egui::Id::new("add_plugin_window"))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(WIDTH.min(ctx.screen_rect().width() - 72.0));
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            contents(ui);
        });
}

fn show_refused(ctx: &egui::Context, reason: &str, i18n: I18n) -> Option<Press> {
    let mut press = None;
    modal(ctx, |ui| {
        title(ui, i18n.text("plugin.add.refused"));
        ui.label(reason);
        buttons(ui, |ui| {
            if ui.button(i18n.text("common.close")).clicked() {
                press = Some(Press::Cancel);
            }
        });
    });
    if press.is_none()
        && ctx.memory(|memory| memory.focused()).is_none()
        && ctx.input(|input| input.key_pressed(egui::Key::Enter) && input.modifiers.is_none())
    {
        press = Some(Press::Cancel);
    }
    press
}

fn show_add(ctx: &egui::Context, add: &mut AddPlugin, i18n: I18n) -> Option<Press> {
    let locale = plugin_locale(i18n);
    let name = add.candidate.manifest.name.resolve(locale).to_owned();
    let mut press = None;
    modal(ctx, |ui| {
        title(
            ui,
            i18n.with_vars("plugin.add.title", &[("name", name.clone())]),
        );
        if let Some(description) = &add.candidate.manifest.description {
            ui.label(muted(description.resolve(locale)));
        } else {
            ui.label(muted(contributions_text(
                &add.candidate.manifest,
                locale,
                i18n,
            )));
        }
        if add.needs_program() && add.program.is_none() {
            press = press.or(show_missing_program(ui, add, &name, i18n));
        }
        if !add.candidate.manifest.permissions.network.is_empty() {
            let hosts = add.candidate.manifest.permissions.network.join(", ");
            ui.label(i18n.with_vars("plugin.add.network", &[("hosts", hosts)]));
        }
        ui.label(muted(i18n.text("plugin.add.trust")));
        press = press.or(show_step(ui, add, i18n));
        if add.details_open {
            press = press.or(show_details(ui, add, locale, i18n));
        }
        press = press.or(show_footer(ui, add, i18n));
    });
    if press.is_none()
        && ctx.memory(|memory| memory.focused()).is_none()
        && ctx.input(|input| input.key_pressed(egui::Key::Enter) && input.modifiers.is_none())
    {
        press = add.primary_press();
    }
    press
}

fn section_frame(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::ROW_FILL)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            contents(ui);
        });
}

fn show_missing_program(
    ui: &mut egui::Ui,
    add: &AddPlugin,
    name: &str,
    i18n: I18n,
) -> Option<Press> {
    let mut press = None;
    section_frame(ui, |ui| {
        if add.step == Step::Searching {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(i18n.text("plugin.add.program.searching"));
            });
            return;
        }
        ui.label(i18n.with_vars("plugin.add.program.missing", &[("name", name.to_owned())]));
        if let Some(program) = add.candidate.manifest.program.as_deref() {
            ui.label(muted(program));
        }
        ui.horizontal_wrapped(|ui| {
            if add.candidate.manifest.homepage.is_some()
                && ui.button(i18n.text("plugin.add.program.get")).clicked()
            {
                press = Some(Press::Homepage);
            }
            if ui.button(i18n.text("plugin.add.program.choose")).clicked() {
                press = Some(Press::ChooseProgram);
            }
        });
    });
    press
}

fn show_details(ui: &mut egui::Ui, add: &AddPlugin, locale: &str, i18n: I18n) -> Option<Press> {
    let manifest = &add.candidate.manifest;
    let mut press = None;
    section_frame(ui, |ui| {
        if add.needs_program() {
            if let Some(program) = &add.program {
                ui.add(egui::Label::new(program.display().to_string()).wrap());
                let change = egui::Button::new(i18n.text("plugin.add.program.change"));
                if ui.add_enabled(!add.busy(), change).clicked() {
                    press = Some(Press::ChooseProgram);
                }
            }
        }
        if manifest.description.is_some() {
            ui.label(muted(contributions_text(manifest, locale, i18n)));
        }
        if !add.needs_program() {
            ui.label(muted(permissions_text(manifest, i18n)));
            ui.label(muted(i18n.text("plugin.add.copy")));
        }
        let commands = manifest_commands(manifest);
        if !commands.is_empty() {
            ui.label(muted(i18n.text("plugin.add.command")));
            for command in commands {
                ui.add(egui::Label::new(RichText::new(command).monospace().size(12.0)).wrap());
            }
        }
        if !add.candidate.unknown_fields.is_empty() {
            let fields = add.candidate.unknown_fields.join(", ");
            ui.label(muted(
                i18n.with_vars("plugin.add.unknown", &[("fields", fields)]),
            ));
        }
        if let Step::NeedsSetup(results) = &add.step {
            for line in test_lines(results, i18n) {
                ui.label(muted(line));
            }
        }
    });
    press
}

fn manifest_commands(manifest: &crate::core::plugin::manifest::PluginManifest) -> Vec<String> {
    let Some(program) = manifest.program.as_ref().or(manifest.command.as_ref()) else {
        return Vec::new();
    };
    let mut commands: Vec<String> = manifest
        .contributes
        .page_tools
        .iter()
        .map(|tool| command_text(program, &tool.run))
        .collect();
    if !manifest.setup.is_empty() {
        commands.push(command_text(program, &manifest.setup));
    }
    if manifest.has_conversation() {
        commands.push(command_text(program, &manifest.args));
    }
    commands
}

/// What is going on, or what went wrong and the step that may fix it.
fn show_step(ui: &mut egui::Ui, add: &AddPlugin, i18n: I18n) -> Option<Press> {
    let mut press = None;
    let working = |ui: &mut egui::Ui, key: &str| {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(i18n.text(key));
        });
    };
    match &add.step {
        Step::Ready | Step::Searching => {}
        Step::Testing => working(ui, "plugin.add.testing"),
        Step::SettingUp => working(ui, "plugin.add.setting_up"),
        Step::Installing(_) => working(ui, "plugin.add.installing"),
        Step::NeedsSetup(_) => {
            section_frame(ui, |ui| {
                ui.label(i18n.text("plugin.add.setup.desc"));
            });
        }
        Step::Failed(error) => {
            section_frame(ui, |ui| {
                ui.label(problem(
                    i18n.with_vars("plugin.add.failed", &[("error", error.clone())]),
                ));
                if add.needs_program()
                    && ui.button(i18n.text("plugin.add.program.change")).clicked()
                {
                    press = Some(Press::ChooseProgram);
                }
            });
        }
        Step::TestFailed(results) => {
            section_frame(ui, |ui| {
                ui.label(problem(i18n.text("plugin.add.not_working")).strong());
                for line in test_lines(results, i18n) {
                    ui.label(problem(line));
                }
                if add.needs_program()
                    && ui.button(i18n.text("plugin.add.program.change")).clicked()
                {
                    press = Some(Press::ChooseProgram);
                }
            });
        }
    }
    press
}

fn show_footer(ui: &mut egui::Ui, add: &mut AddPlugin, i18n: I18n) -> Option<Press> {
    let mut press = None;
    let (primary_key, primary_action, primary_enabled) = match &add.step {
        Step::NeedsSetup(_) => ("plugin.add.setup", Press::Setup, !add.busy()),
        Step::TestFailed(_) => ("plugin.add.retry", Press::Confirm, add.can_confirm()),
        Step::Failed(_) if add.tests_first() => {
            ("plugin.add.retry", Press::Confirm, add.can_confirm())
        }
        _ => ("plugin.add.confirm", Press::Confirm, add.can_confirm()),
    };
    ui.add_space(4.0);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 30.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let details =
                egui::Button::new(i18n.text("settings.plugins.details")).selected(add.details_open);
            if ui.add(details).clicked() {
                add.details_open = !add.details_open;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let primary = egui::Button::new(
                    RichText::new(i18n.text(primary_key))
                        .strong()
                        .color(egui::Color32::WHITE),
                )
                .fill(theme::ACCENT);
                if ui.add_enabled(primary_enabled, primary).clicked() {
                    press = Some(primary_action);
                }
                if ui.button(i18n.text("common.cancel")).clicked() {
                    press = Some(Press::Cancel);
                }
            });
        },
    );
    press
}

fn test_lines(results: &TestResults, i18n: I18n) -> Vec<String> {
    results
        .iter()
        .map(|(scale, result)| match result {
            Ok(millis) => i18n.with_vars(
                "plugin.add.scale.worked",
                &[
                    ("scale", scale.to_string()),
                    ("seconds", format!("{:.1}", *millis as f64 / 1000.0)),
                ],
            ),
            Err(error) => i18n.with_vars(
                "plugin.add.scale.failed",
                &[
                    ("scale", scale.to_string()),
                    ("reason", tool_error_text(error, i18n)),
                ],
            ),
        })
        .collect()
}

fn buttons(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(4.0);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 30.0),
        egui::Layout::right_to_left(egui::Align::Center),
        contents,
    );
}

fn title(ui: &mut egui::Ui, text: String) {
    ui.label(
        RichText::new(text)
            .size(17.0)
            .strong()
            .color(theme::TEXT_PRIMARY),
    );
}

fn muted(text: impl AsRef<str>) -> RichText {
    RichText::new(text.as_ref())
        .size(12.5)
        .color(theme::TEXT_MUTED)
}

fn problem(text: String) -> RichText {
    RichText::new(text).color(egui::Color32::from_rgb(240, 164, 142))
}
