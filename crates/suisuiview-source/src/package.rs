//! Running from an MSIX package (the Microsoft Store edition).
//!
//! The Store edition keeps its profile in the package's own folders, by their
//! real paths: `LocalState\data` for settings, book records and plugins, and
//! `LocalCache` for regenerable thumbnails. Windows removes both when the app
//! is uninstalled. Plain AppData paths are avoided because the package only
//! partly redirects them: on a PC that already has ZIP or MSI data, existing
//! files are changed in place while new files go to the package, which would
//! split one profile across two places. `legacy_import` copies that existing
//! data once instead.
//!
//! Processes outside the package (Explorer, and child processes such as
//! plugins, which do not inherit the package identity) do not see AppData
//! redirection, so a redirected path handed to them must be the real one
//! (`real_path`).

mod legacy_import;

pub use legacy_import::{import_profile_into, import_unpackaged_profile};

use crate::profile::ProfileDirs;
use directories::BaseDirs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The package family name when running from an MSIX package.
pub fn family_name() -> Option<&'static str> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(read_family_name).as_deref()
}

pub fn is_packaged() -> bool {
    family_name().is_some()
}

/// The Store edition's profile folders. `None` outside a package.
pub fn store_dirs() -> Option<ProfileDirs> {
    let family = family_name()?;
    let dirs = BaseDirs::new()?;
    Some(store_dirs_in(dirs.data_local_dir(), family))
}

fn store_dirs_in(local: &Path, family: &str) -> ProfileDirs {
    let package = local.join("Packages").join(family);
    ProfileDirs {
        data: package.join("LocalState").join("data"),
        cache: package.join("LocalCache"),
    }
}

/// The real location of `path` for processes outside the package. Outside a
/// package, for paths outside AppData, and for paths already inside the
/// package's own folders, this is `path` itself. The result need not exist yet.
pub fn real_path(path: &Path) -> PathBuf {
    let (Some(family), Some(dirs)) = (family_name(), BaseDirs::new()) else {
        return path.to_path_buf();
    };
    redirected_path(path, dirs.config_dir(), dirs.data_local_dir(), family)
        .unwrap_or_else(|| path.to_path_buf())
}

fn redirected_path(path: &Path, roaming: &Path, local: &Path, family: &str) -> Option<PathBuf> {
    let normalized = strip_verbatim_prefix(path);
    let normalized = normalized.as_ref();
    let roaming = strip_verbatim_prefix(roaming);
    let local = strip_verbatim_prefix(local);
    let package = local.join("Packages").join(family);
    if strip_prefix_case_insensitive(normalized, &package).is_some() {
        return None;
    }
    let cache = package.join("LocalCache");
    if let Some(rest) = strip_prefix_case_insensitive(normalized, roaming.as_ref()) {
        return Some(cache.join("Roaming").join(rest));
    }
    strip_prefix_case_insensitive(normalized, local.as_ref())
        .map(|rest| cache.join("Local").join(rest))
}

/// Remove the Windows `\\?\` verbatim prefix (converting `\\?\UNC\server\share`
/// to `\\server\share`) so prefix comparisons and Explorer hand-offs match
/// ordinary paths.
pub fn strip_verbatim_prefix(path: &Path) -> std::borrow::Cow<'_, Path> {
    let Some(raw) = path.to_str() else {
        return std::borrow::Cow::Borrowed(path);
    };
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return std::borrow::Cow::Owned(PathBuf::from(format!(r"\\{unc}")));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return std::borrow::Cow::Owned(PathBuf::from(rest));
    }
    std::borrow::Cow::Borrowed(path)
}

fn strip_prefix_case_insensitive(path: &Path, prefix: &Path) -> Option<PathBuf> {
    let mut path_components = path.components();
    for prefix_component in prefix.components() {
        let path_component = path_components.next()?;
        if !components_equal_case_insensitive(path_component, prefix_component) {
            return None;
        }
    }
    Some(path_components.as_path().to_path_buf())
}

fn components_equal_case_insensitive(
    left: std::path::Component<'_>,
    right: std::path::Component<'_>,
) -> bool {
    left.as_os_str()
        .to_string_lossy()
        .to_lowercase()
        == right.as_os_str().to_string_lossy().to_lowercase()
}

