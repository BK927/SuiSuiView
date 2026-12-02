//! App-side pieces of the MSIX (Microsoft Store) edition. Detection and the
//! AppData redirection live in `core::package`. File associations come from
//! the package manifest, not from registry writes, which the package
//! virtualizes.

use crate::core::package;
use std::path::{Path, PathBuf};

/// `Application Id` in the package manifest (`scripts/build_msix.py`).
const PACKAGED_APP_ID: &str = "SuiSuiView";

pub(in crate::app) fn is_packaged() -> bool {
    package::is_packaged()
}

/// Application User Model ID of the packaged app, for Windows Settings links.
pub(in crate::app) fn packaged_app_user_model_id() -> Option<String> {
    package::family_name().map(|family| format!("{family}!{PACKAGED_APP_ID}"))
}

/// A path Explorer can open for `path`. Outside a package, or for files that
/// were never redirected, this is `path` itself.
pub(in crate::app) fn path_for_explorer(path: &Path) -> PathBuf {
    let real = package::real_path(path);
    if real.exists() {
        real
    } else {
        path.to_path_buf()
    }
}
