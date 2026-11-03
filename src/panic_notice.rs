//! Release builds have no console, so a panic used to close the window without
//! a word. The hook records a report for main-thread panics, and `main` shows
//! it after the event loop has unwound: a modal box inside a window callback
//! would re-enter the event loop. Worker threads catch or outlive their own
//! panics, so they get no dialog.
//!
//! Panic messages can carry book paths, titles or page names, so the report
//! keeps a message only when it is a compile-time literal.
use crate::core::i18n::{I18n, Language};
use std::panic::{self, PanicHookInfo};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, ThreadId};

static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();
static LANGUAGE: OnceLock<Language> = OnceLock::new();
static REPORT: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn install() {
    let _ = MAIN_THREAD.set(thread::current().id());
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if MAIN_THREAD.get() == Some(&thread::current().id()) {
            if let Ok(mut report) = REPORT.lock() {
                report.get_or_insert_with(|| report_for(info));
            }
        }
        previous(info);
    }));
}

/// The dialog follows the language the user picked once settings are loaded.
pub(crate) fn set_language(language: Language) {
    let _ = LANGUAGE.set(language);
}

pub(crate) fn show_recorded() {
    let Some(report) = REPORT.lock().ok().and_then(|mut report| report.take()) else {
        return;
    };
    if cfg!(any(debug_assertions, not(target_os = "windows"))) {
        return; // The console already shows the panic.
    }
    let i18n = I18n::from_language(LANGUAGE.get().copied().unwrap_or_default());
    let _ = rfd::MessageDialog::new()
        .set_title(i18n.text("panic.title"))
        .set_description(i18n.with_vars("panic.body", &[("report", report)]))
        .set_level(rfd::MessageLevel::Error)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

fn report_for(info: &PanicHookInfo<'_>) -> String {
    let literal = info.payload().downcast_ref::<&'static str>().copied();
    let location = info.location().map(|location| {
        format!(
            "{}:{}:{}",
            source_location(location.file()),
            location.line(),
            location.column()
        )
    });
    report_text(literal, location.as_deref(), thread::current().name())
}

fn report_text(literal: Option<&str>, location: Option<&str>, thread: Option<&str>) -> String {
    format!(
        "SuiSuiView {} ({} {})\nThread: {}\nLocation: {}\nMessage: {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        thread.unwrap_or("unnamed"),
        location.unwrap_or("unknown"),
        literal.unwrap_or("(omitted: it may contain file names)"),
    )
}

/// Dependency code is located by an absolute path on the build machine, which
/// includes that user's name; its last components still identify the crate.
fn source_location(file: &str) -> String {
    let absolute = file.starts_with(['/', '\\']) || file.get(1..2) == Some(":");
    if !absolute {
        return file.to_owned();
    }
    let parts: Vec<_> = file.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    parts[parts.len().saturating_sub(3)..].join("\\")
}

#[cfg(test)]
mod tests {
    use super::{report_text, source_location};

    #[test]
    fn report_keeps_literal_messages_and_omits_formatted_ones() {
        let literal = report_text(Some("worker channel closed"), Some("src\\app.rs:1:2"), None);
        assert!(literal.contains("Message: worker channel closed"));
        assert!(literal.contains("Location: src\\app.rs:1:2"));
        assert!(literal.contains("Thread: unnamed"));

        let formatted = report_text(None, None, Some("main"));
        assert!(formatted.contains("Message: (omitted: it may contain file names)"));
        assert!(formatted.contains("Location: unknown"));
        assert!(formatted.contains("Thread: main"));
    }

    #[test]
    fn absolute_locations_lose_the_build_machine_prefix() {
        assert_eq!(
            source_location(
                "C:\\Users\\builder\\.cargo\\registry\\src\\index-1\\egui-0.32.3\\src\\context.rs"
            ),
            "egui-0.32.3\\src\\context.rs"
        );
        assert_eq!(
            source_location("/home/builder/.cargo/registry/src/x/zip-9.1.0/src/read.rs"),
            "zip-9.1.0\\src\\read.rs"
        );
        assert_eq!(
            source_location("src\\app\\viewer.rs"),
            "src\\app\\viewer.rs"
        );
    }
}
