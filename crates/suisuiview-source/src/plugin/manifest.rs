//! `plugin.json`: what a plugin contributes, read without starting it.
//!
//! Unknown fields are ignored so newer manifests still load on older hosts;
//! the `protocol` major version guards incompatible changes.

use super::page_tool::{validate_arguments, validate_text, PageToolContribution};
use super::{protocol_major, PROTOCOL_MAJOR};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

pub const MANIFEST_FILE_NAME: &str = "plugin.json";
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
/// Schemes a remote source may not claim.
const RESERVED_SCHEMES: &[&str] = &[
    "file",
    "http",
    "https",
    "ftp",
    "data",
    "javascript",
    "suisui-plugin",
    "suisuiview",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Invalid(String),
    /// The plugin needs a protocol major version this host does not speak.
    IncompatibleProtocol(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => write!(formatter, "invalid plugin.json: {reason}"),
            Self::IncompatibleProtocol(protocol) => write!(
                formatter,
                "plugin needs protocol {protocol}; this version supports {PROTOCOL_MAJOR}"
            ),
        }
    }
}

impl std::error::Error for ManifestError {}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    pub id: String,
    pub name: LocalizedText,
    pub version: String,
    pub protocol: String,
    /// What the plugin does, in its author's words.
    #[serde(default)]
    pub description: Option<LocalizedText>,
    /// Where the user gets the plugin, or the program it needs.
    #[serde(default)]
    pub homepage: Option<String>,
    /// Executable path relative to the plugin directory: a program the plugin
    /// brings along.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// File name of a program the user installs and chooses, for page tools
    /// that wrap an existing tool. A plugin has this or `command`.
    #[serde(default)]
    pub program: Option<String>,
    /// Arguments that make `program` get ready, for example by downloading its
    /// models. The user starts this and sees it run.
    #[serde(default)]
    pub setup: Vec<String>,
    #[serde(default)]
    pub contributes: Contributions,
    #[serde(default)]
    pub permissions: Permissions,
    /// Catalog thumbnails start blurred until the user reveals them.
    #[serde(default)]
    pub content_warning: bool,
    /// File-backed extensions the manifest claimed that plugins may not claim
    /// (image formats and formats SuiSuiView opens itself). Removed from
    /// `contributes.sources` when the manifest is parsed.
    #[serde(skip)]
    pub ignored_extensions: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Contributions {
    #[serde(default)]
    pub sources: Vec<SourceContribution>,
    #[serde(default)]
    pub catalogs: Vec<CatalogContribution>,
    #[serde(default)]
    pub settings: Vec<SettingSpec>,
    #[serde(default)]
    pub actions: Vec<ActionContribution>,
    #[serde(default, rename = "pageTools")]
    pub page_tools: Vec<PageToolContribution>,
}

/// A button in Settings > Plugins (for example "Log in"). Pressing it sends
/// `action/run {actionId}`; the result's `message` is shown next to it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ActionContribution {
    pub id: String,
    pub title: LocalizedText,
}

/// A file-backed source claims `extensions`; a remote source claims a
/// `scheme`. A source has exactly one of the two.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SourceContribution {
    pub id: String,
    #[serde(default)]
    pub title: Option<LocalizedText>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub scheme: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    FileBacked,
    Remote,
}

impl SourceContribution {
    pub fn kind(&self) -> SourceKind {
        if self.scheme.is_some() {
            SourceKind::Remote
        } else {
            SourceKind::FileBacked
        }
    }
}

