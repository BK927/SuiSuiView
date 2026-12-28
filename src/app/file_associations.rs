use super::background_job::BackgroundJob;
use super::settings::{setting_group, SettingsSection};
use super::ui::theme;
use super::{platform, SuiSuiViewApp};
use crate::core::i18n::I18n;
use egui::{self, Color32, RichText, Stroke};
use std::collections::BTreeSet;
use std::time::Duration;

/// How long the first-start hint waits before reading the registry, so the
/// check stays off the startup path.
const DEFAULT_APP_HINT_DELAY: Duration = Duration::from_secs(2);

/// Which of this copy's file types Windows opens with SuiSuiView.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct DefaultAppReport {
    /// Types this copy is registered for: the installer's or the settings
    /// page's registration, or the Store package's manifest.
    registered: Vec<String>,
    /// Registered types that still open with another app.
    not_default: Vec<String>,
}

impl DefaultAppReport {
    fn read() -> Self {
        let targets = available_targets();
        let registered = if platform::is_packaged() {
            // The package declares the default selection in its manifest.
            FileAssociationSelection::default()
                .selected_extensions(&targets)
                .into_iter()
                .map(str::to_owned)
                .collect()
        } else {
            platform::registered_file_extensions(&all_known_extensions(&targets))
                .unwrap_or_default()
        };
        let not_default = platform::extensions_not_defaulted(&registered);
        Self {
            registered,
            not_default,
        }
    }

    /// The first-start hint is for a registered copy that is not the default
    /// for all of its types yet.
    fn hint_worth_showing(&self) -> bool {
        !self.registered.is_empty() && !self.not_default.is_empty()
    }
}

/// Starts a [`DefaultAppReport`] read on the background job; the registry reads
/// never run on the UI thread.
fn start_default_app_report(
    job: &mut BackgroundJob<DefaultAppReport>,
    ctx: &egui::Context,
    delay: Duration,
) {
    job.request(ctx, move || {
        std::thread::sleep(delay);
        DefaultAppReport::read()
    });
}

/// The settings page's view of the default-app state.
#[derive(Default)]
pub(in crate::app) struct DefaultAppCheck {
    pending: BackgroundJob<DefaultAppReport>,
    report: Option<DefaultAppReport>,
}

impl DefaultAppCheck {
    fn checking(&self) -> bool {
        self.pending.pending()
    }

    fn restart(&mut self, ctx: &egui::Context) {
        start_default_app_report(&mut self.pending, ctx, Duration::ZERO);
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if self.report.is_none() && !self.pending.pending() {
            self.restart(ctx);
        }
        if let Some(Ok(report)) = self.pending.poll() {
            self.report = Some(report);
        }
    }
}

/// The one-time hint after an installer or settings-page registration.
#[derive(Default)]
pub(in crate::app) enum DefaultAppHint {
    #[default]
    Inactive,
    Checking(BackgroundJob<DefaultAppReport>),
    Visible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileAssociationCategory {
    Images,
    Comics,
    GenericArchives,
}

impl FileAssociationCategory {
    const ALL: [Self; 3] = [Self::Images, Self::Comics, Self::GenericArchives];

    fn title_key(self) -> &'static str {
        match self {
            Self::Images => "settings.file_associations.images.title",
            Self::Comics => "settings.file_associations.comics.title",
            Self::GenericArchives => "settings.file_associations.archives.title",
        }
    }

    fn description_key(self) -> &'static str {
        match self {
            Self::Images => "settings.file_associations.images.desc",
            Self::Comics => "settings.file_associations.comics.desc",
            Self::GenericArchives => "settings.file_associations.archives.desc",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileAssociationTarget {
    id: &'static str,
    label: &'static str,
    extensions: &'static [&'static str],
    category: FileAssociationCategory,
    default_selected: bool,
}

#[derive(Debug, Clone)]
pub(in crate::app) struct FileAssociationSelection {
    selected_target_ids: BTreeSet<&'static str>,
    /// Whether the selection was read back from this copy's registration.
    synced_with_registration: bool,
    /// Whether that registration held anything.
    registration_found: bool,
    /// Whether Windows-codec formats were added to the defaults once their
    /// codecs were known.
    codec_defaults_applied: bool,
}

impl Default for FileAssociationSelection {
    fn default() -> Self {
        Self {
            selected_target_ids: available_targets()
                .into_iter()
                .filter(|target| target.default_selected)
                .map(|target| target.id)
                .collect(),
            synced_with_registration: false,
            registration_found: false,
            codec_defaults_applied: false,
        }
    }
}

impl FileAssociationSelection {
    /// Shows the registration as it is: without this, the defaults reappear
    /// on every launch and Register would silently replace earlier choices.
    /// Nothing registered yet keeps the defaults.
    fn sync_with_registration(&mut self, targets: &[FileAssociationTarget]) {
        if self.synced_with_registration {
            return;
        }
        self.synced_with_registration = true;
        let known = all_known_extensions(targets);
        let Ok(registered) = platform::registered_file_extensions(&known) else {
            return;
        };
        if registered.is_empty() {
            return;
        }
        self.registration_found = true;
        self.select_registered(targets, &registered);
    }

