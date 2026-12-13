//! `BookSource` backed by a plugin (ADR 0006). Opening sends `source/open`;
//! page reads send `source/readPage` and block the calling worker thread
//! until the bytes arrive or the deadline passes.

use super::{
    next_source_instance_id, BookSource, PageReadCompression, PageReadHint, PageReadSourceKind,
    SharedSource, SourceError,
};
use crate::plugin::host::{PluginError, PluginHost};
use crate::plugin::locator::{is_virtual_book_path, RemoteBookLocation};
use crate::plugin::protocol::{method, METHOD_NOT_FOUND};
use crate::plugin::runtime;
use blake3::Hasher;
use serde::Deserialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const PREFIX_TIMEOUT: Duration = Duration::from_secs(30);
const ADJACENT_TIMEOUT: Duration = Duration::from_secs(30);
/// Pages after the one just read that the plugin is told to warm up.
const PREFETCH_AHEAD: usize = 3;

/// Why a plugin book is opened, sent as `source/open` `intent` (ADR 0006).
/// A preview open reads a page or two for a thumbnail and may stay open in a
/// small cache, so a plugin should not take it for the book being read
/// (and, for example, read ahead of it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpenIntent {
    #[default]
    Read,
    Preview,
}

/// Open a file whose extension an enabled plugin claims.
pub(super) fn open_file_backed(
    path: &Path,
    intent: OpenIntent,
) -> Result<(SharedSource, Option<usize>), SourceError> {
    let runtime = runtime::current().ok_or_else(|| unavailable(path))?;
    let (plugin, source) = runtime
        .file_source_for_path(path)
        .ok_or_else(|| unavailable(path))?;
    let host = runtime.host(plugin.id()).ok_or_else(|| unavailable(path))?;
    let absolute = std::path::absolute(path)?;
    let source = PluginBookSource::open_with_intent(
        host,
        plugin.id(),
        &source.id,
        &absolute.to_string_lossy(),
        path.to_path_buf(),
        intent,
    )?;
    Ok((Arc::new(source), None))
}

/// Open a `suisui-plugin:` virtual path.
pub(super) fn open_remote(
    path: &Path,
    intent: OpenIntent,
) -> Result<(SharedSource, Option<usize>), SourceError> {
    let location = RemoteBookLocation::parse(path).ok_or_else(|| {
        SourceError::Unsupported("This plugin book location is malformed.".to_owned())
    })?;
    let missing = || {
        SourceError::Unsupported(format!(
            "The plugin \"{}\" that opens this book is not installed or not enabled.",
            location.plugin_id
        ))
    };
    let runtime = runtime::current().ok_or_else(missing)?;
    runtime
        .remote_source(&location.plugin_id, &location.source_id)
        .ok_or_else(missing)?;
    let host = runtime.host(&location.plugin_id).ok_or_else(missing)?;
    let source = PluginBookSource::open_with_intent(
        host,
        &location.plugin_id,
        &location.source_id,
        &location.locator,
        path.to_path_buf(),
        intent,
    )?;
    Ok((Arc::new(source), None))
}

/// The remote book before (`direction < 0`) or after a virtual path, from
/// `source/adjacent`. `None` when there is none, the plugin does not
/// implement it, or the call fails. Blocks; call it off the UI thread.
pub fn adjacent_remote_book(path: &Path, direction: isize) -> Option<PathBuf> {
    let location = RemoteBookLocation::parse(path)?;
    let runtime = runtime::current()?;
    runtime.remote_source(&location.plugin_id, &location.source_id)?;
    let host = runtime.host(&location.plugin_id)?;
    let locator = adjacent_locator(&host, &location.source_id, &location.locator, direction)?;
    Some(
        RemoteBookLocation {
            locator,
            ..location
        }
        .to_path(),
    )
}

/// `source/adjacent` for one locator: the neighbouring locator, or `None`.
pub fn adjacent_locator(
    host: &PluginHost,
    source_id: &str,
    locator: &str,
    direction: isize,
) -> Option<String> {
    let reply = host
        .request(
            method::SOURCE_ADJACENT,
            json!({
                "sourceId": source_id,
                "locator": locator,
                "direction": if direction < 0 { -1 } else { 1 },
            }),
            ADJACENT_TIMEOUT,
        )
        .ok()?;
    let next = reply.result.get("locator")?.as_str()?;
    (!next.is_empty() && next != locator).then(|| next.to_owned())
}

