//! Which profile this process uses, and process-scoped state isolation for
//! local diagnostics. Validation happens before state loading; an invalid
//! override can never fall back to user data.
use directories::ProjectDirs;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

pub const PROFILE_DIR_ENV: &str = "SUISUIVIEW_PROFILE_DIR";
/// The profile's state database (`suisuiview-state`), in the data folder.
/// SQLite keeps `-wal` and `-shm` files beside it while the app runs.
pub const STATE_DATABASE_FILE: &str = "suisuiview.db";
static PROFILE_OVERRIDE: OnceLock<Result<Option<PathBuf>, ProfileError>> = OnceLock::new();

/// The folders of one profile: `data` holds the state database (and the 1.0
/// `state.json` and `books\` it was imported from) and `plugins\`; `cache` holds regenerable files such as bookmark thumbnails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileDirs {
    pub data: PathBuf,
    pub cache: PathBuf,
}

/// The profile this process uses: the isolated override, the package's own
/// folders in the Store edition (`core::package`), or the per-user folders of
/// the ZIP and MSI editions. `Err` only for an invalid override, which
/// `initialize` reports at startup; `None` when Windows reports no user
/// folders.
pub fn dirs() -> Result<Option<ProfileDirs>, ProfileError> {
    Ok(match override_directory()? {
        Some(directory) => Some(ProfileDirs {
            data: directory.to_path_buf(),
            cache: directory.join("cache"),
        }),
        None => crate::package::store_dirs().or_else(unpackaged_dirs),
    })
}

/// The per-user folders of the ZIP and MSI editions. The Store edition only
/// reads them, once, to import an existing profile.
pub fn unpackaged_dirs() -> Option<ProfileDirs> {
    let dirs = ProjectDirs::from("", "", "SuiSuiView")?;
    Some(ProfileDirs {
        data: dirs.data_dir().to_path_buf(),
        cache: dirs.cache_dir().to_path_buf(),
    })
}

#[derive(Debug, Clone)]
pub struct ProfileError(String);

impl std::fmt::Display for ProfileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{PROFILE_DIR_ENV}: {}", self.0)
    }
}

impl std::error::Error for ProfileError {}

/// Freeze the environment once per process, including self-restarts which
/// inherit the override. This does not create or rename any directory.
pub fn initialize() -> Result<(), ProfileError> {
    override_directory().map(|_| ())
}

pub fn override_directory() -> Result<Option<&'static Path>, ProfileError> {
    PROFILE_OVERRIDE
        .get_or_init(|| {
            let Some(value) = std::env::var_os(PROFILE_DIR_ENV) else {
                return Ok(None);
            };
            let protected: Vec<PathBuf> = [unpackaged_dirs(), crate::package::store_dirs()]
                .into_iter()
                .flatten()
                .flat_map(|dirs| [dirs.data, dirs.cache])
                .collect();
            validate_override(&value, &protected).map(Some)
        })
        .as_ref()
        .map(|value| value.as_deref())
        .map_err(Clone::clone)
}

/// `protected` are the user's real profile folders, which the override must
/// neither be inside nor contain.
fn validate_override(value: &OsStr, protected: &[PathBuf]) -> Result<PathBuf, ProfileError> {
    let path = Path::new(value);
    if value.is_empty() || !path.is_absolute() {
        return Err(ProfileError(
            "expected a nonempty absolute directory path".into(),
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(ProfileError(
            "parent-directory components are not allowed".into(),
        ));
    }
    if path.parent().is_none() {
        return Err(ProfileError(
            "a filesystem root is not an isolated profile".into(),
        ));
    }
    let directory = resolve_existing_ancestor(path)?;
    if directory.exists() && !directory.is_dir() {
        return Err(ProfileError("the profile path is not a directory".into()));
    }
    for normal in protected {
        let normal = resolve_existing_ancestor(normal)?;
        if contains_path(&directory, &normal) || contains_path(&normal, &directory) {
            return Err(ProfileError(
                "the override overlaps the normal user profile".into(),
            ));
        }
    }
    // Existing links must not redirect a nominally isolated profile's state or
    // write locks back into another directory. Missing entries remain lazy.
    for entry in [
        STATE_DATABASE_FILE,
        "suisuiview.db-wal",
        "suisuiview.db-shm",
        "suisuiview.db-journal",
        "suisuiview.db.write.lock",
        "state.json",
        "state.json.write.lock",
        "books",
        "books/.write.lock",
        "plugins",
        "cache",
        "cache/bookmark-thumbnails",
    ] {
        let resolved = resolve_existing_ancestor(&directory.join(entry))?;
        if !contains_path(&directory, &resolved) {
            return Err(ProfileError(format!(
                "{entry} points outside the isolated profile"
            )));
        }
    }
    Ok(directory)
}

fn resolve_existing_ancestor(path: &Path) -> Result<PathBuf, ProfileError> {
    let mut ancestor = path;
    let mut missing = Vec::new();
    loop {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let mut resolved = std::fs::canonicalize(ancestor).map_err(|error| {
                    ProfileError(format!("cannot resolve the profile path: {error}"))
                })?;
                if !missing.is_empty() && !resolved.is_dir() {
                    return Err(ProfileError("a profile parent is not a directory".into()));
                }
                for component in missing.into_iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let component = ancestor.file_name().ok_or_else(|| {
                    ProfileError("the profile has no accessible existing parent".into())
                })?;
                missing.push(component);
                ancestor = ancestor.parent().ok_or_else(|| {
                    ProfileError("the profile has no accessible existing parent".into())
                })?;
            }
            Err(error) => {
                return Err(ProfileError(format!(
                    "cannot inspect the profile path: {error}"
                )))
            }
        }
    }
}

fn contains_path(directory: &Path, path: &Path) -> bool {
    #[cfg(windows)]
    {
        // Canonicalization resolves aliases; case folding also covers the
        // not-yet-created suffix on Windows' case-insensitive default volumes.
        PathBuf::from(path.to_string_lossy().to_lowercase())
            .starts_with(PathBuf::from(directory.to_string_lossy().to_lowercase()))
    }
    #[cfg(not(windows))]
    path.starts_with(directory)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        std::env::temp_dir().join(format!(
            "suisuiview-profile-validation-{}",
            std::process::id()
        ))
    }

    #[test]
    fn profile_override_rejects_empty_relative_parent_and_root_paths() {
        for path in [
            PathBuf::new(),
            PathBuf::from("relative-profile"),
            root().join("../escape"),
        ] {
            assert!(validate_override(path.as_os_str(), &[]).is_err());
        }
        let root_path = root().ancestors().last().unwrap().to_path_buf();
        assert!(validate_override(root_path.as_os_str(), &[]).is_err());
    }

    #[test]
    fn profile_override_rejects_normal_profile_overlap() {
        let normal = root().join("personal");
        for path in [normal.clone(), normal.join("test"), root()] {
            assert!(validate_override(path.as_os_str(), std::slice::from_ref(&normal)).is_err());
        }
    }

    #[test]
    fn profile_override_accepts_missing_isolated_directory_without_creating_it() {
        let path = root().join("isolated");
        let normal = root().join("personal");
        let resolved = validate_override(path.as_os_str(), std::slice::from_ref(&normal)).unwrap();
        assert!(resolved.is_absolute());
        assert!(!path.exists());
        assert!(resolved.ends_with("isolated"));
    }

    #[test]
    fn profile_override_rejects_existing_file_as_directory() {
        let executable = std::env::current_exe().unwrap();
        assert!(validate_override(executable.as_os_str(), &[]).is_err());
        assert!(validate_override(executable.join("child").as_os_str(), &[]).is_err());
    }
}
