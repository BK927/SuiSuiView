//! Release builds have no console, so a panic used to close the window without
//! a word. For a main-thread panic the hook opens a notice on its own thread
//! at once: unwinding can stall in a destructor, and a modal box on the main
//! thread would re-enter the event loop from inside a window callback. Worker
//! threads catch or outlive their own panics, so they get no notice.
//!
//! Closing the notice ends the process with the usual panic exit code, after
//! giving `main` time to finish unwinding, so a stalled unwind cannot leave
//! an invisible process behind.
//!
//! Panic messages can carry book paths, titles or page names, so the report
//! keeps a message only when it is a compile-time literal.
use crate::core::i18n::{I18n, Language};
use std::any::Any;
use std::panic::{self, PanicHookInfo};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const UNWIND_GRACE: Duration = Duration::from_secs(10);
static LANGUAGE: OnceLock<Language> = OnceLock::new();
static NOTICE: Mutex<Option<(JoinHandle<()>, SyncSender<()>)>> = Mutex::new(None);

pub(crate) fn install() {
    let main_thread = thread::current().id();
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        previous(info);
        // Mirrors `windows_subsystem` in main.rs: elsewhere a console shows it.
        if cfg!(all(windows, not(debug_assertions))) && thread::current().id() == main_thread {
            open_notice(report_for(info));
        }
    }));
}

/// The notice follows the language the user picked once settings are loaded.
pub(crate) fn set_language(language: Language) {
    let _ = LANGUAGE.set(language);
}

/// Called by `main` once a panic has unwound; the open notice owns the exit.
pub(crate) fn wait_for_notice() {
    let Some((notice, unwound)) = NOTICE.lock().ok().and_then(|mut notice| notice.take()) else {
        return;
    };
    let _ = unwound.send(());
    let _ = notice.join();
}

fn open_notice(report: String) {
    let Ok(mut notice) = NOTICE.lock() else {
        return;
    };
    if notice.is_some() {
        return;
    }
    let (unwound, wait_for_unwind) = mpsc::sync_channel(1);
    let thread = thread::Builder::new()
        .name("suisuiview-panic-notice".to_owned())
        .spawn(move || {
            show(&report);
            let _ = wait_for_unwind.recv_timeout(UNWIND_GRACE);
            std::process::exit(101);
        });
    if let Ok(thread) = thread {
        *notice = Some((thread, unwound));
    }
}

fn show(report: &str) {
    let i18n = I18n::from_language(LANGUAGE.get().copied().unwrap_or_default());
    let _ = rfd::MessageDialog::new()
        .set_title(i18n.text("panic.title"))
        .set_description(i18n.with_vars("panic.body", &[("report", report.to_owned())]))
        .set_level(rfd::MessageLevel::Error)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

fn report_for(info: &PanicHookInfo<'_>) -> String {
    let location = info.location().map(|location| {
        format!(
            "{}:{}:{}",
            source_location(location.file()),
            location.line(),
            location.column()
        )
    });
    report_text(literal(info.payload()), location.as_deref())
}

/// `panic!("...")` with only literal arguments carries a `&'static str`;
/// anything formatted from runtime values arrives as a `String`.
fn literal(payload: &(dyn Any + Send)) -> Option<&'static str> {
    payload.downcast_ref::<&'static str>().copied()
}

fn report_text(literal: Option<&str>, location: Option<&str>) -> String {
    format!(
        "SuiSuiView {} ({} {})\nLocation: {}\nMessage: {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        location.unwrap_or("unknown"),
        literal.unwrap_or("(omitted: it may contain file names)"),
    )
}

/// Dependency code is located by an absolute path on the build machine, which
/// includes that user's name. Keep what follows the cargo cache root
/// (`<crate>-<version>\...`), or the last components for other paths.
fn source_location(file: &str) -> String {
    let absolute = file.starts_with(['/', '\\']) || file.get(1..2) == Some(":");
    if !absolute {
        return file.to_owned();
    }
    let parts: Vec<_> = file.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let skip = parts
        .windows(2)
        .position(|pair| pair == ["registry", "src"])
        .map(|at| at + 3)
        .or_else(|| {
            parts
                .iter()
                .position(|&p| p == "checkouts")
                .map(|at| at + 1)
        })
        .filter(|&start| start < parts.len())
        .unwrap_or(parts.len().saturating_sub(3));
    parts[skip..].join("\\")
}

#[cfg(test)]
mod tests {
    use super::{literal, report_text, source_location};

    #[test]
    fn only_literal_payloads_reach_the_report() {
        let literal_payload: Box<dyn std::any::Any + Send> = Box::new("worker channel closed");
        let formatted: Box<dyn std::any::Any + Send> =
            Box::new(format!("failed to open {}", "C:\\Users\\someone\\book.cbz"));
        assert_eq!(
            literal(literal_payload.as_ref()),
            Some("worker channel closed")
        );
        assert_eq!(literal(formatted.as_ref()), None);

        let report = report_text(None, Some("src\\app.rs:1:2"));
        assert!(report.contains("Location: src\\app.rs:1:2"));
        assert!(report.ends_with("Message: (omitted: it may contain file names)"));
        let report = report_text(Some("worker channel closed"), None);
        assert!(report.contains("Location: unknown"));
        assert!(report.ends_with("Message: worker channel closed"));
    }

    #[test]
    fn absolute_locations_keep_the_crate_but_not_the_build_machine() {
        assert_eq!(
            source_location(
                "C:\\Users\\builder\\.cargo\\registry\\src\\index-1\\wgpu-hal-25.0.2\\src\\dx12\\device.rs"
            ),
            "wgpu-hal-25.0.2\\src\\dx12\\device.rs"
        );
        assert_eq!(
            source_location(
                "/home/builder/.cargo/git/checkouts/winit-1a2b/313e5c2/src/platform_impl/windows/event_loop.rs"
            ),
            "winit-1a2b\\313e5c2\\src\\platform_impl\\windows\\event_loop.rs"
        );
        assert_eq!(
            source_location("/rustc/abc123/library/core/src/option.rs"),
            "core\\src\\option.rs"
        );
        assert_eq!(
            source_location("src\\app\\viewer.rs"),
            "src\\app\\viewer.rs"
        );
    }
}
