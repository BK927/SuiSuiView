//! `--plugin-check <plugin-dir> [--open <source-id> <locator>] [--pages <count>]
//! [--catalog <catalog-id>] [--search <text>]`
//!
//! Validates a plugin folder, runs the handshake, and optionally opens one
//! book (reading its first pages and asking for its neighbours) and lists the
//! first page of a catalog. Pages and thumbnails are reported by size and
//! detected format only; their contents are never printed or saved.

use super::{CliCommand, CliError};
use crate::core::decoder_backend::detect_format;
use crate::core::plugin::catalog::{self, CatalogQuery};
use crate::core::plugin::host::{HostConfig, PluginHost};
use crate::core::plugin::locator::RemoteBookLocation;
use crate::core::plugin::manifest::{
    unknown_fields, PluginManifest, SourceKind, MANIFEST_FILE_NAME,
};
use crate::core::plugin::page_tool::command_text;
use crate::core::plugin::protocol::InitializeParams;
use crate::core::plugin::registry::{load_plugin_dir, InstalledPlugin};
use crate::core::plugin::runtime;
use crate::core::source::plugin::{adjacent_locator, PluginBookSource};
use crate::core::source::BookSource;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

const DEFAULT_PAGES: usize = 1;
/// Catalog items printed by title; the rest are counted.
const LISTED_ITEMS: usize = 5;

#[derive(Debug, Clone, Default)]
pub struct PluginCheckOptions {
    open: Option<(String, String)>,
    pages: usize,
    catalog: Option<String>,
    search: Option<String>,
}

pub(super) fn parse(mut args: impl Iterator<Item = OsString>) -> Result<CliCommand, CliError> {
    let dir = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| CliError::new("--plugin-check needs a plugin folder"))?;
    let mut options = PluginCheckOptions {
        pages: DEFAULT_PAGES,
        ..PluginCheckOptions::default()
    };
    let text = |args: &mut dyn Iterator<Item = OsString>| {
        args.next().and_then(|value| value.into_string().ok())
    };
    while let Some(arg) = args.next() {
        if arg == "--open" {
            let (Some(source), Some(locator)) = (text(&mut args), text(&mut args)) else {
                return Err(CliError::new("--open needs <source-id> <locator>"));
            };
            options.open = Some((source, locator));
        } else if arg == "--pages" {
            options.pages = text(&mut args)
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| CliError::new("--pages needs a count"))?;
        } else if arg == "--catalog" {
            options.catalog =
                Some(text(&mut args).ok_or_else(|| CliError::new("--catalog needs a catalog id"))?);
        } else if arg == "--search" {
            options.search =
                Some(text(&mut args).ok_or_else(|| CliError::new("--search needs a text"))?);
        } else {
            return Err(CliError::new(format!(
                "unknown --plugin-check option: {}",
                arg.to_string_lossy()
            )));
        }
    }
    if options.search.is_some() && options.catalog.is_none() {
        return Err(CliError::new("--search needs --catalog"));
    }
    Ok(CliCommand::PluginCheck { dir, options })
}

pub(super) fn run(dir: &std::path::Path, options: PluginCheckOptions) -> Result<(), String> {
    let plugin = load_plugin_dir(dir).map_err(|reason| format!("plugin did not load: {reason}"))?;
    print_manifest(&plugin.manifest);
    let bytes = std::fs::read(dir.join(MANIFEST_FILE_NAME)).unwrap_or_default();
    for field in unknown_fields(&bytes) {
        println!("warning: plugin.json field {field:?} is unknown and ignored");
    }
    let launcher = plugin
        .launcher()
        .filter(|_| plugin.manifest.has_conversation());
    let Some(launcher) = launcher else {
        println!("nothing to talk to: add the plugin in SuiSuiView to test its page tools");
        return Ok(());
    };
    let params = InitializeParams::new(
        "en-US",
        runtime::image_media_types(),
        plugin.settings.clone(),
    );
    let host = Arc::new(PluginHost::new(
        Box::new(launcher),
        params,
        HostConfig::default(),
    ));
    let result = check(&host, &plugin, options);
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
    options: PluginCheckOptions,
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
    let declared_sources: Vec<&str> = manifest
        .contributes
        .sources
        .iter()
        .map(|source| source.id.as_str())
        .collect();
    let declared_catalogs: Vec<&str> = manifest
        .contributes
        .catalogs
        .iter()
        .map(|catalog| catalog.id.as_str())
        .collect();
    warn_mismatch("source", &declared_sources, &handshake.capabilities.sources);
    warn_mismatch(
        "catalog",
        &declared_catalogs,
        &handshake.capabilities.catalogs,
    );

    if let Some((source_id, locator)) = &options.open {
        check_book(host, plugin, source_id, locator, options.pages)?;
    }
    if let Some(catalog_id) = &options.catalog {
        check_catalog(host, manifest, catalog_id, options.search.as_deref())?;
    }
    Ok(())
}

fn warn_mismatch(kind: &str, declared: &[&str], reported: &[String]) {
    for id in declared {
        if !reported.iter().any(|reported| reported == id) {
            println!("warning: {kind} {id:?} in plugin.json is not in the handshake capabilities");
        }
    }
    for id in reported {
        if !declared.contains(&id.as_str()) {
            println!("warning: handshake {kind} {id:?} is not declared in plugin.json");
        }
    }
}

