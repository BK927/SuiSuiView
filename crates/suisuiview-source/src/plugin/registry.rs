//! Discovery: each plugin lives in `plugins/<id>/plugin.json` inside the
//! profile directory. Scanning reads manifests only and never starts a
//! plugin, but it does file I/O, so it runs off the UI thread.
//!
//! Claims are resolved in plugin-id order: when two plugins claim the same
//! extension or scheme, the first one loads and the later one is reported.

use super::install::read_candidate;
use super::manifest::{
    ManifestError, PluginManifest, SourceContribution, MANIFEST_FILE_NAME, MAX_MANIFEST_BYTES,
};
use super::page_tool::{PageTool, ToolProgram};
use super::settings::SettingsProblem;
use super::transport::{exe_substitute, CommandLauncher};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const PLUGINS_DIR_NAME: &str = "plugins";

/// `plugins/` next to `state.json`. An invalid isolated profile yields `None`
/// rather than falling back to the user's own plugins.
///
/// Plugin processes run without the package identity, so in the Store edition
/// they need the real path, which the package's profile folders already are.
pub fn default_plugins_dir() -> Option<PathBuf> {
    let dirs = crate::profile::dirs().ok()??;
    Some(dirs.data.join(PLUGINS_DIR_NAME))
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstalledPlugin {
    pub dir: PathBuf,
    pub manifest: PluginManifest,
    /// Effective setting values read with the manifest (`settings.rs`), so
    /// starting a plugin reads no file.
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// Why a present `settings.json` could not be used, if it was unreadable.
    pub settings_problem: Option<SettingsProblem>,
    /// The executable the scan checked lies inside `dir`, links resolved,
    /// and the one launched: the command, or `<command>.exe` where Windows
    /// would start that instead. `None` without a command.
    pub program: Option<PathBuf>,
}

impl InstalledPlugin {
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    /// Starts the program the plugin talks through, if it has one.
    pub fn launcher(&self) -> Option<CommandLauncher> {
        Some(CommandLauncher {
            program: self.program.clone()?,
            args: self.manifest.args.iter().map(Into::into).collect(),
            current_dir: self.dir.clone(),
        })
    }

    pub fn page_tools(&self) -> impl Iterator<Item = PageTool> + '_ {
        let manifest = &self.manifest;
        manifest.contributes.page_tools.iter().filter_map(|tool| {
            let program = match (&self.program, &manifest.program) {
                (Some(bundled), _) => ToolProgram::Bundled(bundled.clone()),
                (None, Some(name)) => ToolProgram::Installed(name.clone()),
                (None, None) => return None,
            };
            Some(PageTool {
                plugin_id: manifest.id.clone(),
                name: tool.title.clone().unwrap_or_else(|| manifest.name.clone()),
                program,
                tool: tool.clone(),
            })
        })
    }
}

/// A plugin directory that did not load. `dir_name` is the folder name only,
/// never a full path.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginProblem {
    pub dir_name: String,
    pub reason: ProblemReason,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProblemReason {
    Unreadable(String),
    Manifest(ManifestError),
    /// The manifest id differs from its folder name.
    IdMismatch {
        id: String,
    },
    MissingCommand,
    /// A claim (`extension rar`, `scheme arca`) already belongs to another plugin.
    Conflict {
        claim: String,
        owner: String,
    },
}

impl std::fmt::Display for ProblemReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(detail) => {
                write!(formatter, "{MANIFEST_FILE_NAME} unreadable: {detail}")
            }
            Self::Manifest(error) => write!(formatter, "{error}"),
            Self::IdMismatch { id } => write!(formatter, "id {id:?} differs from the folder name"),
            Self::MissingCommand => formatter.write_str("the plugin command file is missing"),
            Self::Conflict { claim, owner } => {
                write!(formatter, "{claim} already belongs to {owner}")
            }
        }
    }
}

/// Load one plugin folder, wherever it is, without claim checks. Its name
/// matters as it does when the plugin is added: only with a `command`.
pub fn load_plugin_dir(dir: &Path) -> Result<InstalledPlugin, ProblemReason> {
    // "." has no name of its own.
    let dir = std::path::absolute(dir)
        .map_err(|error| ProblemReason::Unreadable(error.kind().to_string()))?;
    let candidate = read_candidate(&dir.join(MANIFEST_FILE_NAME))?;
    load_plugin(&candidate.manifest.id, &dir)
}

#[derive(Debug, Clone, Default)]
pub struct PluginRegistry {
    plugins: Vec<InstalledPlugin>,
    problems: Vec<PluginProblem>,
}

impl PluginRegistry {
    /// Tests: a registry of already loaded plugins, no claim checks.
    #[cfg(test)]
    pub(crate) fn from_plugins(plugins: Vec<InstalledPlugin>) -> Self {
        Self {
            plugins,
            problems: Vec::new(),
        }
    }

