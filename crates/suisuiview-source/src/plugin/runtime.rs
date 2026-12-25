//! Process-wide plugin state: the scanned registry, the plugins the user
//! enabled, and one lazily started host per enabled plugin.
//!
//! `current()` never does I/O, so path classification on the UI thread may
//! consult it. A runtime is replaced, never mutated: a successor keeps the
//! hosts of plugins that stay enabled and unchanged, so open books keep
//! reading, and returns the others for shutdown off the UI thread.

use super::host::{HostConfig, PluginHost, PluginStatus};
use super::manifest::{LocalizedText, SourceContribution, SourceKind};
use super::page_tool::PageTool;
use super::protocol::InitializeParams;
use super::registry::{default_plugins_dir, InstalledPlugin, PluginRegistry};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;
use suisuiview_foundation::formats::descriptor_for_extension;
use suisuiview_foundation::i18n::{Language, ResolvedLanguage};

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
/// Serializes background per-plugin settings writes and the follow-up rescan so
/// rapid edits never race or publish an older snapshot last.
static SETTINGS_SAVE_LOCK: Mutex<()> = Mutex::new(());
/// The latest settings save asked for, per plugin (`write_settings_if_latest`).
static LATEST_SETTINGS_SAVE: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
static NEXT_SETTINGS_SAVE: AtomicU64 = AtomicU64::new(1);
/// Set by `shutdown_current` so an in-flight background rescan cannot install a
/// fresh runtime after app exit has already begun.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
/// How often the idle reaper checks running plugins.
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Set while the idle reaper thread runs (see `maybe_stop_idle_hosts`).
static IDLE_REAPER_RUNNING: AtomicBool = AtomicBool::new(false);

/// The installed runtime, if any. Never blocks on I/O.
pub fn current() -> Option<Arc<PluginRuntime>> {
    CURRENT
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Install `runtime` and return the previous one.
pub fn replace(runtime: Option<Arc<PluginRuntime>>) -> Option<Arc<PluginRuntime>> {
    if runtime.is_some() {
        SHUTDOWN.store(false, Ordering::Release);
    }
    std::mem::replace(
        &mut *CURRENT.write().unwrap_or_else(PoisonError::into_inner),
        runtime,
    )
}

/// Startup install. With no plugin enabled the plugins directory is not even
/// read; the settings section scans it on demand.
pub fn install_at_startup(enabled: &[String], language: Language) {
    SHUTDOWN.store(false, Ordering::Release);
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
    let runtime = {
        let _transition = lock(&TRANSITION);
        SHUTDOWN.store(true, Ordering::Release);
        replace(None)
    };
    if let Some(runtime) = runtime {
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
            rescan_now();
            done();
        });
}

/// Save one plugin's setting values, then rescan so the plugin restarts with
/// them (its manifest-and-settings snapshot changed, so its host is retired
/// and the next request starts a fresh process). Runs on a background
/// thread; `done` gets the outcome.
pub fn save_settings_in_background(
    plugin_id: String,
    values: Map<String, Value>,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    let revision = begin_settings_save(&LATEST_SETTINGS_SAVE, &plugin_id);
    // Moved into the thread: if the thread cannot start (the closure is then
    // dropped here) or the save panics, it still answers `done`.
    let done = SaveDone::new(done);
    let _ = std::thread::Builder::new()
        .name("suisuiview-plugin-settings".to_owned())
        .spawn(move || {
            let _save_guard = lock(&SETTINGS_SAVE_LOCK);
            let plugin = current().and_then(|runtime| runtime.plugin(&plugin_id).cloned());
            let Some(result) = write_settings_if_latest(
                &LATEST_SETTINGS_SAVE,
                &plugin_id,
                revision,
                plugin.as_ref(),
                &values,
            ) else {
                // A later save of this plugin's settings writes its own values.
                done.finish(Ok(()));
                return;
            };
            if result.is_ok() {
                rescan_now();
            }
            done.finish(result);
        });
}

