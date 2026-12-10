use super::settings::setting_group;
use super::ui::theme;
use super::{platform, SuiSuiViewApp};
use crate::core::i18n::I18n;
use egui::{self, RichText};
use std::collections::BTreeSet;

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
        if platform::is_packaged() {
            self.show_packaged_file_association_note(ui, i18n);
            return;
        }
        let all_targets = available_targets();
        self.file_association_selection
            .sync_with_registration(&all_targets);
        self.file_association_selection
            .retain_available_targets(&all_targets);
        // Windows-codec formats are listed only where the codec is installed.
        let installed = installed_system_codecs(ui.ctx());
        if let Some(installed) = installed {
            self.file_association_selection
                .apply_system_codec_defaults(&all_targets, installed);
        }
        let targets: Vec<_> = all_targets
            .iter()
            .copied()
            .filter(|target| {
                !needs_system_codec(*target)
                    || installed.is_some_and(|installed| system_codec_installed(*target, installed))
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

    /// The Store package declares its file types in its manifest, so there is
    /// nothing to register here; only the Windows default-app choice remains.
    fn show_packaged_file_association_note(&mut self, ui: &mut egui::Ui, i18n: I18n) {
        setting_group(
            ui,
            &i18n.text("settings.file_associations.actions.title"),
            &i18n.text("settings.file_associations.packaged_desc"),
            |ui| {
                if ui
                    .button(i18n.text("settings.file_associations.open_default_apps"))
                    .clicked()
                {
                    self.open_windows_default_apps(i18n);
                }
            },
        );
    }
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
}

/// Formats decoded by the user's Windows codecs (`format-wic`).
fn needs_system_codec(target: FileAssociationTarget) -> bool {
    matches!(target.id, "heic" | "jxr" | "camera-raw")
}

fn system_codec_installed(target: FileAssociationTarget, installed: &[String]) -> bool {
    target
        .extensions
        .iter()
        .any(|extension| installed.iter().any(|candidate| candidate == extension))
}

/// Extensions of the installed Windows image decoders, probed once on a
/// background thread (it reads the registry); None until it finishes.
fn installed_system_codecs(ctx: &egui::Context) -> Option<&'static [String]> {
    #[cfg(all(windows, feature = "format-wic"))]
    {
        use std::sync::{Once, OnceLock};
        static INSTALLED: OnceLock<Vec<String>> = OnceLock::new();
        static PROBE: Once = Once::new();
        if let Some(installed) = INSTALLED.get() {
            return Some(installed);
        }
        let ctx = ctx.clone();
        PROBE.call_once(move || {
            let _ = std::thread::Builder::new()
                .name("suisuiview-codec-probe".to_owned())
                .spawn(move || {
                    let _ = INSTALLED.set(crate::core::worker::installed_system_codec_extensions());
                    ctx.request_repaint();
                });
        });
        None
    }
    #[cfg(not(all(windows, feature = "format-wic")))]
    {
        let _ = ctx;
        Some(&[])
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
    use super::{available_targets, FileAssociationCategory, FileAssociationSelection};

    #[test]
    fn default_selection_includes_images_and_cbz_but_not_zip() {
        let targets = available_targets();
        let selection = FileAssociationSelection::default();
        let extensions = selection.selected_extensions(&targets);

        assert!(extensions.contains(&".jpg"));
        assert!(extensions.contains(&".cbz"));
        assert!(!extensions.contains(&".zip"));
        assert_eq!(extensions.contains(&".cb7"), cfg!(feature = "format-7z"));
        assert!(!extensions.contains(&".7z"));
        assert_eq!(extensions.contains(&".jxl"), cfg!(feature = "format-jxl"));
        assert_eq!(extensions.contains(&".svg"), cfg!(feature = "format-svg"));
        // Windows-codec formats wait for the codec probe.
        assert!(!extensions.contains(&".heic"));
        assert!(!extensions.contains(&".nef"));
    }

    #[cfg(all(windows, feature = "format-wic"))]
    #[test]
    fn windows_codec_formats_join_the_defaults_only_where_installed() {
        let targets = available_targets();
        let installed = [".heic".to_owned(), ".heif".to_owned(), ".png".to_owned()];
        let mut selection = FileAssociationSelection::default();
        selection.apply_system_codec_defaults(&targets, &installed);
        let extensions = selection.selected_extensions(&targets);
        assert!(extensions.contains(&".heic"));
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
