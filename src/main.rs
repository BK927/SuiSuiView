#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod panic_notice;
mod single_instance;
mod startup_window;

use suisuiview::core;

use crate::core::i18n::I18n;
use crate::core::plugin::locator::is_virtual_book_path;
use crate::core::source::{classify_path, SourceKind};
use crate::core::state::{StartupProblem, StateStore};
use crate::startup_window::StartupWindowGuardMode;
use std::path::PathBuf;

const DEFAULT_WINDOW_SIZE: [f32; 2] = [1280.0, 820.0];
const MIN_WINDOW_SIZE: [f32; 2] = [860.0, 560.0];
/// winit shows the window *inside* create_window (before any post-create Rust
/// code can mask it), so the main-window flash can only be caught by the
/// guard's WH_CALLWNDPROC hook. Every renderer/placement combination holds
/// that mask until the host reveals it on the first rendered frame via
/// `reveal_main_windows()`. The retired MaskMainUntilStable mode instead
/// revealed the Glow-maximized window as soon as it reported visible, but
/// that state is winit's transient pre-paint show inside create_window, so
/// the reveal exposed an unpainted frame that winit then hid again — a
/// visible ~26ms blink at startup.
const STARTUP_WINDOW_GUARD_MODE: StartupWindowGuardMode = if cfg!(target_os = "windows") {
    StartupWindowGuardMode::MaskMainUntilRevealed
} else {
    StartupWindowGuardMode::AuxiliaryOnly
};
const RESTART_BYPASS_SINGLE_INSTANCE_ENV: &str = "SUISUIVIEW_RESTART_BYPASS_SINGLE_INSTANCE";
const GPU_DEMOTION_GLOW_RESTART_ENV: &str = "SUISUIVIEW_GPU_DEMOTION_GLOW_RESTART";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    panic_notice::install();
    match std::panic::catch_unwind(run) {
        Ok(result) => result,
        Err(payload) => {
            panic_notice::wait_for_notice();
            std::panic::resume_unwind(payload)
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Diagnostics must never fall back to the personal state after a typo in
    // their explicit profile path. Validate before any state load or IPC.
    crate::core::profile::initialize()?;
    if let Some(first_arg) = std::env::args_os().nth(1) {
        if suisuiview::cli::is_gui_cli_redirect_arg(&first_arg) {
            show_cli_redirect_message();
            return Ok(());
        }
    }

    // The Store edition's first start copies an existing ZIP or MSI profile.
    let profile_import = crate::core::package::import_unpackaged_profile();
    let _stall_session = crate::core::stall_trace::start_session();
    let store = match profile_import {
        Ok(()) => StateStore::load(),
        // A database created now would count as the Store edition's own
        // profile, and the next start would no longer copy the existing one.
        Err(error) => StateStore::without_profile(&error),
    };
    panic_notice::set_language(store.settings().language);
    let i18n = I18n::from_language(store.settings().language);
    if let Some(problem) = store.startup_problem() {
        show_startup_error(startup_problem_text(problem, i18n));
    }
    let host = HostKind::selected();
    // The native host creates its window hidden and shows it itself, so only
    // the winit host needs the flash guard's hook.
    let _startup_flash_guard = (host == HostKind::Winit)
        .then(|| startup_window::start_flash_guard(STARTUP_WINDOW_GUARD_MODE));
    // The probe tells which of the types that need a Windows codec (HEIC/HEIF,
    // JPEG XR, RAW) the settings offer as openable; registering does not probe
    // yet.
    #[cfg(all(windows, feature = "format-wic"))]
    crate::core::formats::register_system_codec_probe(
        crate::core::worker::installed_system_codec_extensions,
    );
    // Manifests only, and only when a plugin is enabled; no process starts.
    // It precedes `startup_open_path` so plugin files classify correctly.
    crate::core::plugin::runtime::install_at_startup(
        &store.settings().enabled_plugins,
        store.settings().language,
    );
    let startup_open_path = startup_open_path();

    let restart_bypasses_single_instance =
        std::env::var_os(RESTART_BYPASS_SINGLE_INSTANCE_ENV).is_some();
    let ipc_listener = if store.settings().single_instance {
        let ipc_key = store.path().display().to_string();
        // A self-restart (GPU toggle, WGPU demotion) must not hand its path back to
        // the instance it is replacing — but it still has to listen, or the setting
        // silently stops working for the rest of the session and every later open
        // from Explorer spawns another window.
        let claim = if restart_bypasses_single_instance {
            single_instance::InstanceClaim::hold(&ipc_key)
        } else {
            match single_instance::forward_or_claim(&ipc_key, startup_open_path.as_deref()) {
                single_instance::Launch::Forwarded => {
                    // A launch that opens no window on purpose: say so in
                    // the opt-in startup trace.
                    #[cfg(target_os = "windows")]
                    app::win32_host::trace::stage("forwarded", format_args!(""));
                    return Ok(());
                }
                single_instance::Launch::Primary(claim) => claim,
            }
        };
        Some(single_instance::start_listener(&ipc_key, claim))
    } else {
        None
    };

    // The custom winit host is the sole runtime. renderer_mode Wgpu takes the
    // WGPU fast-start handoff; LowMemoryGlow runs the Glow-only host; a handoff
    // failure persists the demotion and relaunches into the Glow-only host
    // (winit forbids a second event loop in one process).
    let wants_wgpu = wants_wgpu_for_startup(
        std::env::var_os(GPU_DEMOTION_GLOW_RESTART_ENV).is_some(),
        app::winit_host::glow_forced(),
        app::winit_host::enabled_for_settings(store.settings()),
    );
    if wants_wgpu {
        let mut handoff_store = store.clone();
        if let Err(error) = handoff_store.clear_fast_start_failure_notice() {
            eprintln!("SuiSuiView could not clear the previous fast-start notice: {error}");
        }
        // A successful WGPU attempt must never show an old "GPU disabled"
        // notice in this process, even if the best-effort disk cleanup raced or
        // temporarily failed. A new failure writes its own notice before restart.
        handoff_store.hide_fast_start_failure_notice_for_session();
        match run_host(
            host,
            handoff_store,
            true,
            ipc_listener,
            startup_open_path.clone(),
        ) {
            Ok(()) => Ok(()),
            Err(failure) => {
                eprintln!(
                    "SuiSuiView WGPU fast start failed at {}: {}",
                    failure.stage.key(),
                    failure.error
                );
                if !failure.stage.should_demote_gpu() {
                    show_startup_error(i18n.with_vars(
                        "startup.glow_failed",
                        &[
                            ("stage", failure.stage.key().to_owned()),
                            ("error", failure.error.clone()),
                        ],
                    ));
                    return Ok(());
                }
                // Persist LowMemoryGlow + the failure notice (to disk), then
                // relaunch: a fresh process reads the demoted setting and runs
                // the Glow-only host.
                let demotion = app::fast_start::disable_gpu_after_handoff_failure(
                    StateStore::load(),
                    &failure,
                    startup_open_path.as_deref(),
                );
                if let Err(error) = demotion {
                    eprintln!(
                        "SuiSuiView could not persist the Glow fallback; restart cancelled: {error}"
                    );
                    show_startup_error(i18n.with_vars(
                        "startup.gpu_fallback_save_failed",
                        &[("error", error.to_string())],
                    ));
                    return Ok(());
                }
                if let Err(error) =
                    app::restart_current_process_into_glow(startup_open_path.as_deref())
                {
                    eprintln!("SuiSuiView restart into Glow host failed: {error}");
                    show_startup_error(i18n.with_vars(
                        "startup.gpu_fallback_restart_failed",
                        &[("error", error.to_string())],
                    ));
                }
                Ok(())
            }
        }
    } else {
        // renderer_mode = LowMemoryGlow: the Glow-only host is the runtime.
        if let Err(failure) = run_host(host, store, false, ipc_listener, startup_open_path) {
            eprintln!(
                "SuiSuiView Glow host failed at {}: {}",
                failure.stage.key(),
                failure.error
            );
            // Release builds have no console, and there is no lower renderer to
            // fall back to, so this dialog is the only sign of the failure.
            show_startup_error(i18n.with_vars(
                "startup.glow_failed",
                &[
                    ("stage", failure.stage.key().to_owned()),
                    ("error", failure.error.clone()),
                ],
            ));
        }
        Ok(())
    }
}

/// Which window host runs the app. winit is the default; the native Win32
/// host is opt-in with `SUISUIVIEW_HOST=win32` until it has had daily use.
/// A GPU-demotion relaunch inherits the environment, so it keeps the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostKind {
    Winit,
    #[cfg(target_os = "windows")]
    Win32,
}

