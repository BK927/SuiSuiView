//! Running from an MSIX package (the Microsoft Store edition).
//!
//! A packaged app's own reads and writes under AppData are redirected into the
//! package's private `LocalCache`. Processes outside the package (Explorer,
//! and child processes such as plugins, which do not inherit the package
//! identity) do not see that redirection, so any AppData path handed to them
//! must be the real one in `LocalCache`.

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

/// The real location of `path` for processes outside the package. Outside a
/// package, or for paths outside AppData, this is `path` itself. The result
/// need not exist yet.
pub fn real_path(path: &Path) -> PathBuf {
    let (Some(family), Some(local)) = (family_name(), std::env::var_os("LOCALAPPDATA")) else {
        return path.to_path_buf();
    };
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
    redirected_path(path, roaming.as_deref(), Path::new(&local), family)
        .unwrap_or_else(|| path.to_path_buf())
}

fn redirected_path(
    path: &Path,
    roaming: Option<&Path>,
    local: &Path,
    family: &str,
) -> Option<PathBuf> {
    let cache = local.join("Packages").join(family).join("LocalCache");
    if let Some(rest) = roaming.and_then(|roaming| path.strip_prefix(roaming).ok()) {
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
    use super::{is_packaged, real_path, redirected_path};
    use std::path::Path;

    const FAMILY: &str = "BK927.SuiSuiView_1a2b3c4d5e6f7";

    #[test]
    fn roaming_and_local_paths_map_into_the_package_cache() {
        let roaming = Path::new(r"C:\Users\guest\AppData\Roaming");
        let local = Path::new(r"C:\Users\guest\AppData\Local");

        assert_eq!(
            redirected_path(&roaming.join(r"SuiSuiView\data\plugins"), Some(roaming), local, FAMILY),
            Some(local.join(r"Packages\BK927.SuiSuiView_1a2b3c4d5e6f7\LocalCache\Roaming\SuiSuiView\data\plugins"))
        );
        assert_eq!(
            redirected_path(
                &local.join(r"SuiSuiView\cache"),
                Some(roaming),
                local,
                FAMILY
            ),
            Some(local.join(
                r"Packages\BK927.SuiSuiView_1a2b3c4d5e6f7\LocalCache\Local\SuiSuiView\cache"
            ))
        );
    }

    #[test]
    fn paths_outside_app_data_are_not_redirected() {
        let roaming = Path::new(r"C:\Users\guest\AppData\Roaming");
        let local = Path::new(r"C:\Users\guest\AppData\Local");

        assert_eq!(
            redirected_path(
                Path::new(r"D:\Comics\book.cbz"),
                Some(roaming),
                local,
                FAMILY
            ),
            None
        );
    }

    #[test]
    fn unpackaged_processes_keep_their_paths() {
        assert!(!is_packaged());
        let path = Path::new(r"C:\Users\guest\AppData\Roaming\SuiSuiView\data\plugins");
        assert_eq!(real_path(path), path);
    }
}
