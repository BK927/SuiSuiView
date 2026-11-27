//! Process-wide plugin state: the scanned registry, the plugins the user
//! enabled, and one lazily started host per enabled plugin.
//!
//! `current()` never does I/O, so path classification on the UI thread may
//! consult it. A runtime is replaced, never mutated: a successor keeps the
//! hosts of plugins that stay enabled and unchanged, so open books keep
//! reading, and returns the others for shutdown off the UI thread.

use super::host::{HostConfig, PluginHost};
use super::manifest::{LocalizedText, SourceContribution, SourceKind};
use super::protocol::InitializeParams;
use super::registry::{default_plugins_dir, InstalledPlugin, PluginRegistry};
use crate::core::formats::descriptor_for_extension;
use crate::core::i18n::{Language, ResolvedLanguage};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

/// A catalog of an enabled plugin, as the catalog panel lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    pub plugin_id: String,
    pub plugin_name: LocalizedText,
    pub catalog_id: String,
    pub title: LocalizedText,
    pub source_id: String,
    pub source_kind: SourceKind,
    /// Thumbnails start hidden until the user shows them.
    pub content_warning: bool,
}

/// Per-plugin setting values, next to `plugin.json`.
pub const SETTINGS_FILE_NAME: &str = "settings.json";
const MAX_SETTINGS_BYTES: u64 = 256 * 1024;

