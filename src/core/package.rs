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

pub use legacy_import::import_unpackaged_profile;

use crate::core::profile::ProfileDirs;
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
    let package = local.join("Packages").join(family);
    if path.starts_with(&package) {
        return None;
    }
    let cache = package.join("LocalCache");
    if let Ok(rest) = path.strip_prefix(roaming) {
        return Some(cache.join("Roaming").join(rest));
    }
    path.strip_prefix(local)
        .ok()
        .map(|rest| cache.join("Local").join(rest))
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
}
