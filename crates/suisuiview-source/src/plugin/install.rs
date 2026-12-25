//! Adding a plugin the user picked: a `plugin.json` or the folder it is in.
//!
//! A plugin that brings its own program needs its whole folder, one that uses a
//! program the user installed only its manifest. Both end up in
//! `plugins/<id>/`, where the registry finds them, and nothing here starts a
//! program or turns a plugin on.

use super::manifest::{unknown_fields, PluginManifest, MANIFEST_FILE_NAME};
use super::registry::{claims, read_manifest, resolve_program, PluginRegistry, ProblemReason};
use super::settings::SETTINGS_FILE_NAME;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Far above any plugin; stops a folder that holds something else as well.
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Folders looked into for the program the user installed.
const MAX_SEARCHED_FOLDERS: usize = 200;
/// Staging folders newer than this may belong to another window installing now.
const STALE_STAGING_AGE: Duration = Duration::from_secs(60 * 60);

/// A plugin that was read but not installed.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub manifest: PluginManifest,
    /// The folder the manifest was found in.
    pub dir: PathBuf,
    /// Fields this version does not know, most likely typing mistakes.
    pub unknown_fields: Vec<String>,
    manifest_bytes: Vec<u8>,
}

/// The manifest `path` stands for: the one in the folder, or the file itself.
/// Browsers save a second download as `plugin (1).json`, so any JSON file that
/// reads like a manifest counts.
pub fn manifest_path(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        let manifest = path.join(MANIFEST_FILE_NAME);
        return manifest.is_file().then_some(manifest);
    }
    let name = path.file_name()?;
    let json = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
    let is_manifest = name.eq_ignore_ascii_case(MANIFEST_FILE_NAME)
        || (json
            && read_manifest(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|document| {
                    document.get("protocol").is_some() && document.get("contributes").is_some()
                }));
    (is_manifest && path.is_file()).then(|| path.to_path_buf())
}

/// Reads the plugin at `manifest` (see `manifest_path`).
pub fn read_candidate(manifest: &Path) -> Result<Candidate, ProblemReason> {
    let manifest_bytes = read_manifest(manifest)?;
    let parsed = PluginManifest::parse(&manifest_bytes).map_err(ProblemReason::Manifest)?;
    let dir = manifest.parent().unwrap_or(Path::new("")).to_path_buf();
    // The whole folder is copied, so it must be the plugin's and not, say, the
    // downloads folder its manifest was saved to.
    let folder_is_named_like_it = dir
        .file_name()
        .is_some_and(|name| name == parsed.id.as_str());
    if parsed.command.is_some() && !folder_is_named_like_it {
        return Err(ProblemReason::IdMismatch { id: parsed.id });
    }
    Ok(Candidate {
        unknown_fields: unknown_fields(&manifest_bytes),
        manifest: parsed,
        dir,
        manifest_bytes,
    })
}

impl Candidate {
    /// The program the manifest names, next to it or one folder below: that is
    /// where it is when the user unpacked the tool and put the file beside it.
    pub fn find_program(&self) -> Option<PathBuf> {
        let name = self.manifest.program.as_deref()?;
        let beside = self.dir.join(name);
        if beside.is_file() {
            return Some(beside);
        }
        let mut below: Vec<PathBuf> = fs::read_dir(&self.dir)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .take(MAX_SEARCHED_FOLDERS)
            .map(|folder| folder.join(name))
            .filter(|program| program.is_file())
            .collect();
        below.sort();
        below.into_iter().next()
    }

    /// Why the plugin would not load once it is in `plugins_dir`, or would push
    /// out one that does.
    pub fn problem(&self, plugins_dir: &Path) -> Option<ProblemReason> {
        if let Some(command) = self.manifest.command_path(&self.dir) {
            if let Err(problem) = resolve_program(&self.dir, command) {
                return Some(problem);
            }
        }
        let installed = PluginRegistry::scan(plugins_dir);
        let wanted = claims(&self.manifest);
        installed
            .plugins()
            .iter()
            .filter(|plugin| plugin.id() != self.manifest.id)
            .find_map(|plugin| {
                let claim = claims(&plugin.manifest)
                    .into_iter()
                    .find(|claim| wanted.contains(claim))?;
                Some(ProblemReason::Conflict {
                    claim,
                    owner: plugin.id().to_owned(),
                })
            })
    }