    /// Windows-codec formats join the defaults where their codec is installed,
    /// once that is known, unless an earlier registration already decided.
    fn apply_system_codec_defaults(
        &mut self,
        targets: &[FileAssociationTarget],
        installed: &[String],
    ) {
        if std::mem::replace(&mut self.codec_defaults_applied, true) || self.registration_found {
            return;
        }
        for target in targets.iter().copied() {
            if needs_system_codec(target) && system_codec_installed(target, installed) {
                self.selected_target_ids.insert(target.id);
            }
        }
    }

    fn select_registered(&mut self, targets: &[FileAssociationTarget], registered: &[String]) {
        self.selected_target_ids = targets
            .iter()
            .filter(|target| {
                target
                    .extensions
                    .iter()
                    .any(|extension| registered.iter().any(|r| r == extension))
            })
            .map(|target| target.id)
            .collect();
    }

    fn retain_available_targets(&mut self, targets: &[FileAssociationTarget]) {
        self.selected_target_ids
            .retain(|id| targets.iter().any(|target| target.id == *id));
    }

    fn is_selected(&self, target: FileAssociationTarget) -> bool {
        self.selected_target_ids.contains(target.id)
    }

    fn set_selected(&mut self, target: FileAssociationTarget, selected: bool) {
        if selected {
            self.selected_target_ids.insert(target.id);
        } else {
            self.selected_target_ids.remove(target.id);
        }
    }

    fn set_category_selected(
        &mut self,
        targets: &[FileAssociationTarget],
        category: FileAssociationCategory,
        selected: bool,
    ) {
        for target in targets
            .iter()
            .copied()
            .filter(|target| target.category == category)
        {
            self.set_selected(target, selected);
        }
    }

    fn category_counts(
        &self,
        targets: &[FileAssociationTarget],
        category: FileAssociationCategory,
    ) -> (usize, usize) {
        let mut selected = 0;
        let mut total = 0;
        for target in targets
            .iter()
            .copied()
            .filter(|target| target.category == category)
        {
            total += 1;
            if self.is_selected(target) {
                selected += 1;
            }
        }
        (selected, total)
    }

