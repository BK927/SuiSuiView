//! The strip prescan against a fake plugin book whose plugin does not
//! implement the optional `source/readPrefix`.

#[path = "../../../../crates/suisuiview-source/src/plugin/tests/fake.rs"]
#[allow(dead_code)]
mod fake;

use super::scan_pages;
use crate::core::plugin; // for `fake`
use crate::core::plugin::host::{HostConfig, PluginHost};
use crate::core::plugin::protocol::{method, InitializeParams, METHOD_NOT_FOUND};
use crate::core::source::plugin::PluginBookSource;
use crate::core::source::BookSource;
use fake::{serve, FakeIo, FakeLauncher};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const PAGES: usize = 6;

fn png_bytes() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(4, 6, image::Rgba([40, 90, 200, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

/// A book of `PAGES` PNG pages; `source/readPrefix` is not implemented.
fn plugin_without_read_prefix(io: FakeIo) {
    let png = png_bytes();
    serve(io, move |io, message| {
        let id = &message["id"];
        match message["method"].as_str() {
            Some(method::SOURCE_OPEN) => {
                let pages: Vec<Value> = (0..PAGES)
                    .map(|page| json!({ "name": format!("{page:03}.png") }))
                    .collect();
                io.reply(
                    id,
                    json!({ "bookKey": "k", "stableId": "strip-scan", "title": "t", "pages": pages }),
                );
            }
            Some(method::SOURCE_READ_PREFIX) => {
                io.reply_error(id, METHOD_NOT_FOUND, "not implemented", Value::Null)
            }
            Some(method::SOURCE_READ_PAGE) => io.reply_attachment(id, json!({}), "image/png", &png),
            _ => {}
        }
    });
}

#[test]
fn the_prescan_stops_once_a_plugin_book_cannot_read_prefixes() {
    let (launcher, stats) = FakeLauncher::new(plugin_without_read_prefix);
    let params = InitializeParams::new("en-US", vec!["image/png".into()], serde_json::Map::new());
    let config = HostConfig {
        restart_backoff: Duration::ZERO,
        ..HostConfig::default()
    };
    let host = Arc::new(PluginHost::new(Box::new(launcher), params, config));
    // An id no installed runtime serves, so the book keeps this host.
    let book = PluginBookSource::open(
        host,
        "strip-scan-fake",
        "file",
        "book.synthetic",
        PathBuf::from("book.synthetic"),
    )
    .unwrap();
    assert!(book.reads_page_prefix_cheaply());
    let page_ids: Vec<_> = (0..book.page_count())
        .map(|index| book.page_id(index).unwrap())
        .collect();

    let mut delivered = Vec::new();
    scan_pages(
        &book,
        &page_ids,
        || true,
        |batch| {
            delivered.extend(batch);
            true
        },
    );

    // The first prefix read finds out there is none and reads that page
    // whole; the rest of the book is not downloaded for its headers.
    assert_eq!(stats.received_method(method::SOURCE_READ_PREFIX).len(), 1);
    assert_eq!(stats.received_method(method::SOURCE_READ_PAGE).len(), 1);
    assert_eq!(delivered, vec![(page_ids[0], [4, 6])]);
}