/// Calls the settings-save callback exactly once, with a failure if the save
/// ends without an outcome.
pub(crate) struct SaveDone<F: FnOnce(Result<(), String>)>(Option<F>);

impl<F: FnOnce(Result<(), String>)> SaveDone<F> {
    pub(crate) fn new(done: F) -> Self {
        Self(Some(done))
    }

    pub(crate) fn finish(mut self, result: Result<(), String>) {
        if let Some(done) = self.0.take() {
            done(result);
        }
    }
}

impl<F: FnOnce(Result<(), String>)> Drop for SaveDone<F> {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done(Err("the settings save stopped unexpectedly".to_owned()));
        }
    }
}

/// Records a new settings save of `plugin_id` as its latest and returns its
/// revision.
pub(crate) fn begin_settings_save(latest: &Mutex<BTreeMap<String, u64>>, plugin_id: &str) -> u64 {
    let mut latest = lock(latest);
    let revision = NEXT_SETTINGS_SAVE.fetch_add(1, Ordering::AcqRel);
    latest.insert(plugin_id.to_owned(), revision);
    revision
}

/// Writes `values` as the plugin's settings, unless a save of them asked for
/// after `revision` exists (`None` then). Saves wait on `SETTINGS_SAVE_LOCK`,
/// whose waiters are not served in order, so an older save can get it after
/// a newer one has written.
pub(crate) fn write_settings_if_latest(
    latest: &Mutex<BTreeMap<String, u64>>,
    plugin_id: &str,
    revision: u64,
    plugin: Option<&InstalledPlugin>,
    values: &Map<String, Value>,
) -> Option<Result<(), String>> {
    if lock(latest).get(plugin_id) != Some(&revision) {
        return None;
    }
    Some(match plugin {
        Some(plugin) => {
            super::settings::save(&plugin.dir, &plugin.manifest.contributes.settings, values)
                .map(|_| ())
                .map_err(|error| error.to_string())
        }
        None => Err(format!("plugin \"{plugin_id}\" is not installed")),
    })
}

/// `rescan_in_background` for a caller that is on a background thread already.
pub fn rescan() {
    rescan_now();
}

/// Blocking rescan and install; retired hosts are shut down before returning.
fn rescan_now() {
    if SHUTDOWN.load(Ordering::Acquire) {
        return;
    }
    let registry = default_plugins_dir()
        .map(|dir| PluginRegistry::scan(&dir))
        .unwrap_or_default();
    let retired = {
        let _transition = lock(&TRANSITION);
        if SHUTDOWN.load(Ordering::Acquire) {
            return;
        }
        let (next, retired) = match current() {
            Some(current) => {
                current.successor(Some(registry), current.enabled.clone(), current.language)
            }
            None => (
                PluginRuntime::with_registry(Some(registry), BTreeSet::new(), Language::Auto),
                Vec::new(),
            ),
        };
        replace(Some(Arc::new(next)));
        retired
    };
    shutdown_hosts(retired);
}

fn shutdown_in_background(hosts: Vec<Arc<PluginHost>>) {
    if hosts.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("suisuiview-plugin-stop".to_owned())
        .spawn(move || {
            shutdown_hosts(hosts);
        });
}

fn shutdown_hosts(hosts: Vec<Arc<PluginHost>>) {
    if hosts.len() <= 1 {
        for host in hosts {
            host.shutdown();
        }
        return;
    }
    std::thread::scope(|scope| {
        let mut fallback = Vec::new();
        for host in hosts {
            let worker_host = Arc::clone(&host);
            let spawned = std::thread::Builder::new()
                .name("suisuiview-plugin-stop".to_owned())
                .spawn_scoped(scope, move || worker_host.shutdown());
            if spawned.is_err() {
                fallback.push(host);
            }
        }
        for host in fallback {
            host.shutdown();
        }
    });
}