impl HostKind {
    fn selected() -> Self {
        #[cfg(target_os = "windows")]
        if app::win32_host::selected() {
            return Self::Win32;
        }
        Self::Winit
    }
}

#[allow(clippy::result_large_err)] // mirrors winit_host::run's return type
fn run_host(
    host: HostKind,
    store: StateStore,
    handoff_enabled: bool,
    ipc_listener: Option<single_instance::IpcListener>,
    startup_open_path: Option<PathBuf>,
) -> Result<(), app::winit_host::HostFailure> {
    let startup_open = startup_open_path
        .as_ref()
        .and_then(|path| app::start_startup_open_loader(path.clone(), &store));
    let options = app::winit_host::WinitHostOptions {
        store,
        ipc_listener,
        startup_open_path,
        startup_open,
        icon: window_icon(),
        default_window_size: DEFAULT_WINDOW_SIZE,
        min_window_size: MIN_WINDOW_SIZE,
    };
    match host {
        HostKind::Winit => app::winit_host::run(options, handoff_enabled),
        #[cfg(target_os = "windows")]
        HostKind::Win32 => app::win32_host::run(options, handoff_enabled),
    }
}

fn show_cli_redirect_message() {
    // This runs before the state is loaded, so it follows the system language.
    let message =
        I18n::from_language(crate::core::i18n::Language::Auto).text("startup.cli_redirect");
    eprintln!("{message}");

    #[cfg(target_os = "windows")]
    {
        let _ = rfd::MessageDialog::new()
            .set_title("SuiSuiView CLI")
            .set_description(message)
            .set_level(rfd::MessageLevel::Info)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
}

fn wants_wgpu_for_startup(
    demotion_glow_restart: bool,
    glow_forced: bool,
    wgpu_setting: bool,
) -> bool {
    !demotion_glow_restart && !glow_forced && wgpu_setting
}

fn startup_problem_text(problem: &StartupProblem, i18n: I18n) -> String {
    match problem {
        StartupProblem::DatabaseReplaced { kept_as } => {
            i18n.with_vars("startup.database_replaced", &[("name", kept_as.clone())])
        }
        StartupProblem::SettingsReset => i18n.text("startup.settings_reset"),
        StartupProblem::Unavailable { error } => {
            i18n.with_vars("startup.data_unavailable", &[("error", error.clone())])
        }
    }
}

fn show_startup_error(description: String) {
    #[cfg(target_os = "windows")]
    {
        let _ = rfd::MessageDialog::new()
            .set_title("SuiSuiView")
            .set_description(description)
            .set_level(rfd::MessageLevel::Error)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }

    #[cfg(not(target_os = "windows"))]
    let _ = description;
}

fn startup_open_path() -> Option<PathBuf> {
    let _stall_scope =
        crate::core::stall_trace::scope(crate::core::stall_trace::Stage::StartupPath);
    startup_path_from(std::env::args_os().skip(1).map(PathBuf::from))
}

/// The first argument the app can open, else the first that is a file at all,
/// so that the window says why it cannot open that one. Made absolute: books
/// are remembered by path, and a running window that takes the path over has
/// another working folder.
fn startup_path_from(args: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    let args: Vec<PathBuf> = args.collect();
    let openable = args.iter().find(|path| {
        matches!(
            classify_path(path),
            SourceKind::Folder
                | SourceKind::ZipCbz
                | SourceKind::SingleImage
                | SourceKind::PluginFile
                | SourceKind::PluginRemote
        )
    });
    let path = openable.or_else(|| args.iter().find(|path| path.is_file()))?;
    if is_virtual_book_path(path) {
        return Some(path.clone());
    }
    Some(std::path::absolute(path).unwrap_or_else(|_| path.clone()))
}

fn window_icon() -> egui::IconData {
    let image = image::load_from_memory(include_bytes!("../assets/app-icon.ico"))
        .expect("embedded app icon should be a valid ICO")
        .into_rgba8();
    let width = image.width();
    let height = image.height();

    egui::IconData {
        rgba: image.into_raw(),
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::{startup_path_from, wants_wgpu_for_startup, window_icon};
    use std::path::{Path, PathBuf};

    #[test]
    fn embedded_window_icon_loads_from_ico() {
        let icon = window_icon();

        assert!(icon.width > 0);
        assert!(icon.height > 0);
        assert!(icon.width <= 256);
        assert!(icon.height <= 256);
        assert_eq!(
            icon.rgba.len(),
            icon.width as usize * icon.height as usize * 4
        );
    }

    #[test]
    fn demotion_restart_overrides_wgpu_setting_for_one_launch() {
        assert!(!wants_wgpu_for_startup(true, false, true));
        assert!(wants_wgpu_for_startup(false, false, true));
        assert!(!wants_wgpu_for_startup(false, false, false));
        assert!(!wants_wgpu_for_startup(false, true, true));
    }

    fn startup_path(args: &[&Path]) -> Option<PathBuf> {
        startup_path_from(args.iter().map(|arg| arg.to_path_buf()))
    }

    #[test]
    fn a_relative_startup_path_is_made_absolute() {
        let path = startup_path(&[Path::new("book.cbz")]).unwrap();
        assert!(path.is_absolute(), "{}", path.display());
        assert!(path.ends_with("book.cbz"));

        // A plugin's address is not a file path.
        let address = Path::new("suisui-plugin:demo/shelf/book");
        assert_eq!(startup_path(&[address]).as_deref(), Some(address));
    }

    #[test]
    fn a_startup_file_the_app_cannot_read_is_passed_on_to_be_explained() {
        let dir = std::env::temp_dir().join(format!("suisuiview-startup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let notes = dir.join("notes.pdfx");
        std::fs::write(&notes, b"notes").unwrap();
        let book = dir.join("book.cbz");
        let switch = Path::new("--unknown");

        assert_eq!(startup_path(&[switch, &notes]), Some(notes.clone()));
        assert_eq!(startup_path(&[&notes, &book]), Some(book.clone()));
        assert_eq!(startup_path(&[switch]), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