/// A catalog lists books that the named source of the same plugin opens.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct CatalogContribution {
    pub id: String,
    pub title: LocalizedText,
    pub source: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SettingSpec {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: SettingKind,
    pub title: LocalizedText,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub options: Vec<SettingOption>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SettingKind {
    String,
    Path,
    Bool,
    Number,
    Enum,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SettingOption {
    pub value: String,
    pub title: LocalizedText,
}

/// Declared, shown when the user enables the plugin, and not enforced in v1.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct Permissions {
    /// Host names the plugin contacts; `*.example.com` covers subdomains.
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub filesystem: FilesystemAccess,
    /// Other programs the plugin starts.
    #[serde(default)]
    pub spawn: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum FilesystemAccess {
    #[default]
    None,
    OpenedBook,
    Full,
}

/// A plain string, or a map from locale tags to strings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum LocalizedText {
    Plain(String),
    Localized(BTreeMap<String, String>),
}

impl LocalizedText {
    /// Exact tag, then the same language, then English, then any entry.
    pub fn resolve(&self, locale: &str) -> &str {
        let entries = match self {
            Self::Plain(text) => return text,
            Self::Localized(entries) => entries,
        };
        let language = |tag: &str| {
            tag.split(['-', '_'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let wanted = language(locale);
        entries
            .iter()
            .find(|(tag, _)| tag.eq_ignore_ascii_case(locale))
            .or_else(|| entries.iter().find(|(tag, _)| language(tag) == wanted))
            .or_else(|| entries.iter().find(|(tag, _)| language(tag) == "en"))
            .or_else(|| entries.iter().next())
            .map_or("", |(_, text)| text.as_str())
    }

    fn is_blank(&self) -> bool {
        match self {
            Self::Plain(text) => text.trim().is_empty(),
            Self::Localized(entries) => {
                entries.is_empty() || entries.values().any(|text| text.trim().is_empty())
            }
        }
    }
}

impl PluginManifest {
    pub fn parse(bytes: &[u8]) -> Result<Self, ManifestError> {
        // Text editors may save a hand-written manifest with a UTF-8 BOM.
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let mut manifest: Self = serde_json::from_slice(bytes)
            .map_err(|error| ManifestError::Invalid(error.to_string()))?;
        manifest.validate()?;
        manifest.drop_unclaimable_extensions();
        Ok(manifest)
    }

    /// Absolute path of the executable inside `plugin_dir`.
    pub fn command_path(&self, plugin_dir: &Path) -> Option<PathBuf> {
        self.command
            .as_ref()
            .map(|command| plugin_dir.join(command))
    }

    /// Whether anything here needs a program to talk to over JSON-RPC.
    pub fn has_conversation(&self) -> bool {
        let contributes = &self.contributes;
        !(contributes.sources.is_empty()
            && contributes.catalogs.is_empty()
            && contributes.settings.is_empty()
            && contributes.actions.is_empty())
    }

    pub fn source(&self, source_id: &str) -> Option<&SourceContribution> {
        self.contributes
            .sources
            .iter()
            .find(|source| source.id == source_id)
    }

    fn validate(&self) -> Result<(), ManifestError> {
        match protocol_major(&self.protocol) {
            Some(PROTOCOL_MAJOR) => {}
            Some(_) => return Err(ManifestError::IncompatibleProtocol(self.protocol.clone())),
            None => return invalid("\"protocol\" must be a version such as \"1\""),
        }
        if !is_plugin_id(&self.id) {
            return invalid(
                "\"id\" must be 1-64 lowercase letters, digits, '.', '_' or '-', \
                 starting and ending with a letter or digit, without \"..\"",
            );
        }
        if self.name.is_blank() {
            return invalid("\"name\" is empty");
        }
        if self.version.trim().is_empty()
            || self.version.len() > 64
            || self.version.chars().any(char::is_control)
        {
            return invalid("\"version\" must be 1-64 printable characters");
        }
        self.validate_programs()?;
        self.validate_page_tools()?;
        if self.args.iter().any(|arg| arg.contains('\0')) {
            return invalid("\"args\" may not contain NUL characters");
        }
        self.validate_sources()?;
        self.validate_catalogs()?;
        validate_settings(&self.contributes.settings)?;
        validate_actions(&self.contributes.actions)?;
        validate_permissions(&self.permissions)
    }

    fn validate_programs(&self) -> Result<(), ManifestError> {
        if let Some(command) = &self.command {
            validate_command(command)?;
        }
        if let Some(homepage) = &self.homepage {
            validate_text("homepage", homepage, 600).or_else(invalid)?;
            if !homepage.starts_with("https://") || homepage.contains(char::is_whitespace) {
                return invalid("\"homepage\" must be an https address");
            }
        }
        let texts: Vec<&String> = match &self.description {
            None => Vec::new(),
            Some(LocalizedText::Plain(text)) => vec![text],
            Some(LocalizedText::Localized(texts)) => texts.values().collect(),
        };
        for text in texts {
            validate_text("description", text, 600).or_else(invalid)?;
        }
        match (&self.command, &self.program) {
            (Some(_), Some(_)) => {
                return invalid("a plugin has \"command\" or \"program\", not both")
            }
            (None, _) if self.has_conversation() => {
                return invalid(
                    "\"command\" is missing: sources, catalogs, settings and actions need a \
                     program inside the plugin folder",
                )
            }
            (None, None) => return invalid("\"command\" or \"program\" is missing"),
            (None, Some(program)) => {
                validate_text("program", program, 100).or_else(invalid)?;
                if program.contains(['/', '\\', ':']) {
                    return invalid("\"program\" must be a file name, not a path");
                }
                if self.homepage.is_none() {
                    return invalid("\"homepage\" must say where users get the program");
                }
                if self.contributes.page_tools.is_empty() {
                    return invalid(
                        "\"program\" is only used by \"pageTools\", and there are none",
                    );
                }
            }
            (Some(_), None) => {}
        }
        if !self.setup.is_empty() && self.program.is_none() {
            return invalid("\"setup\" needs \"program\"");
        }
        validate_arguments("setup", &self.setup).or_else(invalid)
    }

    fn validate_page_tools(&self) -> Result<(), ManifestError> {
        let mut ids = HashSet::new();
        for tool in &self.contributes.page_tools {
            if !is_short_id(&tool.id) || !ids.insert(tool.id.as_str()) {
                return invalid(format!("page tool id {:?} is invalid or repeated", tool.id));
            }
            if tool.title.as_ref().is_some_and(LocalizedText::is_blank) {
                return invalid(format!("page tool {:?} has an empty title", tool.id));
            }
            tool.validate()
                .or_else(|reason| invalid(format!("page tool {:?}: {reason}", tool.id)))?;
        }
        Ok(())
    }

    fn validate_sources(&self) -> Result<(), ManifestError> {
        let mut ids = HashSet::new();
        let mut extensions = HashSet::new();
        for source in &self.contributes.sources {
            if !is_short_id(&source.id) || !ids.insert(source.id.as_str()) {
                return invalid(format!("source id {:?} is invalid or repeated", source.id));
            }
            if source.title.as_ref().is_some_and(LocalizedText::is_blank) {
                return invalid(format!("source {:?} has an empty title", source.id));
            }
            match (&source.scheme, source.extensions.is_empty()) {
                (Some(_), false) => {
                    return invalid(format!(
                        "source {:?} claims both a scheme and extensions",
                        source.id
                    ))
                }
                (None, true) => {
                    return invalid(format!(
                        "source {:?} claims neither a scheme nor extensions",
                        source.id
                    ))
                }
                (Some(scheme), true) => validate_scheme(&source.id, scheme)?,
                (None, false) => {}
            }
            for extension in &source.extensions {
                if !is_extension(extension) || !extensions.insert(extension.as_str()) {
                    return invalid(format!(
                        "extension {extension:?} must be 1-16 lowercase letters or digits \
                         without a dot, claimed once"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Drops file-backed extensions a plugin may not claim, recording them in
    /// `ignored_extensions`. A source left without extensions is dropped.
    fn drop_unclaimable_extensions(&mut self) {
        let mut ignored = Vec::new();
        for source in &mut self.contributes.sources {
            if source.kind() != SourceKind::FileBacked {
                continue;
            }
            source.extensions.retain(|extension| {
                if suisuiview_foundation::formats::plugin_may_claim_extension(extension) {
                    true
                } else {
                    ignored.push(extension.clone());
                    false
                }
            });
        }
        self.contributes
            .sources
            .retain(|source| source.kind() == SourceKind::Remote || !source.extensions.is_empty());
        self.ignored_extensions = ignored;
    }

    fn validate_catalogs(&self) -> Result<(), ManifestError> {
        let mut ids = HashSet::new();
        for catalog in &self.contributes.catalogs {
            if !is_short_id(&catalog.id) || !ids.insert(catalog.id.as_str()) {
                return invalid(format!(
                    "catalog id {:?} is invalid or repeated",
                    catalog.id
                ));
            }
            if catalog.title.is_blank() {
                return invalid(format!("catalog {:?} has an empty title", catalog.id));
            }
            if self.source(&catalog.source).is_none() {
                return invalid(format!(
                    "catalog {:?} refers to unknown source {:?}",
                    catalog.id, catalog.source
                ));
            }
        }
        Ok(())
    }
}

fn validate_command(command: &str) -> Result<(), ManifestError> {
    let path = Path::new(command);
    let all_normal = path
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    if command.trim().is_empty()
        || command.contains('\0')
        || !all_normal
        || command.ends_with(['/', '\\'])
    {
        return invalid("\"command\" must be a relative path inside the plugin directory");
    }
    Ok(())
}

fn validate_scheme(source_id: &str, scheme: &str) -> Result<(), ManifestError> {
    let mut bytes = scheme.bytes();
    let well_formed = scheme.len() <= 32
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'+' | b'.' | b'-')
        });
    if !well_formed {
        return invalid(format!(
            "source {source_id:?} has an invalid scheme {scheme:?}"
        ));
    }
    if RESERVED_SCHEMES.contains(&scheme) {
        return invalid(format!(
            "source {source_id:?} claims reserved scheme {scheme:?}"
        ));
    }
    Ok(())
}

fn validate_settings(settings: &[SettingSpec]) -> Result<(), ManifestError> {
    let mut keys = HashSet::new();
    for setting in settings {
        let key = setting.key.as_str();
        if !is_setting_key(key) || !keys.insert(key) {
            return invalid(format!("setting key {key:?} is invalid or repeated"));
        }
        if setting.title.is_blank() {
            return invalid(format!("setting {key:?} has an empty title"));
        }
        if setting.kind == SettingKind::Enum {
            let mut values = HashSet::new();
            if setting.options.is_empty()
                || setting
                    .options
                    .iter()
                    .any(|option| option.title.is_blank() || !values.insert(option.value.as_str()))
            {
                return invalid(format!(
                    "enum setting {key:?} needs options with unique values and titles"
                ));
            }
        } else if !setting.options.is_empty() {
            return invalid(format!("only enum settings have options ({key:?})"));
        }
        if let (Some(min), Some(max)) = (setting.min, setting.max) {
            if min > max {
                return invalid(format!("setting {key:?} has min greater than max"));
            }
        }
        if let Some(default) = &setting.default {
            if !setting.accepts(default) {
                return invalid(format!("setting {key:?} has a default of the wrong type"));
            }
        }
    }
    Ok(())
}

impl SettingSpec {
    /// Whether `value` has this setting's type and lies within its bounds.
    pub fn accepts(&self, value: &Value) -> bool {
        match self.kind {
            SettingKind::String | SettingKind::Path => value.is_string(),
            SettingKind::Bool => value.is_boolean(),
            SettingKind::Number => value.as_f64().is_some_and(|number| {
                self.min.is_none_or(|min| number >= min) && self.max.is_none_or(|max| number <= max)
            }),
            SettingKind::Enum => value
                .as_str()
                .is_some_and(|value| self.options.iter().any(|option| option.value == value)),
        }
    }
}

fn validate_actions(actions: &[ActionContribution]) -> Result<(), ManifestError> {
    let mut ids = HashSet::new();
    for action in actions {
        if !is_short_id(&action.id) || !ids.insert(action.id.as_str()) {
            return invalid(format!("action id {:?} is invalid or repeated", action.id));
        }
        if action.title.is_blank() {
            return invalid(format!("action {:?} has an empty title", action.id));
        }
    }
    Ok(())
}

fn validate_permissions(permissions: &Permissions) -> Result<(), ManifestError> {
    for host in &permissions.network {
        let name = host.strip_prefix("*.").unwrap_or(host);
        let well_formed = !name.is_empty()
            && !name.starts_with(['.', '-'])
            && name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
            });
        if !well_formed {
            return invalid(format!(
                "network permission {host:?} must be a lowercase host name"
            ));
        }
    }
    if permissions
        .spawn
        .iter()
        .any(|program| program.trim().is_empty())
    {
        return invalid("spawn permissions may not be empty");
    }
    Ok(())
}

fn is_plugin_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    let edge = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    (1..=64).contains(&bytes.len())
        && bytes.first().is_some_and(edge)
        && bytes.last().is_some_and(edge)
        && bytes
            .iter()
            .all(|byte| edge(byte) || matches!(byte, b'.' | b'_' | b'-'))
        && !id.contains("..")
}

fn is_short_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

fn is_extension(extension: &str) -> bool {
    (1..=16).contains(&extension.len())
        && extension
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

fn is_setting_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    key.len() <= 64
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

pub(super) const FIELDS: &[&str] = &[
    "id",
    "name",
    "version",
    "protocol",
    "description",
    "homepage",
    "command",
    "args",
    "program",
    "setup",
    "contributes",
    "permissions",
    "contentWarning",
];
const PERMISSIONS_FIELDS: &[&str] = &["network", "filesystem", "spawn"];
const CONTRIBUTIONS: &[&str] = &["sources", "catalogs", "settings", "actions", "pageTools"];
const SOURCE_FIELDS: &[&str] = &["id", "title", "extensions", "scheme"];
const CATALOG_FIELDS: &[&str] = &["id", "title", "source"];
const SETTING_FIELDS: &[&str] = &["key", "type", "title", "default", "options", "min", "max"];
const SETTING_OPTION_FIELDS: &[&str] = &["value", "title"];
const ACTION_FIELDS: &[&str] = &["id", "title"];
pub(super) const PAGE_TOOL_FIELDS: &[&str] = &["id", "title", "kind", "scales", "run"];

/// Fields of a manifest this version does not know. They are ignored, so newer
/// manifests still load, but the author should hear of a typing mistake.
pub fn unknown_fields(bytes: &[u8]) -> Vec<String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let Ok(document) = serde_json::from_slice::<Value>(bytes) else {
        return Vec::new();
    };
    let mut unknown = Vec::new();
    let mut check = |value: &Value, known: &[&str], prefix: &str| {
        for key in value
            .as_object()
            .into_iter()
            .flat_map(|fields| fields.keys())
        {
            if !known.contains(&key.as_str()) && !key.starts_with('$') {
                let name = format!("{prefix}{key}");
                if !unknown.contains(&name) {
                    unknown.push(name);
                }
            }
        }
    };
    check(&document, FIELDS, "");
    check(&document["permissions"], PERMISSIONS_FIELDS, "permissions.");
    let contributes = &document["contributes"];
    check(contributes, CONTRIBUTIONS, "contributes.");
    for source in contributes["sources"].as_array().into_iter().flatten() {
        check(source, SOURCE_FIELDS, "contributes.sources.");
    }
    for catalog in contributes["catalogs"].as_array().into_iter().flatten() {
        check(catalog, CATALOG_FIELDS, "contributes.catalogs.");
    }
    for setting in contributes["settings"].as_array().into_iter().flatten() {
        check(setting, SETTING_FIELDS, "contributes.settings.");
        for option in setting["options"].as_array().into_iter().flatten() {
            check(
                option,
                SETTING_OPTION_FIELDS,
                "contributes.settings.options.",
            );
        }
    }
    for action in contributes["actions"].as_array().into_iter().flatten() {
        check(action, ACTION_FIELDS, "contributes.actions.");
    }
    for tool in contributes["pageTools"].as_array().into_iter().flatten() {
        check(tool, PAGE_TOOL_FIELDS, "contributes.pageTools.");
    }
    unknown
}

fn invalid<T>(reason: impl Into<String>) -> Result<T, ManifestError> {
    Err(ManifestError::Invalid(reason.into()))
}