    /// Puts the plugin into `plugins_dir`, replacing an earlier version. The
    /// settings the user made for it stay.
    pub fn install(&self, plugins_dir: &Path) -> io::Result<()> {
        let target = plugins_dir.join(&self.manifest.id);
        fs::create_dir_all(plugins_dir)?;
        if same_folder(&self.dir, &target) {
            return Ok(());
        }
        // Built beside `plugins/`, so a scan never sees half a plugin.
        let parent = plugins_dir.parent().unwrap_or(plugins_dir);
        Staging::cleanup_stale(parent, &self.manifest.id, &target);
        if self.manifest.command.is_none() {
            fs::create_dir_all(&target)?;
            let staged = target.join(format!("{MANIFEST_FILE_NAME}.new"));
            fs::write(&staged, &self.manifest_bytes)?;
            return fs::rename(&staged, target.join(MANIFEST_FILE_NAME));
        }
        let staged = Staging::new(parent, StagingKind::New, &self.manifest.id)?;
        let mut budget = (MAX_FILES, MAX_BYTES);
        copy_folder(&self.dir, &staged.0, &mut budget)?;
        if !target.exists() {
            return fs::rename(&staged.0, &target);
        }
        let settings = target.join(SETTINGS_FILE_NAME);
        if settings.is_file() {
            fs::copy(&settings, staged.0.join(SETTINGS_FILE_NAME))?;
        }
        let old = Staging::new(parent, StagingKind::Old, &self.manifest.id)?;
        let retired = old.0.join("plugin");
        fs::rename(&target, &retired)?;
        fs::rename(&staged.0, &target).inspect_err(|_| {
            let _ = fs::rename(&retired, &target);
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StagingKind {
    New,
    Old,
}

impl StagingKind {
    fn label(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Old => "old",
        }
    }
}

/// A folder that is gone when this is dropped.
struct Staging(PathBuf);

impl Staging {
    fn new(parent: &Path, kind: StagingKind, id: &str) -> io::Result<Self> {
        let path = parent.join(format!(
            "plugin-{}-{id}-{}",
            kind.label(),
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    /// Cleans stale staging folders left by a crashed install of `id`. When
    /// `target` is missing and a stale backup still holds it, restores it first
    /// so the user's plugin and settings survive; keeps the backup if restoring
    /// fails.
    fn cleanup_stale(parent: &Path, id: &str, target: &Path) {
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let now = SystemTime::now();
        let mut stale_new = Vec::new();
        let mut stale_old = Vec::new();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let Some(kind) = match_staging_name(name, id) else {
                continue;
            };
            let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
                continue;
            };
            let stale = now
                .duration_since(modified)
                .is_ok_and(|age| age >= STALE_STAGING_AGE);
            if !stale {
                continue;
            }
            let path = entry.path();
            match kind {
                StagingKind::New => stale_new.push(path),
                StagingKind::Old => stale_old.push((modified, path)),
            }
        }
        for path in stale_new {
            let _ = fs::remove_dir_all(&path);
        }
        stale_old.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, path) in stale_old {
            let retired = path.join("plugin");
            let has_retired = fs::symlink_metadata(&retired).is_ok_and(|meta| meta.is_dir());
            if has_retired && !target.exists() && fs::rename(&retired, target).is_err() {
                continue;
            }
            let _ = fs::remove_dir_all(&path);
        }
    }
}

fn match_staging_name(name: &str, id: &str) -> Option<StagingKind> {
    let (kind, rest) = if let Some(rest) = name.strip_prefix("plugin-new-") {
        (StagingKind::New, rest)
    } else {
        (StagingKind::Old, name.strip_prefix("plugin-old-")?)
    };
    let pid = rest.strip_prefix(id)?.strip_prefix('-')?;
    (!pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit())).then_some(kind)
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn same_folder(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Links are not followed: a plugin's files are in its folder.
fn copy_folder(from: &Path, to: &Path, budget: &mut (usize, u64)) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            fs::create_dir(&target)?;
            copy_folder(&entry.path(), &target, budget)?;
            continue;
        }
        let bytes = entry.metadata()?.len();
        let (Some(files), Some(left)) = (budget.0.checked_sub(1), budget.1.checked_sub(bytes))
        else {
            return Err(io::Error::other("the plugin folder is too large"));
        };
        *budget = (files, left);
        fs::copy(entry.path(), &target)?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn cleanup_stale_for_test(parent: &Path, id: &str, target: &Path) {
    Staging::cleanup_stale(parent, id, target);
}