/// Media types a plugin may return, by the extension that names them in
/// `formats.rs`. Only formats the core decodes today are advertised.
const MEDIA_TYPES: &[(&str, &str)] = &[
    ("jpg", "image/jpeg"),
    ("png", "image/png"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("bmp", "image/bmp"),
    ("tif", "image/tiff"),
    ("avif", "image/avif"),
    ("jxl", "image/jxl"),
    ("qoi", "image/qoi"),
    ("psd", "image/vnd.adobe.photoshop"),
    ("ico", "image/x-icon"),
    ("tga", "image/x-tga"),
];

static CURRENT: RwLock<Option<Arc<PluginRuntime>>> = RwLock::new(None);
/// Serializes successor computation and installation, so a background rescan
/// and a settings change never build on the same predecessor. Held briefly.
static TRANSITION: Mutex<()> = Mutex::new(());

/// The installed runtime, if any. Never blocks on I/O.
pub fn current() -> Option<Arc<PluginRuntime>> {
    CURRENT
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Install `runtime` and return the previous one.
pub fn replace(runtime: Option<Arc<PluginRuntime>>) -> Option<Arc<PluginRuntime>> {
    std::mem::replace(
        &mut *CURRENT.write().unwrap_or_else(PoisonError::into_inner),
        runtime,
    )
}

/// Startup install. With no plugin enabled the plugins directory is not even
/// read; the settings section scans it on demand.
pub fn install_at_startup(enabled: &[String], language: Language) {
    let runtime = if enabled.is_empty() {
        PluginRuntime::unscanned(language)
    } else {
        PluginRuntime::scan(enabled.iter().cloned(), language)
    };
    replace(Some(Arc::new(runtime)));
}

/// Stop every host of the installed runtime (app exit). Blocks for up to the
/// shutdown grace per running plugin; call it after the window is gone.
pub fn shutdown_current() {
    let _transition = lock(&TRANSITION);
    if let Some(runtime) = replace(None) {
        runtime.shutdown();
    }
}

/// Apply a changed enabled set or language. UI-safe: no I/O; the hosts of
/// plugins that were turned off are shut down on a background thread.
pub fn update_settings(enabled: &[String], language: Language) {
    let _transition = lock(&TRANSITION);
    let Some(current) = current() else {
        return;
    };
    let enabled: BTreeSet<String> = enabled.iter().cloned().collect();
    if current.enabled == enabled && current.language == language {
        return;
    }
    let (next, retired) = current.successor(None, enabled, language);
    replace(Some(Arc::new(next)));
    shutdown_in_background(retired);
}

/// Re-read the plugins directory on a background thread, install the result
/// with the enabled set current at that moment, then call `done`.
pub fn rescan_in_background(done: impl FnOnce() + Send + 'static) {
    // If the thread cannot start, the previous state simply stays installed.
    let _ = std::thread::Builder::new()
        .name("suisuiview-plugin-scan".to_owned())
        .spawn(move || {
            let registry = default_plugins_dir()
                .map(|dir| PluginRegistry::scan(&dir))
                .unwrap_or_default();
            let retired = {
                let _transition = lock(&TRANSITION);
                let (next, retired) = match current() {
                    Some(current) => {
                        current.successor(Some(registry), current.enabled.clone(), current.language)
                    }
                    None => (
                        PluginRuntime::with_registry(
                            Some(registry),
                            BTreeSet::new(),
                            Language::Auto,
                        ),
                        Vec::new(),
                    ),
                };
                replace(Some(Arc::new(next)));
                retired
            };
            for host in retired {
                host.shutdown();
            }
            done();
        });
}

fn shutdown_in_background(hosts: Vec<Arc<PluginHost>>) {
    if hosts.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("suisuiview-plugin-stop".to_owned())
        .spawn(move || {
            for host in hosts {
                host.shutdown();
            }
        });
}

pub struct PluginRuntime {
    /// `None` until the plugins directory has been scanned.
    registry: Option<PluginRegistry>,
    enabled: BTreeSet<String>,
    language: Language,
    locale: &'static str,
    hosts: Mutex<HashMap<String, Arc<PluginHost>>>,
}

impl PluginRuntime {
    pub fn unscanned(language: Language) -> Self {
        Self::with_registry(None, BTreeSet::new(), language)
    }

    /// Scan the default plugins directory. Reads manifests; starts nothing.
    pub fn scan(enabled: impl IntoIterator<Item = String>, language: Language) -> Self {
        let registry = default_plugins_dir()
            .map(|dir| PluginRegistry::scan(&dir))
            .unwrap_or_default();
        Self::with_registry(Some(registry), enabled.into_iter().collect(), language)
    }

    pub fn with_registry(
        registry: Option<PluginRegistry>,
        enabled: BTreeSet<String>,
        language: Language,
    ) -> Self {
        Self {
            registry,
            enabled,
            language,
            locale: locale_tag(language),
            hosts: Mutex::new(HashMap::new()),
        }
    }

    /// A runtime with a new registry (when given) and enabled set. Hosts of
    /// plugins that stay enabled with an identical manifest move over; the
    /// rest are returned for the caller to shut down off the UI thread.
    pub fn successor(
        &self,
        registry: Option<PluginRegistry>,
        enabled: BTreeSet<String>,
        language: Language,
    ) -> (Self, Vec<Arc<PluginHost>>) {
        let registry = registry.or_else(|| self.registry.clone());
        let next = Self::with_registry(registry, enabled, language);
        let mut retired = Vec::new();
        for (id, host) in lock(&self.hosts).drain() {
            let unchanged = self
                .plugin(&id)
                .is_some_and(|before| next.plugin(&id).is_some_and(|after| after == before));
            if unchanged && next.is_enabled(&id) && next.locale == self.locale {
                lock(&next.hosts).insert(id, host);
            } else {
                retired.push(host);
            }
        }
        (next, retired)
    }

    pub fn is_scanned(&self) -> bool {
        self.registry.is_some()
    }

    pub fn registry(&self) -> Option<&PluginRegistry> {
        self.registry.as_ref()
    }

    pub fn enabled(&self) -> &BTreeSet<String> {
        &self.enabled
    }

    pub fn is_enabled(&self, plugin_id: &str) -> bool {
        self.enabled.contains(plugin_id)
    }

    /// The enabled file-backed source that claims this file's extension.
    pub fn file_source_for_path(
        &self,
        path: &Path,
    ) -> Option<(&InstalledPlugin, &SourceContribution)> {
        let extension = path.extension()?.to_str()?;
        let (plugin, source) = self.registry.as_ref()?.source_for_extension(extension)?;
        (self.is_enabled(plugin.id()) && source.kind() == SourceKind::FileBacked)
            .then_some((plugin, source))
    }

    /// The enabled remote source `source_id` of `plugin_id`.
    pub fn remote_source(
        &self,
        plugin_id: &str,
        source_id: &str,
    ) -> Option<(&InstalledPlugin, &SourceContribution)> {
        let plugin = self.plugin(plugin_id)?;
        let source = plugin.manifest.source(source_id)?;
        (self.is_enabled(plugin_id) && source.kind() == SourceKind::Remote)
            .then_some((plugin, source))
    }

    /// Catalogs of enabled plugins, in plugin-id order.
    pub fn catalogs(&self) -> Vec<CatalogEntry> {
        let Some(registry) = self.registry.as_ref() else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for plugin in registry.plugins() {
            if !self.is_enabled(plugin.id()) {
                continue;
            }
            let manifest = &plugin.manifest;
            for catalog in &manifest.contributes.catalogs {
                let Some(source) = manifest.source(&catalog.source) else {
                    continue;
                };
                entries.push(CatalogEntry {
                    plugin_id: plugin.id().to_owned(),
                    plugin_name: manifest.name.clone(),
                    catalog_id: catalog.id.clone(),
                    title: catalog.title.clone(),
                    source_id: source.id.clone(),
                    source_kind: source.kind(),
                    content_warning: manifest.content_warning,
                });
            }
        }
        entries
    }

    /// The host for an enabled plugin, created on first use. Creating it
    /// reads `settings.json`; the process starts on the first request.
    pub fn host(&self, plugin_id: &str) -> Option<Arc<PluginHost>> {
        if !self.is_enabled(plugin_id) {
            return None;
        }
        let plugin = self.plugin(plugin_id)?;
        let mut hosts = lock(&self.hosts);
        let host = hosts.entry(plugin_id.to_owned()).or_insert_with(|| {
            let params =
                InitializeParams::new(self.locale, image_media_types(), load_settings(plugin));
            Arc::new(PluginHost::new(
                Box::new(plugin.launcher()),
                params,
                HostConfig::default(),
            ))
        });
        Some(Arc::clone(host))
    }

    /// The host if one was created; never creates one (for status display).
    pub fn existing_host(&self, plugin_id: &str) -> Option<Arc<PluginHost>> {
        lock(&self.hosts).get(plugin_id).cloned()
    }

    /// Tests: serve `plugin_id` from a host built around a fake plugin. Only
    /// the app's catalog tests (binary crate) call it.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn insert_host(&self, plugin_id: &str, host: Arc<PluginHost>) {
        lock(&self.hosts).insert(plugin_id.to_owned(), host);
    }

    pub fn shutdown(&self) {
        let hosts: Vec<_> = lock(&self.hosts).drain().map(|(_, host)| host).collect();
        for host in hosts {
            host.shutdown();
        }
    }

    fn plugin(&self, plugin_id: &str) -> Option<&InstalledPlugin> {
        self.registry.as_ref()?.get(plugin_id)
    }
}

pub fn locale_tag(language: Language) -> &'static str {
    match language.resolve() {
        ResolvedLanguage::KoKr => "ko-KR",
        ResolvedLanguage::EnUs => "en-US",
    }
}

pub fn image_media_types() -> Vec<String> {
    MEDIA_TYPES
        .iter()
        .filter(|(extension, _)| {
            descriptor_for_extension(extension).is_some_and(|descriptor| descriptor.is_image_page())
        })
        .map(|(_, media_type)| (*media_type).to_owned())
        .collect()
}

/// Stored values from `settings.json` that fit the manifest schema, with the
/// manifest defaults for missing or invalid ones. Unknown keys are dropped.
pub fn load_settings(plugin: &InstalledPlugin) -> Map<String, Value> {
    let stored = read_settings_file(&plugin.dir.join(SETTINGS_FILE_NAME));
    let mut values = Map::new();
    for spec in &plugin.manifest.contributes.settings {
        let value = stored
            .get(&spec.key)
            .filter(|value| spec.accepts(value))
            .or(spec.default.as_ref());
        if let Some(value) = value {
            values.insert(spec.key.clone(), value.clone());
        }
    }
    values
}

fn read_settings_file(path: &Path) -> Map<String, Value> {
    let Ok(file) = File::open(path) else {
        return Map::new();
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_SETTINGS_BYTES
    {
        return Map::new();
    }
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(values)) => values,
        _ => Map::new(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