/// Make sure plugin processes that stay quiet for `idle_for` are stopped,
/// whether or not the window draws frames. UI-safe and cheap: takes short
/// locks and does no I/O, so the UI loop calls it every frame. While a
/// plugin process runs, a background thread checks every
/// `IDLE_POLL_INTERVAL`, stops the hosts idle that long, and ends once no
/// process runs; with none running there is no thread and nothing to wake.
pub fn maybe_stop_idle_hosts(idle_for: Duration) {
    if SHUTDOWN.load(Ordering::Acquire) || IDLE_REAPER_RUNNING.load(Ordering::Acquire) {
        return;
    }
    if !current().is_some_and(|runtime| runtime.has_running_host()) {
        return;
    }
    start_idle_reaper(&IDLE_REAPER_RUNNING, current, idle_for, IDLE_POLL_INTERVAL);
}

/// Starts the idle reaper unless one runs (`running` says so). `runtime`
/// gives the runtime to watch at each check.
pub(crate) fn start_idle_reaper(
    running: &'static AtomicBool,
    runtime: impl Fn() -> Option<Arc<PluginRuntime>> + Send + 'static,
    idle_for: Duration,
    poll: Duration,
) -> bool {
    if running.swap(true, Ordering::AcqRel) {
        return false;
    }
    let spawned = std::thread::Builder::new()
        .name("suisuiview-plugin-idle-stop".to_owned())
        .spawn(move || run_idle_reaper(running, runtime, idle_for, poll));
    if spawned.is_err() {
        running.store(false, Ordering::Release);
        return false;
    }
    true
}

fn run_idle_reaper(
    running: &'static AtomicBool,
    runtime: impl Fn() -> Option<Arc<PluginRuntime>>,
    idle_for: Duration,
    poll: Duration,
) {
    let still_running = || {
        !SHUTDOWN.load(Ordering::Acquire)
            && runtime().is_some_and(|runtime| runtime.has_running_host())
    };
    loop {
        // This thread holds `running` here. A panic must release it, or no
        // reaper would start again and idle plugins would never be stopped.
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::thread::sleep(poll);
            if SHUTDOWN.load(Ordering::Acquire) {
                return None;
            }
            if let Some(current) = runtime() {
                stop_idle_hosts(current.idle_hosts(idle_for), idle_for);
            }
            Some(still_running())
        }));
        match checked {
            Ok(Some(true)) => continue,
            Ok(Some(false)) => {}
            Ok(None) | Err(_) => break,
        }
        running.store(false, Ordering::Release);
        // A plugin may have started between the check and the store; keep
        // watching it unless the UI loop already started another reaper.
        if !still_running() || running.swap(true, Ordering::AcqRel) {
            return;
        }
    }
    running.store(false, Ordering::Release);
}