    fn selected_extensions(&self, targets: &[FileAssociationTarget]) -> Vec<&'static str> {
        targets
            .iter()
            .copied()
            .filter(|target| self.is_selected(*target))
            .flat_map(|target| target.extensions.iter().copied())
            .collect()
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn show_file_association_settings(&mut self, ui: &mut egui::Ui, i18n: I18n) {
        self.show_default_app_guidance(ui, i18n);
        if platform::is_packaged() {
            // The Store package declares its file types in its manifest, so
            // there is nothing to register here; still show passive codec status.
            ui.add_space(8.0);
            self.show_system_codec_status_section(ui, i18n);
            return;
        }
        ui.add_space(8.0);
        let all_targets = available_targets();
        self.file_association_selection
            .sync_with_registration(&all_targets);
        self.file_association_selection
            .retain_available_targets(&all_targets);
        // Windows-codec formats are listed only where the codec is installed.
        let installed = installed_system_codecs(ui.ctx());
        if let Some(installed) = installed.as_deref() {
            self.file_association_selection
                .apply_system_codec_defaults(&all_targets, installed);
        }
        let targets: Vec<_> = all_targets
            .iter()
            .copied()
            .filter(|target| {
                !needs_system_codec(*target)
                    || installed
                        .as_deref()
                        .is_some_and(|installed| system_codec_installed(*target, installed))
            })
            .collect();

        setting_group(
            ui,
            &i18n.text("settings.file_associations.actions.title"),
            &i18n.text("settings.file_associations.actions.desc"),
            |ui| {
                let selected_extensions = self
                    .file_association_selection
                    .selected_extensions(&targets);
                ui.label(
                    RichText::new(i18n.text("settings.file_associations.note"))
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let register_label = i18n.text("settings.file_associations.register_and_open");
                    if ui
                        .add_enabled(
                            !selected_extensions.is_empty(),
                            egui::Button::new(register_label),
                        )
                        .on_disabled_hover_text(
                            i18n.text("settings.file_associations.no_selection"),
                        )
                        .clicked()
                    {
                        self.register_selected_file_associations(&all_targets, i18n);
                    }
                    if ui
                        .button(i18n.text("settings.file_associations.open_default_apps"))
                        .clicked()
                    {
                        self.open_windows_default_apps(i18n);
                    }
                    if ui
                        .button(i18n.text("settings.file_associations.unregister"))
                        .clicked()
                    {
                        self.unregister_file_associations(&all_targets, i18n);
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(i18n.with_vars(
                        "settings.file_associations.selected_count",
                        &[("count", selected_extensions.len().to_string())],
                    ))
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
                );
            },
        );

        for category in FileAssociationCategory::ALL {
            ui.add_space(8.0);
            setting_group(
                ui,
                &i18n.text(category.title_key()),
                &i18n.text(category.description_key()),
                |ui| {
                    self.show_file_association_category(ui, &targets, category, i18n);
                },
            );
        }

        ui.add_space(8.0);
        self.show_system_codec_status_section(ui, i18n);
    }

    pub(in crate::app) fn refresh_system_codecs_async(&self, ctx: &egui::Context) {
        #[cfg(all(windows, feature = "format-wic"))]
        {
            let ctx = ctx.clone();
            let _ = std::thread::Builder::new()
                .name("suisuiview-codec-refresh".to_owned())
                .spawn(move || {
                    crate::core::formats::refresh_system_codecs();
                    ctx.request_repaint();
                });
        }
        #[cfg(not(all(windows, feature = "format-wic")))]
        {
            let _ = ctx;
        }
    }

    fn show_system_codec_status_section(&mut self, ui: &mut egui::Ui, i18n: I18n) {
        setting_group(
            ui,
            &i18n.text("codec.status.title"),
            &i18n.text("codec.status.desc"),
            |ui| {
                self.show_system_codec_status_rows(ui, i18n);
            },
        );
    }

    pub(in crate::app) fn show_system_codec_status_rows(&mut self, ui: &mut egui::Ui, i18n: I18n) {
        #[cfg(all(windows, feature = "format-wic"))]
        {
            use crate::core::formats::{StoreExtension, SystemCodec};
            let installed = installed_system_codecs(ui.ctx());
            let mut store_to_open: Option<StoreExtension> = None;
            let mut should_refresh = false;

            if let Some(installed) = installed.as_deref() {
                for codec in SystemCodec::ALL {
                    if codec == SystemCodec::Avif && cfg!(feature = "native-avif") {
                        continue;
                    }
                    let present = codec.is_installed_in(installed);
                    let (status_text, status_color) = if present {
                        (
                            i18n.text("codec.status.installed"),
                            egui::Color32::from_rgb(122, 198, 148),
                        )
                    } else if codec == SystemCodec::CameraRaw {
                        (
                            i18n.text("codec.status.missing_raw_fallback"),
                            egui::Color32::from_rgb(206, 178, 126),
                        )
                    } else {
                        (
                            i18n.text("codec.status.missing"),
                            egui::Color32::from_rgb(206, 178, 126),
                        )
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(codec.title())
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.label(RichText::new(status_text).size(12.0).color(status_color));
                        if !present {
                            for ext in codec.store_extensions() {
                                let ext_name = i18n.text(ext.label_key);
                                let label = format!(
                                    "{}: {}",
                                    i18n.text("codec.status.open_store_short"),
                                    ext_name
                                );
                                if theme::compact_button(ui, label).clicked() {
                                    store_to_open = Some(*ext);
                                }
                            }
                        }
                    });
                }
            } else {
                ui.label(
                    RichText::new(i18n.text("codec.status.checking"))
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
            }

            ui.add_space(4.0);
            if theme::compact_button(ui, i18n.text("codec.status.refresh")).clicked() {
                should_refresh = true;
            }
            if let Some(ext) = store_to_open {
                self.open_store_codec_extension(ext, i18n);
            }
            if should_refresh {
                self.refresh_system_codecs_async(ui.ctx());
            }
        }
        #[cfg(not(all(windows, feature = "format-wic")))]
        {
            let _ = (ui, i18n);
        }
    }

    fn show_file_association_category(
        &mut self,
        ui: &mut egui::Ui,
        targets: &[FileAssociationTarget],
        category: FileAssociationCategory,
        i18n: I18n,
    ) {
        let (selected, total) = self
            .file_association_selection
            .category_counts(targets, category);
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(i18n.text("settings.file_associations.select_all"))
                .clicked()
            {
                self.file_association_selection
                    .set_category_selected(targets, category, true);
            }
            if ui
                .button(i18n.text("settings.file_associations.clear"))
                .clicked()
            {
                self.file_association_selection
                    .set_category_selected(targets, category, false);
            }
            ui.label(
                RichText::new(i18n.with_vars(
                    "settings.file_associations.category_count",
                    &[
                        ("selected", selected.to_string()),
                        ("total", total.to_string()),
                    ],
                ))
                .size(12.0)
                .color(theme::TEXT_MUTED),
            );
        });
        ui.add_space(6.0);

