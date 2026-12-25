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

/// Far above any plugin; stops a folder that holds something else as well.
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Folders looked into for the program the user installed.
const MAX_SEARCHED_FOLDERS: usize = 200;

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
        if self.manifest.command.is_none() {
            fs::create_dir_all(&target)?;
            let staged = target.join(format!("{MANIFEST_FILE_NAME}.new"));
            fs::write(&staged, &self.manifest_bytes)?;
            return fs::rename(&staged, target.join(MANIFEST_FILE_NAME));
        }
        // Built beside `plugins/`, so a scan never sees half a plugin.
        let parent = plugins_dir.parent().unwrap_or(plugins_dir);
        let staged = Staging::new(parent, "new", &self.manifest.id)?;
        let mut budget = (MAX_FILES, MAX_BYTES);
        copy_folder(&self.dir, &staged.0, &mut budget)?;
        if !target.exists() {
            return fs::rename(&staged.0, &target);
        }
        let settings = target.join(SETTINGS_FILE_NAME);
        if settings.is_file() {
            fs::copy(&settings, staged.0.join(SETTINGS_FILE_NAME))?;
        }
        let old = Staging::new(parent, "old", &self.manifest.id)?;
        let retired = old.0.join("plugin");
        fs::rename(&target, &retired)?;
        fs::rename(&staged.0, &target).inspect_err(|_| {
            let _ = fs::rename(&retired, &target);
        })
    }
}

/// A folder that is gone when this is dropped.
struct Staging(PathBuf);

impl Staging {
    fn new(parent: &Path, purpose: &str, id: &str) -> io::Result<Self> {
        let path = parent.join(format!("plugin-{purpose}-{id}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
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