fn read_family_name() -> Option<String> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;

    let mut length = 0u32;
    // An unpackaged process gets APPMODEL_ERROR_NO_PACKAGE here.
    let status = unsafe { GetCurrentPackageFamilyName(&mut length, std::ptr::null_mut()) };
    if status != ERROR_INSUFFICIENT_BUFFER || length == 0 {
        return None;
    }
    let mut buffer = vec![0u16; length as usize];
    let status = unsafe { GetCurrentPackageFamilyName(&mut length, buffer.as_mut_ptr()) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

#[cfg(test)]
mod tests {
    use super::{is_packaged, real_path, redirected_path, store_dirs, store_dirs_in};
    use std::path::Path;

    const FAMILY: &str = "BK927.SuiSuiView_1a2b3c4d5e6f7";

    #[test]
    fn roaming_and_local_paths_map_into_the_package_cache() {
        let roaming = Path::new(r"C:\Users\guest\AppData\Roaming");
        let local = Path::new(r"C:\Users\guest\AppData\Local");

        assert_eq!(
            redirected_path(&roaming.join(r"SuiSuiView\data\plugins"), roaming, local, FAMILY),
            Some(local.join(r"Packages\BK927.SuiSuiView_1a2b3c4d5e6f7\LocalCache\Roaming\SuiSuiView\data\plugins"))
        );
        assert_eq!(
            redirected_path(&local.join(r"SuiSuiView\cache"), roaming, local, FAMILY),
            Some(local.join(
                r"Packages\BK927.SuiSuiView_1a2b3c4d5e6f7\LocalCache\Local\SuiSuiView\cache"
            ))
        );
    }

    #[test]
    fn paths_outside_app_data_and_inside_the_package_are_not_redirected() {
        let roaming = Path::new(r"C:\Users\guest\AppData\Roaming");
        let local = Path::new(r"C:\Users\guest\AppData\Local");

        assert_eq!(
            redirected_path(Path::new(r"D:\Comics\book.cbz"), roaming, local, FAMILY),
            None
        );
        let store = store_dirs_in(local, FAMILY);
        for path in [
            store.data.join("state.json"),
            store.cache.join("bookmark-thumbnails"),
        ] {
            assert_eq!(redirected_path(&path, roaming, local, FAMILY), None);
        }
    }

    #[test]
    fn store_profile_uses_the_package_folders() {
        let local = Path::new(r"C:\Users\guest\AppData\Local");
        let store = store_dirs_in(local, FAMILY);
        assert_eq!(
            store.data,
            local.join(r"Packages\BK927.SuiSuiView_1a2b3c4d5e6f7\LocalState\data")
        );
        assert_eq!(
            store.cache,
            local.join(r"Packages\BK927.SuiSuiView_1a2b3c4d5e6f7\LocalCache")
        );
    }

    #[test]
    fn unpackaged_processes_keep_their_paths() {
        assert!(!is_packaged());
        assert!(store_dirs().is_none());
        let path = Path::new(r"C:\Users\guest\AppData\Roaming\SuiSuiView\data\plugins");
        assert_eq!(real_path(path), path);
    }

    #[test]
    fn redirected_path_handles_case_differences_and_verbatim_prefixes() {
        let roaming = Path::new(r"C:\Users\guest\AppData\Roaming");
        let local = Path::new(r"C:\Users\guest\AppData\Local");

        assert_eq!(
            redirected_path(
                Path::new(r"\\?\c:\users\guest\appdata\roaming\SuiSuiView\data\plugins"),
                roaming,
                local,
                FAMILY
            ),
            Some(local.join(
                r"Packages\BK927.SuiSuiView_1a2b3c4d5e6f7\LocalCache\Roaming\SuiSuiView\data\plugins"
            ))
        );
        assert_eq!(
            redirected_path(
                Path::new(r"\\?\C:\USERS\GUEST\APPDATA\LOCAL\Packages\BK927.SuiSuiView_1a2b3c4d5e6f7\LocalState\data\state.json"),
                roaming,
                local,
                FAMILY
            ),
            None
        );
        assert_eq!(
            super::strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\book.cbz")),
            Path::new(r"\\server\share\book.cbz")
        );
    }
}