        for target in targets
            .iter()
            .copied()
            .filter(|target| target.category == category)
        {
            let mut selected = self.file_association_selection.is_selected(target);
            let extension_text = target.extensions.join(", ");
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut selected, match target.id {
                        "cbz" => i18n.text("settings.file_associations.cbz_label"),
                        "zip" => i18n.text("settings.file_associations.zip_label"),
                        "cb7" => i18n.text("settings.file_associations.cb7_label"),
                        "7z" => i18n.text("settings.file_associations.sevenz_label"),
                        "cbr" => i18n.text("settings.file_associations.cbr_label"),
                        "rar" => i18n.text("settings.file_associations.rar_label"),
                        _ => target.label.to_owned(),
                    })
                    .on_hover_text(&extension_text)
                    .changed()
                {
                    self.file_association_selection
                        .set_selected(target, selected);
                }
                ui.label(
                    RichText::new(extension_text)
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
            });
        }
    }

    fn register_selected_file_associations(
        &mut self,
        targets: &[FileAssociationTarget],
        i18n: I18n,
    ) {
        let selected_extensions = self.file_association_selection.selected_extensions(targets);
        if selected_extensions.is_empty() {
            self.notify(i18n.text("settings.file_associations.no_selection"));
            return;
        }
        let known_extensions = all_known_extensions(targets);
        match platform::register_file_associations(&selected_extensions, &known_extensions) {
            Ok(count) => match platform::open_windows_default_apps_for_suisuiview() {
                Ok(()) => self.notify(i18n.with_vars(
                    "status.file_associations.registered",
                    &[("count", count.to_string())],
                )),
                Err(error) => self.notify(i18n.with_vars(
                    "status.file_associations.registered_open_failed",
                    &[("count", count.to_string()), ("error", error)],
                )),
            },
            Err(error) => self.notify(i18n.with_vars(
                "status.file_associations.register_failed",
                &[("error", error)],
            )),
        }
        let ctx = self.egui_ctx.clone();
        self.default_app_check.restart(&ctx);
    }

    fn unregister_file_associations(&mut self, targets: &[FileAssociationTarget], i18n: I18n) {
        let known_extensions = all_known_extensions(targets);
        match platform::unregister_file_associations(&known_extensions) {
            Ok(()) => self.notify(i18n.text("status.file_associations.unregistered")),
            Err(error) => self.notify(i18n.with_vars(
                "status.file_associations.unregister_failed",
                &[("error", error)],
            )),
        }
        let ctx = self.egui_ctx.clone();
        self.default_app_check.restart(&ctx);
    }

    fn open_windows_default_apps(&mut self, i18n: I18n) {
        match platform::open_windows_default_apps_for_suisuiview() {
            Ok(()) => self.notify(i18n.text("status.file_associations.default_apps_opened")),
            Err(error) => self.notify(i18n.with_vars(
                "status.file_associations.default_apps_open_failed",
                &[("error", error)],
            )),
        }
    }

    /// Explains how to make SuiSuiView the default app. Windows lets only the
    /// user choose defaults, so the app opens the right Settings page, says
    /// what to click, and shows which registered types are not defaulted yet.
    fn show_default_app_guidance(&mut self, ui: &mut egui::Ui, i18n: I18n) {
        let ctx = ui.ctx().clone();
        self.default_app_check.poll(&ctx);
        let packaged = platform::is_packaged();
        let description = if packaged {
            i18n.text("settings.file_associations.packaged_desc")
        } else {
            i18n.text("settings.file_associations.default.desc")
        };
        setting_group(
            ui,
            &i18n.text("settings.file_associations.default.title"),
            &description,
            |ui| {
                let registered = self
                    .default_app_check
                    .report
                    .as_ref()
                    .is_none_or(|report| !report.registered.is_empty());
                if !packaged && !registered {
                    step_label(
                        ui,
                        &i18n.text("settings.file_associations.default.step_register"),
                    );
                }
                for step in [
                    "settings.file_associations.default.step_open",
                    "settings.file_associations.default.step_choose",
                    "settings.file_associations.default.step_repeat",
                ] {
                    step_label(ui, &i18n.text(step));
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(i18n.text("settings.file_associations.open_default_apps"))
                        .clicked()
                    {
                        self.open_windows_default_apps(i18n);
                    }
                    let checking = self.default_app_check.checking();
                    if ui
                        .add_enabled(
                            !checking,
                            egui::Button::new(
                                i18n.text("settings.file_associations.default.check_again"),
                            ),
                        )
                        .clicked()
                    {
                        self.default_app_check.restart(&ctx);
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(default_app_status_text(
                        self.default_app_check.report.as_ref(),
                        self.default_app_check.checking(),
                        i18n,
                    ))
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
                );
            },
        );
    }

    /// Starts the one-time hint's check unless it already ran to completion.
    pub(in crate::app) fn start_default_app_hint_check(&mut self) {
        if cfg!(test) || self.settings.default_app_hint_shown {
            return;
        }
        let mut job = BackgroundJob::default();
        start_default_app_report(&mut job, &self.egui_ctx, DEFAULT_APP_HINT_DELAY);
        self.default_app_hint = DefaultAppHint::Checking(job);
    }

    /// A small card in the corner, shown on one start after SuiSuiView was
    /// registered for file types and is not their default yet. It never
    /// blocks the viewer and is remembered in settings as soon as it shows.
    pub(in crate::app) fn show_default_app_hint(&mut self, ctx: &egui::Context) {
        let polled = match &mut self.default_app_hint {
            DefaultAppHint::Checking(job) => Some(job.poll()),
            _ => None,
        };
        match polled {
            Some(None) => return,
            Some(Some(Err(_))) => {
                self.default_app_hint = DefaultAppHint::Inactive;
                return;
            }
            Some(Some(Ok(report))) => {
                self.default_app_hint = if report.hint_worth_showing() {
                    DefaultAppHint::Visible
                } else {
                    DefaultAppHint::Inactive
                };
                // A registered copy needs the hint at most once; an unregistered
                // one is checked again on a later start, after a registration.
                if !report.registered.is_empty() {
                    let mut settings = self.settings.clone();
                    settings.default_app_hint_shown = true;
                    self.apply_settings(ctx, settings);
                }
                self.default_app_check.report = Some(report);
            }
            None => {}
        }
        if !matches!(self.default_app_hint, DefaultAppHint::Visible) || self.settings_open {
            return;
        }
        let i18n = self.i18n();
        let mut show_settings = false;
        let mut dismiss = false;
        egui::Area::new(egui::Id::new("default_app_hint"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgb(23, 25, 29))
                    .stroke(Stroke::new(1.0_f32, theme::SUBTLE_STROKE))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(16, 14))
                    .show(ui, |ui| {
                        ui.set_max_width(340.0);
                        ui.label(
                            RichText::new(i18n.text("hint.default_app.title"))
                                .size(15.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(i18n.text("hint.default_app.body"))
                                .size(12.5)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(i18n.text("hint.default_app.show"))
                                        .fill(theme::ACCENT),
                                )
                                .clicked()
                            {
                                show_settings = true;
                            }
                            if ui.button(i18n.text("hint.default_app.dismiss")).clicked() {
                                dismiss = true;
                            }
                        });
                    });
            });
        if show_settings {
            self.settings_section = SettingsSection::FileAssociations;
            self.settings_open = true;
        }
        if show_settings || dismiss {
            self.default_app_hint = DefaultAppHint::Inactive;
        }
    }
}

