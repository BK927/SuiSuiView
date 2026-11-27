//! `BookSource` backed by a plugin (ADR 0006). Opening sends `source/open`;
//! page reads send `source/readPage` and block the calling worker thread
//! until the bytes arrive or the deadline passes.

use super::{
    next_source_instance_id, BookSource, PageReadCompression, PageReadHint, PageReadSourceKind,
    SharedSource, SourceError,
};
use crate::core::plugin::host::{PluginError, PluginHost};
use crate::core::plugin::locator::{is_virtual_book_path, RemoteBookLocation};
use crate::core::plugin::protocol::{method, METHOD_NOT_FOUND};
use crate::core::plugin::runtime;
use blake3::Hasher;
use serde::Deserialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const PREFIX_TIMEOUT: Duration = Duration::from_secs(30);
const ADJACENT_TIMEOUT: Duration = Duration::from_secs(30);
/// Pages after the one just read that the plugin is told to warm up.
const PREFETCH_AHEAD: usize = 3;

/// Open a file whose extension an enabled plugin claims.
pub(super) fn open_file_backed(path: &Path) -> Result<(SharedSource, Option<usize>), SourceError> {
    let runtime = runtime::current().ok_or_else(|| unavailable(path))?;
    let (plugin, source) = runtime
        .file_source_for_path(path)
        .ok_or_else(|| unavailable(path))?;
    let host = runtime.host(plugin.id()).ok_or_else(|| unavailable(path))?;
    let absolute = std::path::absolute(path)?;
    let source = PluginBookSource::open(
        host,
        plugin.id(),
        &source.id,
        &absolute.to_string_lossy(),
        path.to_path_buf(),
    )?;
    Ok((Arc::new(source), None))
}

/// Open a `suisui-plugin:` virtual path.
pub(super) fn open_remote(path: &Path) -> Result<(SharedSource, Option<usize>), SourceError> {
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
    let source = PluginBookSource::open(
        host,
        &location.plugin_id,
        &location.source_id,
        &location.locator,
        path.to_path_buf(),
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
    host: Arc<PluginHost>,
    book_key: Value,
    path: PathBuf,
    title: String,
    book_id: String,
    pages: Vec<PluginPage>,
    instance_id: u64,
    /// Highest page index already sent as a prefetch hint.
    hinted_through: AtomicUsize,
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
        let reply = host
            .request(
                method::SOURCE_OPEN,
                json!({ "sourceId": source_id, "locator": locator }),
                OPEN_TIMEOUT,
            )
            .map_err(SourceError::Plugin)?;
        let result: OpenResult = serde_json::from_value(reply.result).map_err(|error| {
            SourceError::Unsupported(format!("The plugin returned an invalid book: {error}"))
        })?;
        if result.book_key.is_null() || result.stable_id.trim().is_empty() {
            return Err(SourceError::Unsupported(
                "The plugin returned a book without a key or stable id.".to_owned(),
            ));
        }
        if result.pages.is_empty() {
            return Err(SourceError::NoPages(path));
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
        let title = if result.title.trim().is_empty() {
            fallback_title(&path, locator)
        } else {
            result.title
        };
        Ok(Self {
            host,
            book_key: result.book_key,
            book_id: plugin_book_id(plugin_id, &result.stable_id),
            path,
            title,
            pages: result.pages,
            instance_id: next_source_instance_id(),
            hinted_through: AtomicUsize::new(0),
        })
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

    fn read(&self, method: &str, params: Value, timeout: Duration) -> Result<Vec<u8>, SourceError> {
        let reply = self
            .host
            .request(method, params, timeout)
            .map_err(SourceError::Plugin)?;
        reply
            .attachment
            .map(|attachment| attachment.bytes)
            .ok_or_else(|| {
                SourceError::Unsupported("The plugin returned a page without bytes.".to_owned())
            })
    }

    /// Ask the plugin to warm the next pages. Forward reading is the common
    /// case; the hint is cheap and the plugin may ignore it.
    fn hint_after(&self, index: usize) {
        let last = (index + PREFETCH_AHEAD).min(self.pages.len().saturating_sub(1));
        let previous = self.hinted_through.fetch_max(last, Ordering::Relaxed);
        if last <= previous && previous != 0 {
            return;
        }
        let first = (index + 1).max(previous + 1);
        let indices: Vec<usize> = (first..=last).collect();
        if !indices.is_empty() {
            self.host.notify(
                method::SOURCE_PREFETCH,
                json!({ "bookKey": self.book_key, "indices": indices }),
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
            json!({ "bookKey": self.book_key, "index": index, "variant": "original" }),
            READ_TIMEOUT,
        )?;
        self.hint_after(index);
        Ok(bytes)
    }

    fn read_page_prefix(&self, index: usize, max_bytes: usize) -> Result<Vec<u8>, SourceError> {
        self.check_index(index)?;
        let prefix = self.read(
            method::SOURCE_READ_PREFIX,
            json!({ "bookKey": self.book_key, "index": index, "maxBytes": max_bytes }),
            PREFIX_TIMEOUT,
        );
        let mut bytes = match prefix {
            // `source/readPrefix` is optional.
            Err(SourceError::Plugin(PluginError::Remote(error)))
                if error.code == METHOD_NOT_FOUND =>
            {
                self.read_page(index)?
            }
            other => other?,
        };
        bytes.truncate(max_bytes);
        Ok(bytes)
    }

    fn source_instance_id(&self) -> u64 {
        self.instance_id
    }
}

impl Drop for PluginBookSource {
    fn drop(&mut self) {
        self.host
            .notify(method::SOURCE_CLOSE, json!({ "bookKey": self.book_key }));
    }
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