fn unavailable(path: &Path) -> SourceError {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned())
        .unwrap_or_default();
    SourceError::Unsupported(format!(
        "No enabled plugin opens .{extension} files anymore."
    ))
}

pub struct PluginBookSource {
    plugin_id: String,
    source_id: String,
    locator: String,
    intent: OpenIntent,
    session: Mutex<Session>,
    path: PathBuf,
    title: String,
    book_id: String,
    pages: Vec<PluginPage>,
    instance_id: u64,
    /// Sliding forward prefetch window; resets on backward jumps and restarts.
    prefetch: Mutex<PrefetchWindow>,
    /// Cached once `source/readPrefix` answers `METHOD_NOT_FOUND`.
    supports_read_prefix: AtomicBool,
}

#[derive(Default)]
struct PrefetchWindow {
    last_read: Option<usize>,
    hinted_through: usize,
}

impl PrefetchWindow {
    fn reset(&mut self) {
        self.last_read = None;
        self.hinted_through = 0;
    }

    fn next_hints(&mut self, index: usize, page_count: usize) -> Vec<usize> {
        let max_index = page_count.saturating_sub(1);
        let last = (index + PREFETCH_AHEAD).min(max_index);
        let jumped_back = self.last_read.is_some_and(|prev| index < prev);
        let jumped_past = self.last_read.is_some() && index > self.hinted_through;
        let first = if self.last_read.is_none() || jumped_back || jumped_past {
            index + 1
        } else {
            (index + 1).max(self.hinted_through + 1)
        };
        self.last_read = Some(index);
        if first > last {
            return Vec::new();
        }
        self.hinted_through = last;
        (first..=last).collect()
    }
}