fn stop_idle_hosts(hosts: Vec<Arc<PluginHost>>, idle_for: Duration) {
    if hosts.len() <= 1 {
        for host in hosts {
            let _ = host.stop_if_idle(idle_for);
        }
        return;
    }
    std::thread::scope(|scope| {
        let mut fallback = Vec::new();
        for host in hosts {
            let worker_host = Arc::clone(&host);
            let spawned = std::thread::Builder::new()
                .name("suisuiview-plugin-idle-stop".to_owned())
                .spawn_scoped(scope, move || {
                    let _ = worker_host.stop_if_idle(idle_for);
                });
            if spawned.is_err() {
                fallback.push(host);
            }
        }
        for host in fallback {
            let _ = host.stop_if_idle(idle_for);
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
    /// Set under `hosts` when this runtime has been superseded or shut down,
    /// preventing stale `Arc<PluginRuntime>` holders from lazily spawning a new
    /// host after the plugin was disabled.
    retired: AtomicBool,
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
            retired: AtomicBool::new(false),
        }
    }

    /// A runtime with a new registry (when given) and enabled set. Hosts of
    /// plugins that stay enabled with an identical manifest move over; the
    /// rest are returned for the caller to shut down off the UI thread. A host
    /// that was shut down, so its folder could be replaced, refuses everything
    /// for good and never moves over.
    pub fn successor(
        &self,
        registry: Option<PluginRegistry>,
        enabled: BTreeSet<String>,
        language: Language,
    ) -> (Self, Vec<Arc<PluginHost>>) {
        let registry = registry.or_else(|| self.registry.clone());
        let next = Self::with_registry(registry, enabled, language);
        let mut retired = Vec::new();
        let mut hosts = lock(&self.hosts);
        self.retired.store(true, Ordering::Release);
        for (id, host) in hosts.drain() {
            let unchanged = self
                .plugin(&id)
                .is_some_and(|before| next.plugin(&id).is_some_and(|after| after == before));
            let usable = host.status() != PluginStatus::Stopped;
            if unchanged && usable && next.is_enabled(&id) && next.locale == self.locale {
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

    /// File extensions claimed by enabled file-backed plugins (lowercase,
    /// without leading dot), for open-file dialogs.
    pub fn enabled_file_extensions(&self) -> Vec<String> {
        let Some(registry) = self.registry.as_ref() else {
            return Vec::new();
        };
        let mut extensions = BTreeSet::new();
        for plugin in registry.plugins() {
            if !self.is_enabled(plugin.id()) {
                continue;
            }
            for source in &plugin.manifest.contributes.sources {
                if source.kind() == SourceKind::FileBacked {
                    for ext in &source.extensions {
                        extensions.insert(ext.clone());
                    }
                }
            }
        }
        extensions.into_iter().collect()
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

    /// Page tools of enabled plugins, in plugin-id order.
    pub fn page_tools(&self) -> Vec<PageTool> {
        self.registry
            .iter()
            .flat_map(PluginRegistry::plugins)
            .filter(|plugin| self.is_enabled(plugin.id()))
            .flat_map(InstalledPlugin::page_tools)
            .collect()
    }

    /// The host for an enabled plugin, created on first use with the setting
    /// values read at scan time; no I/O. The process starts on the first
    /// request.
    pub fn host(&self, plugin_id: &str) -> Option<Arc<PluginHost>> {
        if !self.is_enabled(plugin_id) || self.retired.load(Ordering::Acquire) {
            return None;
        }
        let plugin = self.plugin(plugin_id)?;
        let launcher = plugin.launcher()?;
        let mut hosts = lock(&self.hosts);
        if self.retired.load(Ordering::Acquire) {
            return None;
        }
        let host = hosts.entry(plugin_id.to_owned()).or_insert_with(|| {
            let params =
                InitializeParams::new(self.locale, image_media_types(), plugin.settings.clone());
            Arc::new(PluginHost::new(
                Box::new(launcher),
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

    /// Whether any host has a live plugin process. UI-safe: takes only short
    /// locks and never blocks on I/O.
    pub fn has_running_host(&self) -> bool {
        lock(&self.hosts)
            .values()
            .any(|host| host.status() == PluginStatus::Running)
    }

    /// Live hosts that have been quiet for at least `idle_for`. UI-safe: takes
    /// only short locks and never blocks on I/O.
    pub fn idle_hosts(&self, idle_for: Duration) -> Vec<Arc<PluginHost>> {
        let candidates: Vec<Arc<PluginHost>> = {
            let hosts = lock(&self.hosts);
            if hosts.is_empty() {
                return Vec::new();
            }
            hosts.values().cloned().collect()
        };
        candidates
            .into_iter()
            .filter(|host| host.is_idle_for(idle_for))
            .collect()
    }

    /// Test hook: serve `plugin_id` from a host built around a fake plugin.
    #[doc(hidden)]
    pub fn insert_host(&self, plugin_id: &str, host: Arc<PluginHost>) {
        lock(&self.hosts).insert(plugin_id.to_owned(), host);
    }

    pub fn shutdown(&self) {
        let hosts: Vec<_> = {
            let mut hosts = lock(&self.hosts);
            self.retired.store(true, Ordering::Release);
            hosts.drain().map(|(_, host)| host).collect()
        };
        shutdown_hosts(hosts);
    }

    pub fn plugin(&self, plugin_id: &str) -> Option<&InstalledPlugin> {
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
