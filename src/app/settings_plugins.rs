//! Plugins settings section (ADR 0006): installed plugins, what each one
//! contributes and declares, the enable switch, and folders that did not
//! load. Scanning runs in the background; this code only reads the installed
//! runtime and never touches the filesystem on the UI thread.

use super::platform;
use super::settings::setting_group;
use super::ui::theme;
use crate::core::i18n::{I18n, ResolvedLanguage};
use crate::core::plugin::host::PluginStatus;
use crate::core::plugin::manifest::{FilesystemAccess, ManifestError, PluginManifest};
use crate::core::plugin::registry::{default_plugins_dir, InstalledPlugin, ProblemReason};
use crate::core::plugin::runtime::{self, PluginRuntime};
use crate::core::state::AppSettings;
use egui::RichText;
use std::sync::atomic::{AtomicBool, Ordering};

static SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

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
            show_folder_row(ui, i18n);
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
    let folder = default_plugins_dir();
    ui.horizontal_wrapped(|ui| {
        let shown = folder
            .as_ref()
            .map_or_else(|| "-".to_owned(), |folder| folder.display().to_string());
        ui.label(muted(
            i18n.with_vars("settings.plugins.folder", &[("path", shown)]),
        ));
    });
    ui.horizontal(|ui| {
        if let Some(folder) = folder {
            if ui
                .button(i18n.text("settings.plugins.open_folder"))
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
    let locale = locale(i18n);
    let id = plugin.id();
    let mut enabled = draft.enabled_plugins.iter().any(|enabled| enabled == id);
    let label = format!("{} {}", manifest.name.resolve(locale), manifest.version);
    if ui.checkbox(&mut enabled, label).changed() {
        draft.enabled_plugins.retain(|enabled| enabled != id);
        if enabled {
            draft.enabled_plugins.push(id.to_owned());
            draft.enabled_plugins.sort();
        }
        *changed = true;
    }
    ui.indent(("plugin", id), |ui| {
        ui.label(muted(id.to_owned()));
        ui.label(contributions_text(manifest, locale, i18n));
        ui.label(muted(permissions_text(manifest, i18n)));
        if manifest.content_warning {
            ui.label(muted(i18n.text("settings.plugins.content_warning")));
        }
        if let Some(status) = runtime
            .existing_host(id)
            .map(|host| host.status())
            .and_then(|status| status_text(status, i18n))
        {
            ui.label(RichText::new(status).color(theme::TEXT_PRIMARY));
        }
    });
}

fn contributions_text(manifest: &PluginManifest, locale: &str, i18n: I18n) -> String {
    let mut parts = Vec::new();
    for source in &manifest.contributes.sources {
        if let Some(scheme) = &source.scheme {
            parts.push(i18n.with_vars(
                "settings.plugins.remote_source",
                &[("scheme", scheme.clone())],
            ));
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
    if parts.is_empty() {
        i18n.text("settings.plugins.no_contributions")
    } else {
        parts.join(" · ")
    }
}

fn permissions_text(manifest: &PluginManifest, i18n: I18n) -> String {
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

fn problem_text(reason: &ProblemReason, i18n: I18n) -> String {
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
    if SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    let ctx = ctx.clone();
    runtime::rescan_in_background(move || {
        SCAN_IN_FLIGHT.store(false, Ordering::Release);
        ctx.request_repaint();
    });
}

fn locale(i18n: I18n) -> &'static str {
    match i18n.language() {
        ResolvedLanguage::KoKr => "ko-KR",
        ResolvedLanguage::EnUs => "en-US",
    }
}

fn muted(text: String) -> RichText {
    RichText::new(text).color(theme::TEXT_MUTED)
}