fn step_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(13.0).color(theme::TEXT_PRIMARY));
}

fn default_app_status_text(
    report: Option<&DefaultAppReport>,
    checking: bool,
    i18n: I18n,
) -> String {
    let Some(report) = report.filter(|_| !checking) else {
        return i18n.text("settings.file_associations.default.status_checking");
    };
    let count = report.registered.len();
    if count == 0 {
        return i18n.text("settings.file_associations.default.status_unregistered");
    }
    if report.not_default.is_empty() {
        return i18n.with_vars(
            "settings.file_associations.default.status_all",
            &[("count", count.to_string())],
        );
    }
    i18n.with_vars(
        "settings.file_associations.default.status_some",
        &[
            ("defaulted", (count - report.not_default.len()).to_string()),
            ("count", count.to_string()),
            ("extensions", report.not_default.join(", ")),
        ],
    )
}

fn available_targets() -> Vec<FileAssociationTarget> {
    let mut targets = BASE_TARGETS.to_vec();
    extend_optional_targets(&mut targets);
    targets
}

fn extend_optional_targets(targets: &mut Vec<FileAssociationTarget>) {
    let _ = targets;
    #[cfg(feature = "native-avif")]
    targets.push(FileAssociationTarget {
        id: "avif",
        label: "AVIF",
        extensions: &[".avif"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    });
    #[cfg(all(windows, feature = "format-wic", not(feature = "native-avif")))]
    targets.push(FileAssociationTarget {
        id: "avif",
        label: "AVIF",
        extensions: &[".avif"],
        category: FileAssociationCategory::Images,
        default_selected: false,
    });
    #[cfg(feature = "native-ai")]
    targets.push(FileAssociationTarget {
        id: "ai",
        label: "Adobe Illustrator preview",
        extensions: &[".ai"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    });
    // Offered where the Windows codec is installed; see
    // `apply_system_codec_defaults`.
    #[cfg(all(windows, feature = "format-wic"))]
    targets.extend([
        FileAssociationTarget {
            id: "heic",
            label: "HEIC / HEIF",
            extensions: &[".heic", ".heif", ".hif"],
            category: FileAssociationCategory::Images,
            default_selected: false,
        },
        FileAssociationTarget {
            id: "jxr",
            label: "JPEG XR",
            extensions: &[".jxr", ".wdp", ".hdp"],
            category: FileAssociationCategory::Images,
            default_selected: false,
        },
        FileAssociationTarget {
            id: "camera-raw",
            label: "Camera RAW",
            extensions: &[
                ".dng", ".cr2", ".cr3", ".crw", ".nef", ".nrw", ".orf", ".rw2", ".pef", ".sr2",
                ".arw", ".raf", ".raw",
            ],
            category: FileAssociationCategory::Images,
            default_selected: false,
        },
    ]);
    #[cfg(feature = "format-jxl")]
    targets.push(FileAssociationTarget {
        id: "jxl",
        label: "JPEG XL",
        extensions: &[".jxl"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    });
    #[cfg(feature = "format-svg")]
    targets.push(FileAssociationTarget {
        id: "svg",
        label: "SVG",
        extensions: &[".svg", ".svgz"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    });
    // Comic 7z like CBZ; generic 7z like ZIP, opt-in because most 7z files
    // are not comics.
    #[cfg(feature = "format-7z")]
    targets.extend([
        FileAssociationTarget {
            id: "cb7",
            label: "Comic book 7Z",
            extensions: &[".cb7"],
            category: FileAssociationCategory::Comics,
            default_selected: true,
        },
        FileAssociationTarget {
            id: "7z",
            label: "Generic 7Z archive",
            extensions: &[".7z"],
            category: FileAssociationCategory::GenericArchives,
            default_selected: false,
        },
    ]);
    // Comic RAR like CBZ; generic RAR like ZIP, opt-in because most RAR
    // files are not comics.
    #[cfg(feature = "format-rar")]
    targets.extend([
        FileAssociationTarget {
            id: "cbr",
            label: "Comic book RAR",
            extensions: &[".cbr"],
            category: FileAssociationCategory::Comics,
            default_selected: true,
        },
        FileAssociationTarget {
            id: "rar",
            label: "Generic RAR archive",
            extensions: &[".rar"],
            category: FileAssociationCategory::GenericArchives,
            default_selected: false,
        },
    ]);
    #[cfg(feature = "format-pdf")]
    targets.push(FileAssociationTarget {
        id: "pdf",
        label: "PDF",
        extensions: &[".pdf"],
        category: FileAssociationCategory::GenericArchives,
        default_selected: false,
    });
}

/// Formats decoded by the user's Windows codecs (`format-wic`).
fn needs_system_codec(target: FileAssociationTarget) -> bool {
    matches!(target.id, "heic" | "jxr" | "camera-raw")
        || (!cfg!(feature = "native-avif") && target.id == "avif")
}

fn system_codec_installed(target: FileAssociationTarget, installed: &[String]) -> bool {
    target
        .extensions
        .iter()
        .any(|extension| installed.iter().any(|candidate| candidate == extension))
}

/// Extensions of the installed Windows image decoders, from the process-wide
/// probe (`formats::installed_system_codecs`, registered in `main`) run on a
/// background thread since it reads the registry; None until it finishes.
fn installed_system_codecs(ctx: &egui::Context) -> Option<std::sync::Arc<[String]>> {
    #[cfg(all(windows, feature = "format-wic"))]
    {
        use crate::core::formats;
        use std::sync::Once;
        static PROBE: Once = Once::new();
        if let Some(installed) = formats::probed_system_codecs() {
            return Some(installed);
        }
        let ctx = ctx.clone();
        PROBE.call_once(move || {
            let _ = std::thread::Builder::new()
                .name("suisuiview-codec-wait".to_owned())
                .spawn(move || {
                    // Runs the probe, or waits for the one already running.
                    formats::installed_system_codecs();
                    ctx.request_repaint();
                });
        });
        None
    }
    #[cfg(not(all(windows, feature = "format-wic")))]
    {
        let _ = ctx;
        Some(std::sync::Arc::from(Vec::new()))
    }
}

fn all_known_extensions(targets: &[FileAssociationTarget]) -> Vec<&'static str> {
    targets
        .iter()
        .flat_map(|target| target.extensions.iter().copied())
        .collect()
}

const BASE_TARGETS: &[FileAssociationTarget] = &[
    FileAssociationTarget {
        id: "jpeg",
        label: "JPEG",
        extensions: &[".jpg", ".jpeg", ".jpe", ".jfif"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "png",
        label: "PNG / APNG",
        extensions: &[".png", ".apng"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "webp",
        label: "WebP",
        extensions: &[".webp"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "bmp",
        label: "BMP",
        extensions: &[".bmp", ".dib"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "gif",
        label: "GIF",
        extensions: &[".gif"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "tiff",
        label: "TIFF",
        extensions: &[".tif", ".tiff"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "tga",
        label: "TGA",
        extensions: &[".tga"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "pnm",
        label: "PNM / PBM / PGM / PPM",
        extensions: &[".pnm", ".pbm", ".pgm", ".ppm"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "ico",
        label: "ICO",
        extensions: &[".ico"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "qoi",
        label: "QOI",
        extensions: &[".qoi"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "dds",
        label: "DDS",
        extensions: &[".dds"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "exr",
        label: "OpenEXR",
        extensions: &[".exr"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "hdr",
        label: "Radiance HDR / RGBE",
        extensions: &[".hdr", ".rgbe"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "psd",
        label: "Photoshop PSD preview",
        extensions: &[".psd"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "clip",
        label: "Clip Studio Paint CLIP preview",
        extensions: &[".clip"],
        category: FileAssociationCategory::Images,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "cbz",
        label: "Comic book ZIP",
        extensions: &[".cbz"],
        category: FileAssociationCategory::Comics,
        default_selected: true,
    },
    FileAssociationTarget {
        id: "zip",
        label: "Generic ZIP archive",
        extensions: &[".zip"],
        category: FileAssociationCategory::GenericArchives,
        default_selected: false,
    },
];

#[cfg(test)]
mod tests {
    use super::{
        available_targets, default_app_status_text, DefaultAppCheck, DefaultAppReport,
        FileAssociationCategory, FileAssociationSelection,
    };
    use crate::app::background_job::BackgroundJob;
    use crate::core::i18n::{I18n, ResolvedLanguage};
    use std::time::{Duration, Instant};

    fn report(registered: &[&str], not_default: &[&str]) -> DefaultAppReport {
        DefaultAppReport {
            registered: registered.iter().map(|e| (*e).to_owned()).collect(),
            not_default: not_default.iter().map(|e| (*e).to_owned()).collect(),
        }
    }

    #[test]
    fn hint_shows_only_for_a_registered_copy_that_is_not_yet_the_default() {
        assert!(!report(&[], &[]).hint_worth_showing());
        assert!(!report(&[".jpg", ".cbz"], &[]).hint_worth_showing());
        assert!(report(&[".jpg", ".cbz"], &[".cbz"]).hint_worth_showing());
    }

    #[test]
    fn panicking_default_app_check_clears_checking_without_losing_the_previous_report() {
        let ctx = egui::Context::default();
        let previous = report(&[".jpg"], &[]);
        let mut check = DefaultAppCheck {
            pending: BackgroundJob::default(),
            report: Some(previous.clone()),
        };
        check
            .pending
            .request(&ctx, || panic!("synthetic default app failure"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while check.checking() {
            check.poll(&ctx);
            assert!(
                Instant::now() < deadline,
                "default app check did not finish"
            );
            std::thread::yield_now();
        }
        assert_eq!(check.report, Some(previous));
    }

    #[test]
    fn status_lists_the_types_still_opening_elsewhere() {
        let i18n = I18n::resolved(ResolvedLanguage::EnUs);
        let some = default_app_status_text(
            Some(&report(&[".jpg", ".png", ".cbz"], &[".png", ".cbz"])),
            false,
            i18n,
        );
        assert!(some.contains("1 of 3"), "{some}");
        assert!(some.contains(".png, .cbz"), "{some}");
        let all = default_app_status_text(Some(&report(&[".jpg"], &[])), false, i18n);
        assert!(all.contains('1'), "{all}");
        assert_eq!(
            default_app_status_text(Some(&report(&[".jpg"], &[])), true, i18n),
            i18n.text("settings.file_associations.default.status_checking")
        );
        assert_eq!(
            default_app_status_text(None, false, i18n),
            i18n.text("settings.file_associations.default.status_checking")
        );
    }

    #[test]
    fn default_selection_includes_images_and_cbz_but_not_zip() {
        let targets = available_targets();
        let selection = FileAssociationSelection::default();
        let extensions = selection.selected_extensions(&targets);

        assert!(extensions.contains(&".jpg"));
        assert!(extensions.contains(&".clip"));
        assert!(extensions.contains(&".cbz"));
        assert!(!extensions.contains(&".zip"));
        assert_eq!(extensions.contains(&".cb7"), cfg!(feature = "format-7z"));
        assert!(!extensions.contains(&".7z"));
        assert_eq!(extensions.contains(&".cbr"), cfg!(feature = "format-rar"));
        assert!(!extensions.contains(&".rar"));
        assert!(!extensions.contains(&".pdf"));
        assert_eq!(extensions.contains(&".jxl"), cfg!(feature = "format-jxl"));
        assert_eq!(extensions.contains(&".svg"), cfg!(feature = "format-svg"));
        // Windows-codec formats wait for the codec probe.
        assert!(!extensions.contains(&".heic"));
        assert!(!extensions.contains(&".nef"));
        if cfg!(all(windows, feature = "format-wic", not(feature = "native-avif"))) {
            assert!(!extensions.contains(&".avif"));
        }
    }

    #[cfg(all(windows, feature = "format-wic"))]
    #[test]
    fn windows_codec_formats_join_the_defaults_only_where_installed() {
        let targets = available_targets();
        let installed = [
            ".heic".to_owned(),
            ".heif".to_owned(),
            ".avif".to_owned(),
            ".png".to_owned(),
        ];
        let mut selection = FileAssociationSelection::default();
        selection.apply_system_codec_defaults(&targets, &installed);
        let extensions = selection.selected_extensions(&targets);
        assert!(extensions.contains(&".heic"));
        assert!(extensions.contains(&".avif"));
        assert!(!extensions.contains(&".jxr"));
        assert!(!extensions.contains(&".nef"));

        // An existing registration is kept as it is.
        let mut registered = FileAssociationSelection {
            registration_found: true,
            ..FileAssociationSelection::default()
        };
        registered.apply_system_codec_defaults(&targets, &installed);
        assert!(!registered.selected_extensions(&targets).contains(&".heic"));
    }

    #[test]
    fn export_verified_default_installer_associations() {
        let targets = available_targets();
        let all = super::all_known_extensions(&targets);
        for extension in &all {
            assert!(crate::core::formats::is_built_in_archive_extension(extension) ||
                crate::core::formats::descriptor_for_extension(extension.trim_start_matches('.'))
                    .is_some_and(|f| f.is_image_page()), "unsupported association {extension}");
        }
        // Build-only evidence: export the same list the application actually uses.
        if let Some(path) = std::env::var_os("SUISUIVIEW_ASSOCIATIONS_MANIFEST") {
            let defaults = FileAssociationSelection::default().selected_extensions(&targets);
            let manifest = serde_json::json!({"known_extensions": all, "default_extensions": defaults});
            std::fs::write(path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        }
    }

    #[test]
    fn generic_archives_can_be_selected_as_a_separate_category() {
        let targets = available_targets();
        let mut selection = FileAssociationSelection::default();
        selection.set_category_selected(&targets, FileAssociationCategory::GenericArchives, true);
        let extensions = selection.selected_extensions(&targets);

        assert!(extensions.contains(&".zip"));
        assert_eq!(extensions.contains(&".7z"), cfg!(feature = "format-7z"));
        assert_eq!(extensions.contains(&".rar"), cfg!(feature = "format-rar"));
    }

    #[test]
    fn registered_extensions_select_the_targets_that_own_them() {
        let targets = available_targets();
        let mut selection = FileAssociationSelection::default();

        selection.select_registered(&targets, &[".cbz".to_owned(), ".jpeg".to_owned()]);

        let selected: std::collections::BTreeSet<_> = targets
            .iter()
            .filter(|target| selection.is_selected(**target))
            .map(|target| target.id)
            .collect();
        assert_eq!(selected, ["cbz", "jpeg"].into_iter().collect());
    }
}