fn check_book(
    host: &Arc<PluginHost>,
    plugin: &InstalledPlugin,
    source_id: &str,
    locator: &str,
    pages: usize,
) -> Result<(), String> {
    let source = plugin
        .manifest
        .source(source_id)
        .ok_or_else(|| format!("plugin.json declares no source {source_id:?}"))?;
    let (locator, path) = match source.kind() {
        SourceKind::FileBacked => {
            let path = std::path::absolute(locator).map_err(|error| error.to_string())?;
            (path.to_string_lossy().into_owned(), path)
        }
        SourceKind::Remote => {
            let path = RemoteBookLocation {
                plugin_id: plugin.id().to_owned(),
                source_id: source_id.to_owned(),
                locator: locator.to_owned(),
            }
            .to_path();
            (locator.to_owned(), path)
        }
    };
    let started = Instant::now();
    let book = PluginBookSource::open(Arc::clone(host), plugin.id(), source_id, &locator, path)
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
        println!(
            "page {index} {}: {}, {} ms",
            book.page_name(index).unwrap_or_default(),
            describe_bytes(&bytes),
            started.elapsed().as_millis()
        );
    }
    if source.kind() == SourceKind::Remote {
        for (label, direction) in [("previous", -1), ("next", 1)] {
            let neighbour = adjacent_locator(host, source_id, &locator, direction);
            println!("{label} book: {}", neighbour.as_deref().unwrap_or("(none)"));
        }
    }
    Ok(())
}

fn check_catalog(
    host: &PluginHost,
    manifest: &PluginManifest,
    catalog_id: &str,
    search: Option<&str>,
) -> Result<(), String> {
    if !manifest
        .contributes
        .catalogs
        .iter()
        .any(|catalog| catalog.id == catalog_id)
    {
        return Err(format!("plugin.json declares no catalog {catalog_id:?}"));
    }
    let started = Instant::now();
    let description = catalog::describe(host, catalog_id)
        .map_err(|error| format!("catalog/describe failed: {error}"))?;
    println!(
        "describe ok in {} ms: {} filter groups, search {}",
        started.elapsed().as_millis(),
        description.filters.len(),
        description.search.is_some()
    );
    for group in &description.filters {
        let options: Vec<&str> = group
            .options
            .iter()
            .map(|option| option.id.as_str())
            .collect();
        println!(
            "  filter {:?}: {options:?}, default {:?}, style {:?}",
            group.id, group.default, group.style
        );
    }
    let ids = |ids: Vec<&String>| format!("{ids:?}");
    println!(
        "  look: {:?}, color {:?}, columns {}, buttons {} (never pressed here)",
        description.view,
        description.color,
        ids(description.columns.iter().map(|it| &it.id).collect()),
        ids(description.buttons.iter().map(|it| &it.id).collect()),
    );
    let search = search.unwrap_or_default().trim();
    if !search.is_empty() && description.search.is_none() {
        return Err("the catalog offers no search, so SuiSuiView would not send one".to_owned());
    }
    let query = CatalogQuery {
        filters: description.default_filters(),
        search: search.to_owned(),
    };
    let started = Instant::now();
    let page = catalog::list(host, catalog_id, &query, None)
        .map_err(|error| format!("catalog/list failed: {error}"))?;
    println!(
        "list ok in {} ms: {} items, more pages: {}",
        started.elapsed().as_millis(),
        page.items.len(),
        page.next_cursor.is_some()
    );
    for section in &page.sections {
        println!(
            "  section {:?} {:?}: {} items",
            section.kind,
            section.title,
            section.items.len()
        );
    }
    for item in page.items.iter().take(LISTED_ITEMS) {
        println!("  {} -> {}", item.title, item.locator);
    }
    let above = page.sections.iter().flat_map(|section| &section.items);
    let mut listed = page.items.iter().chain(above);
    if let Some(thumbnail) = listed.find_map(|item| item.thumbnail.as_deref()) {
        let started = Instant::now();
        let attachment = catalog::read_thumbnail(host, thumbnail)
            .map_err(|error| format!("catalog/readThumbnail failed: {error}"))?;
        println!(
            "thumbnail ok in {} ms: {}",
            started.elapsed().as_millis(),
            describe_bytes(&attachment.bytes)
        );
    }
    Ok(())
}

fn describe_bytes(bytes: &[u8]) -> String {
    let format = detect_format(bytes).map_or_else(
        || "unrecognized format".to_owned(),
        |format| format!("{format:?}"),
    );
    format!("{} bytes, {format}", bytes.len())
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
    let program = manifest.program.as_ref().or(manifest.command.as_ref());
    for tool in &manifest.contributes.page_tools {
        println!(
            "  page tool {:?}: scales {:?}, {}",
            tool.id,
            tool.scales,
            command_text(program.map_or("", String::as_str), &tool.run)
        );
    }
    let permissions = &manifest.permissions;
    println!(
        "  declared permissions: network {:?}, filesystem {:?}, spawn {:?}, content warning {}",
        permissions.network, permissions.filesystem, permissions.spawn, manifest.content_warning
    );
}
