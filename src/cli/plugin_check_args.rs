//! `--plugin-check <plugin-dir> [--open <source-id> <locator>] [--pages <count>]`
//!
//! Validates a plugin folder, runs the handshake, and optionally opens one
//! book and reads its first pages. Pages are reported by size and detected
//! format only; their contents are never printed or saved.

use super::{CliCommand, CliError};
use crate::core::decoder_backend::detect_format;
use crate::core::plugin::host::{HostConfig, PluginHost};
use crate::core::plugin::locator::RemoteBookLocation;
use crate::core::plugin::manifest::{PluginManifest, SourceKind};
use crate::core::plugin::protocol::InitializeParams;
use crate::core::plugin::registry::{load_plugin_dir, InstalledPlugin};
use crate::core::plugin::runtime;
use crate::core::source::plugin::PluginBookSource;
use crate::core::source::BookSource;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

const DEFAULT_PAGES: usize = 1;

pub(super) fn parse(mut args: impl Iterator<Item = OsString>) -> Result<CliCommand, CliError> {
    let dir = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| CliError::new("--plugin-check needs a plugin folder"))?;
    let mut open = None;
    let mut pages = DEFAULT_PAGES;
    while let Some(arg) = args.next() {
        if arg == "--open" {
            let source = args.next().and_then(|value| value.into_string().ok());
            let locator = args.next().and_then(|value| value.into_string().ok());
            let (Some(source), Some(locator)) = (source, locator) else {
                return Err(CliError::new("--open needs <source-id> <locator>"));
            };
            open = Some((source, locator));
        } else if arg == "--pages" {
            pages = args
                .next()
                .and_then(|value| value.into_string().ok())
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| CliError::new("--pages needs a count"))?;
        } else {
            return Err(CliError::new(format!(
                "unknown --plugin-check option: {}",
                arg.to_string_lossy()
            )));
        }
    }
    Ok(CliCommand::PluginCheck { dir, open, pages })
}

pub(super) fn run(
    dir: &std::path::Path,
    open: Option<(String, String)>,
    pages: usize,
) -> Result<(), String> {
    let plugin = load_plugin_dir(dir).map_err(|reason| format!("plugin did not load: {reason}"))?;
    print_manifest(&plugin.manifest);
    let params = InitializeParams::new(
        "en-US",
        runtime::image_media_types(),
        runtime::load_settings(&plugin),
    );
    let host = Arc::new(PluginHost::new(
        Box::new(plugin.launcher()),
        params,
        HostConfig::default(),
    ));
    let result = check(&host, &plugin, open, pages);
    host.shutdown();
    let stderr = host.stderr_tail();
    if !stderr.is_empty() {
        println!("plugin stderr (tail):\n{}", stderr.trim_end());
    }
    result
}

fn check(
    host: &Arc<PluginHost>,
    plugin: &InstalledPlugin,
    open: Option<(String, String)>,
    pages: usize,
) -> Result<(), String> {
    let manifest = &plugin.manifest;
    let started = Instant::now();
    let handshake = host
        .start()
        .map_err(|error| format!("handshake failed: {error}"))?;
    println!(
        "handshake ok in {} ms: {} {}, sources {:?}, catalogs {:?}, prefetch {}, thumbnails {}",
        started.elapsed().as_millis(),
        handshake.plugin.name,
        handshake.plugin.version,
        handshake.capabilities.sources,
        handshake.capabilities.catalogs,
        handshake.capabilities.prefetch,
        handshake.capabilities.thumbnails,
    );
    for source in &manifest.contributes.sources {
        if !handshake.capabilities.sources.contains(&source.id) {
            println!(
                "warning: manifest source {:?} is not in the handshake capabilities",
                source.id
            );
        }
    }
    for source in &handshake.capabilities.sources {
        if manifest.source(source).is_none() {
            println!("warning: handshake source {source:?} is not declared in plugin.json");
        }
    }

    let Some((source_id, locator)) = open else {
        return Ok(());
    };
    let source = manifest
        .source(&source_id)
        .ok_or_else(|| format!("plugin.json declares no source {source_id:?}"))?;
    let (locator, path) = match source.kind() {
        SourceKind::FileBacked => {
            let path = std::path::absolute(&locator).map_err(|error| error.to_string())?;
            (path.to_string_lossy().into_owned(), path)
        }
        SourceKind::Remote => {
            let path = RemoteBookLocation {
                plugin_id: plugin.id().to_owned(),
                source_id: source_id.clone(),
                locator: locator.clone(),
            }
            .to_path();
            (locator, path)
        }
    };
    let started = Instant::now();
    let book = PluginBookSource::open(Arc::clone(host), plugin.id(), &source_id, &locator, path)
        .map_err(|error| format!("source/open failed: {error}"))?;
    println!(
        "open ok in {} ms: {} pages, book id {}",
        started.elapsed().as_millis(),
        book.page_count(),
        book.book_id()
    );
    for index in 0..pages.min(book.page_count()) {
        let started = Instant::now();
        let bytes = book
            .read_page(index)
            .map_err(|error| format!("source/readPage {index} failed: {error}"))?;
        let format = detect_format(&bytes).map_or_else(
            || "unrecognized format".to_owned(),
            |format| format!("{format:?}"),
        );
        println!(
            "page {index} {}: {} bytes, {format}, {} ms",
            book.page_name(index).unwrap_or_default(),
            bytes.len(),
            started.elapsed().as_millis()
        );
    }
    Ok(())
}

fn print_manifest(manifest: &PluginManifest) {
    println!(
        "plugin.json ok: {} {} ({})",
        manifest.id,
        manifest.version,
        manifest.name.resolve("en-US")
    );
    for source in &manifest.contributes.sources {
        match &source.scheme {
            Some(scheme) => println!("  remote source {:?} (scheme {scheme})", source.id),
            None => println!(
                "  file source {:?}: {}",
                source.id,
                source.extensions.join(", ")
            ),
        }
    }
    for catalog in &manifest.contributes.catalogs {
        println!(
            "  catalog {:?} opens with source {:?}",
            catalog.id, catalog.source
        );
    }
    let permissions = &manifest.permissions;
    println!(
        "  declared permissions: network {:?}, filesystem {:?}, spawn {:?}",
        permissions.network, permissions.filesystem, permissions.spawn
    );
}