    /// A missing or unreadable plugins directory is an empty registry.
    pub fn scan(plugins_dir: &Path) -> Self {
        let Ok(entries) = fs::read_dir(plugins_dir) else {
            return Self::default();
        };
        let mut dirs: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .filter_map(|path| {
                let name = path.file_name()?.to_string_lossy().into_owned();
                Some((name, path))
            })
            .collect();
        dirs.sort();

        let mut registry = Self::default();
        let mut owners: HashMap<String, String> = HashMap::new();
        for (dir_name, dir) in dirs {
            let plugin = match load_plugin(&dir_name, &dir) {
                Ok(plugin) => plugin,
                Err(reason) => {
                    registry.problems.push(PluginProblem { dir_name, reason });
                    continue;
                }
            };
            let claims = claims(&plugin.manifest);
            if let Some(claim) = claims.iter().find(|claim| owners.contains_key(*claim)) {
                let reason = ProblemReason::Conflict {
                    claim: claim.clone(),
                    owner: owners[claim].clone(),
                };
                registry.problems.push(PluginProblem { dir_name, reason });
                continue;
            }
            for claim in claims {
                owners.insert(claim, plugin.id().to_owned());
            }
            registry.plugins.push(plugin);
        }
        registry
    }

    pub fn plugins(&self) -> &[InstalledPlugin] {
        &self.plugins
    }

    pub fn problems(&self) -> &[PluginProblem] {
        &self.problems
    }

    pub fn get(&self, id: &str) -> Option<&InstalledPlugin> {
        self.plugins.iter().find(|plugin| plugin.id() == id)
    }

    pub fn source_for_extension(
        &self,
        extension: &str,
    ) -> Option<(&InstalledPlugin, &SourceContribution)> {
        let extension = extension.trim_start_matches('.');
        self.find_source(|source| {
            source
                .extensions
                .iter()
                .any(|claimed| claimed.eq_ignore_ascii_case(extension))
        })
    }

    pub fn source_for_scheme(
        &self,
        scheme: &str,
    ) -> Option<(&InstalledPlugin, &SourceContribution)> {
        self.find_source(|source| {
            source
                .scheme
                .as_deref()
                .is_some_and(|claimed| claimed.eq_ignore_ascii_case(scheme))
        })
    }

    fn find_source(
        &self,
        matches: impl Fn(&SourceContribution) -> bool,
    ) -> Option<(&InstalledPlugin, &SourceContribution)> {
        self.plugins.iter().find_map(|plugin| {
            plugin
                .manifest
                .contributes
                .sources
                .iter()
                .find(|source| matches(source))
                .map(|source| (plugin, source))
        })
    }
}

fn load_plugin(dir_name: &str, dir: &Path) -> Result<InstalledPlugin, ProblemReason> {
    let bytes = read_manifest(&dir.join(MANIFEST_FILE_NAME))?;
    let manifest = PluginManifest::parse(&bytes).map_err(ProblemReason::Manifest)?;
    if manifest.id != dir_name {
        return Err(ProblemReason::IdMismatch { id: manifest.id });
    }
    let program = match manifest.command_path(dir) {
        Some(command_path) => Some(resolve_program(dir, command_path)?),
        None => None,
    };
    let (settings, settings_problem) = super::settings::load(dir, &manifest.contributes.settings);
    Ok(InstalledPlugin {
        dir: dir.to_path_buf(),
        manifest,
        settings,
        settings_problem,
        program,
    })
}

pub(super) fn resolve_program(dir: &Path, command_path: PathBuf) -> Result<PathBuf, ProblemReason> {
    if !command_path.is_file() {
        return Err(ProblemReason::MissingCommand);
    }
    // What a launch of the command starts. Windows picks `<command>.exe`
    // whatever it is, so one that is not a file leaves nothing to start.
    let launched = match exe_substitute(&command_path) {
        Some(substitute) if !substitute.is_file() => {
            return Err(ProblemReason::Manifest(ManifestError::Invalid(
                "\"command\" is shadowed by a same-named .exe that is not a file".into(),
            )));
        }
        Some(substitute) => substitute,
        None => command_path,
    };
    program_inside_dir(fs::canonicalize(dir), fs::canonicalize(&launched))
}

/// The resolved program, if it lies inside the resolved plugin directory.
pub(crate) fn program_inside_dir(
    canonical_dir: std::io::Result<PathBuf>,
    canonical_program: std::io::Result<PathBuf>,
) -> Result<PathBuf, ProblemReason> {
    let unresolvable = |error: std::io::Error| {
        ProblemReason::Manifest(ManifestError::Invalid(format!(
            "\"command\" could not be resolved: {}",
            error.kind()
        )))
    };
    let canonical_dir = canonical_dir.map_err(unresolvable)?;
    let program = canonical_program.map_err(unresolvable)?;
    if !program.starts_with(&canonical_dir) {
        return Err(ProblemReason::Manifest(ManifestError::Invalid(
            "\"command\" resolves outside the plugin directory".into(),
        )));
    }
    Ok(program)
}

pub(super) fn read_manifest(path: &Path) -> Result<Vec<u8>, ProblemReason> {
    let unreadable = |error: std::io::Error| ProblemReason::Unreadable(error.kind().to_string());
    let file = File::open(path).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(ProblemReason::Unreadable(format!(
            "{MANIFEST_FILE_NAME} is larger than {} KiB",
            MAX_MANIFEST_BYTES / 1024
        )));
    }
    Ok(bytes)
}

pub(super) fn claims(manifest: &PluginManifest) -> Vec<String> {
    let mut claims = Vec::new();
    for source in &manifest.contributes.sources {
        claims.extend(
            source
                .extensions
                .iter()
                .map(|extension| format!("extension {extension}")),
        );
        claims.extend(
            source
                .scheme
                .iter()
                .map(|scheme| format!("scheme {scheme}")),
        );
    }
    claims
}