/// The process and book key this book is read through. A book key belongs
/// to one plugin process; after a crash restart, a settings restart or a
/// rescan that replaced the host, the book is opened again by its locator.
struct Session {
    host: Arc<PluginHost>,
    book_key: Value,
    generation: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenResult {
    book_key: Value,
    stable_id: String,
    #[serde(default)]
    title: String,
    pages: Vec<PluginPage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginPage {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    byte_size: Option<u64>,
}

impl PluginBookSource {
    pub fn open(
        host: Arc<PluginHost>,
        plugin_id: &str,
        source_id: &str,
        locator: &str,
        path: PathBuf,
    ) -> Result<Self, SourceError> {
        Self::open_with_intent(host, plugin_id, source_id, locator, path, OpenIntent::Read)
    }

    pub fn open_with_intent(
        host: Arc<PluginHost>,
        plugin_id: &str,
        source_id: &str,
        locator: &str,
        path: PathBuf,
        intent: OpenIntent,
    ) -> Result<Self, SourceError> {
        let (result, generation) = request_open(&host, source_id, locator, &path, intent)?;
        let title = if result.title.trim().is_empty() {
            fallback_title(&path, locator)
        } else {
            result.title
        };
        Ok(Self {
            plugin_id: plugin_id.to_owned(),
            source_id: source_id.to_owned(),
            locator: locator.to_owned(),
            intent,
            session: Mutex::new(Session {
                host,
                book_key: result.book_key,
                generation,
            }),
            book_id: plugin_book_id(plugin_id, &result.stable_id),
            path,
            title,
            pages: result.pages,
            instance_id: next_source_instance_id(),
            prefetch: Mutex::new(PrefetchWindow::default()),
            supports_read_prefix: AtomicBool::new(true),
        })
    }

    /// The host and key to read through, reopening the book when its host
    /// was replaced or restarted since the key was issued.
    fn session(&self) -> Result<(Arc<PluginHost>, Value, u64), SourceError> {
        let mut session = lock(&self.session);
        // A settings change or rescan may have given this plugin a new host.
        let host = runtime::current()
            .and_then(|runtime| runtime.host(&self.plugin_id))
            .unwrap_or_else(|| Arc::clone(&session.host));
        host.start().map_err(SourceError::Plugin)?;
        let generation = host.generation();
        if !Arc::ptr_eq(&host, &session.host) || generation != session.generation {
            let (reopened, generation) = request_open(
                &host,
                &self.source_id,
                &self.locator,
                &self.path,
                self.intent,
            )?;
            let same_pages = reopened.pages.len() == self.pages.len()
                && reopened
                    .pages
                    .iter()
                    .zip(&self.pages)
                    .all(|(new, old)| new.name == old.name);
            if !same_pages {
                return Err(SourceError::Unsupported(
                    "The book changed in the plugin; open it again.".to_owned(),
                ));
            }
            *session = Session {
                host: Arc::clone(&host),
                book_key: reopened.book_key,
                generation,
            };
            lock(&self.prefetch).reset();
            self.supports_read_prefix.store(true, Ordering::Relaxed);
        }
        Ok((host, session.book_key.clone(), session.generation))
    }

    /// One request with this book's key. If the process changed while the
    /// request was in flight, the key may have reached a different process,
    /// so the answer is discarded and the request is made once more.
    fn request(
        &self,
        method: &str,
        params: impl Fn(&Value) -> Value,
        timeout: Duration,
    ) -> Result<crate::plugin::host::Reply, SourceError> {
        let mut last_error = PluginError::Crashed;
        for _ in 0..2 {
            let (host, key, generation) = self.session()?;
            match host.request(method, params(&key), timeout) {
                _ if host.generation() != generation => last_error = PluginError::Crashed,
                Err(error @ (PluginError::Stopped | PluginError::Crashed)) => last_error = error,
                other => return other.map_err(SourceError::Plugin),
            }
        }
        Err(SourceError::Plugin(last_error))
    }

    fn check_index(&self, index: usize) -> Result<(), SourceError> {
        if index < self.pages.len() {
            Ok(())
        } else {
            Err(SourceError::InvalidPage {
                index,
                page_count: self.pages.len(),
            })
        }
    }

    fn read(
        &self,
        method: &str,
        params: impl Fn(&Value) -> Value,
        timeout: Duration,
    ) -> Result<Vec<u8>, SourceError> {
        let reply = self.request(method, params, timeout)?;
        reply
            .attachment
            .map(|attachment| attachment.bytes)
            .ok_or_else(|| {
                SourceError::Unsupported("The plugin returned a page without bytes.".to_owned())
            })
    }

    /// Ask the plugin to warm the next pages. Forward reading is the common
    /// case; jumping backward or reopening resets the sliding window.
    fn hint_after(&self, index: usize) {
        let indices = lock(&self.prefetch).next_hints(index, self.pages.len());
        if !indices.is_empty() {
            let session = lock(&self.session);
            session.host.notify(
                method::SOURCE_PREFETCH,
                json!({ "bookKey": session.book_key, "indices": indices }),
            );
        }
    }
}

impl BookSource for PluginBookSource {
    fn title(&self) -> &str {
        &self.title
    }

    fn source_path(&self) -> &Path {
        &self.path
    }

    fn book_id(&self) -> &str {
        &self.book_id
    }

    fn page_count(&self) -> usize {
        self.pages.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.pages.get(index).map(|page| page.name.as_str())
    }

    fn page_display_name(&self, index: usize) -> Option<Cow<'_, str>> {
        let page = self.pages.get(index)?;
        Some(Cow::Borrowed(
            page.display_name.as_deref().unwrap_or(&page.name),
        ))
    }

    fn page_byte_size(&self, index: usize) -> Option<u64> {
        self.pages.get(index)?.byte_size
    }

    fn page_read_hint(&self, index: usize) -> Option<PageReadHint> {
        self.pages.get(index)?;
        let size = self.page_byte_size(index);
        Some(PageReadHint {
            source_kind: PageReadSourceKind::Plugin,
            compression_method: PageReadCompression::Unknown,
            compressed_size: size,
            uncompressed_size: size,
        })
    }

    fn page_display_path(&self, index: usize) -> Option<String> {
        let name = self.page_display_name(index)?;
        if is_virtual_book_path(&self.path) {
            Some(format!("{}::{name}", self.title))
        } else {
            Some(format!("{}::{name}", self.path.display()))
        }
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        self.check_index(index)?;
        let bytes = self.read(
            method::SOURCE_READ_PAGE,
            |key| json!({ "bookKey": key, "index": index, "variant": "original" }),
            READ_TIMEOUT,
        )?;
        self.hint_after(index);
        Ok(bytes)
    }

    fn read_page_prefix(&self, index: usize, max_bytes: usize) -> Result<Vec<u8>, SourceError> {
        self.check_index(index)?;
        let mut bytes = if self.supports_read_prefix.load(Ordering::Relaxed) {
            let prefix = self.read(
                method::SOURCE_READ_PREFIX,
                |key| json!({ "bookKey": key, "index": index, "maxBytes": max_bytes }),
                PREFIX_TIMEOUT,
            );
            match prefix {
                // `source/readPrefix` is optional; cache absence so later probes
                // skip the extra RPC round-trip.
                Err(SourceError::Plugin(PluginError::Remote(error)))
                    if error.code == METHOD_NOT_FOUND =>
                {
                    self.supports_read_prefix.store(false, Ordering::Relaxed);
                    self.read_page(index)?
                }
                other => other?,
            }
        } else {
            self.read_page(index)?
        };
        bytes.truncate(max_bytes);
        Ok(bytes)
    }

    fn reads_page_prefix_cheaply(&self) -> bool {
        self.supports_read_prefix.load(Ordering::Relaxed)
    }

    fn source_instance_id(&self) -> u64 {
        self.instance_id
    }
}

impl Drop for PluginBookSource {
    fn drop(&mut self) {
        let session = lock(&self.session);
        session
            .host
            .notify(method::SOURCE_CLOSE, json!({ "bookKey": session.book_key }));
    }
}

/// `source/open`, validated. Returns the result and the host generation
/// that issued its book key.
fn request_open(
    host: &PluginHost,
    source_id: &str,
    locator: &str,
    path: &Path,
    intent: OpenIntent,
) -> Result<(OpenResult, u64), SourceError> {
    let mut params = json!({ "sourceId": source_id, "locator": locator });
    if intent == OpenIntent::Preview {
        // Omitted for reading, so plugins written before `intent` see the
        // same request as always.
        params["intent"] = json!("preview");
    }
    let reply = host
        .request(method::SOURCE_OPEN, params, OPEN_TIMEOUT)
        .map_err(SourceError::Plugin)?;
    let generation = host.generation();
    let result: OpenResult = serde_json::from_value(reply.result).map_err(|error| {
        SourceError::Unsupported(format!("The plugin returned an invalid book: {error}"))
    })?;
    if result.book_key.is_null() || result.stable_id.trim().is_empty() {
        return Err(SourceError::Unsupported(
            "The plugin returned a book without a key or stable id.".to_owned(),
        ));
    }
    if result.pages.is_empty() {
        return Err(SourceError::NoPages(path.to_path_buf()));
    }
    let mut names = HashSet::new();
    if result
        .pages
        .iter()
        .any(|page| page.name.is_empty() || !names.insert(page.name.as_str()))
    {
        return Err(SourceError::Unsupported(
            "The plugin returned empty or repeated page names.".to_owned(),
        ));
    }
    Ok((result, generation))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `book_id` of a plugin book: the plugin's `stableId` namespaced by the
/// plugin id, so two plugins can never collide.
pub fn plugin_book_id(plugin_id: &str, stable_id: &str) -> String {
    let mut hasher = Hasher::new();
    hasher.update(b"suisuiview:plugin-v1\0");
    hasher.update(plugin_id.as_bytes());
    hasher.update(&[0]);
    hasher.update(stable_id.as_bytes());
    format!("plugin:{}", hasher.finalize().to_hex())
}

fn fallback_title(path: &Path, locator: &str) -> String {
    if is_virtual_book_path(path) {
        return locator.to_owned();
    }
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| locator.to_owned())
}
