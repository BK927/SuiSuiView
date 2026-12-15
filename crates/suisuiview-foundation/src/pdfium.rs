//! The process's one PDFium binding, shared by PDF books (`format-pdf`) and
//! PDF-compatible AI pages (`native-ai`).
//!
//! pdfium-render keeps a single global binding: a second
//! `Pdfium::bind_to_library` fails with "already initialized", and two first
//! binds racing on different threads panic in `Pdfium::new`. Every PDFium
//! user must therefore go through [`app_local_pdfium`].
//!
//! PDFium is late-bound from the executable's directory only, never from a
//! system library path.

use pdfium_render::prelude::Pdfium;
use std::sync::OnceLock;

/// The app-local PDFium, bound on first use. A failure (no library beside the
/// executable) is kept for the rest of the process.
pub fn app_local_pdfium() -> Result<&'static Pdfium, String> {
    static PDFIUM: OnceLock<Result<Pdfium, String>> = OnceLock::new();
    PDFIUM
        .get_or_init(bind_app_local_pdfium)
        .as_ref()
        .map_err(Clone::clone)
}

fn bind_app_local_pdfium() -> Result<Pdfium, String> {
    let exe_path = std::env::current_exe()
        .map_err(|error| format!("failed to locate current executable: {error}"))?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "current executable has no containing directory".to_owned())?;
    let library_path = Pdfium::pdfium_platform_library_name_at_path(exe_dir);
    let bindings = Pdfium::bind_to_library(&library_path).map_err(|error| {
        format!(
            "PDFium must be next to the executable ({}): {error}",
            library_path.display()
        )
    })?;
    Ok(Pdfium::new(bindings))
}

#[cfg(test)]
mod tests {
    use super::app_local_pdfium;

    #[test]
    fn every_caller_gets_the_same_binding_or_the_same_error() {
        let results: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| app_local_pdfium().map(|pdfium| pdfium as *const _ as usize))
            })
            .map(|thread| thread.join().expect("binding PDFium must not panic"))
            .collect();
        assert!(results.windows(2).all(|pair| pair[0] == pair[1]));
        if let Err(error) = &results[0] {
            assert!(error.contains("next to the executable"), "{error}");
        }
    }
}
