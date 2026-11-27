//! Drives the catalog view and thumbnail cache against a fake plugin served
//! through the process-wide runtime. One test owns the global runtime.

use super::thumbnails::{Thumbnail, ThumbnailCache, ThumbnailKey};
use super::{paint_thumbnail, CatalogPanel, CatalogView};
use crate::core::i18n::{I18n, Language};
use crate::core::plugin::locator::RemoteBookLocation;
use crate::core::plugin::protocol::method;
use crate::core::plugin::registry::PluginRegistry;
use crate::core::plugin::runtime::{self, PluginRuntime};
use crate::core::plugin::tests::catalog::fake_host;
use crate::core::plugin::tests::fake::{serve, FakeIo};
use crate::core::worker::DecodeOptions;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

const NAMES: [&str; 4] = ["red", "green", "blue", "gray"];

fn png_bytes() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(4, 6, image::Rgba([200, 40, 40, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

/// Four colour items, two per page, optionally reversed by the `order` filter.
fn catalog_plugin(png: Vec<u8>) -> impl Fn(FakeIo) + Send + Sync + 'static {
    move |io| {
        let png = png.clone();
        serve(io, move |io, message| {
            let id = &message["id"];
            let params = &message["params"];
            match message["method"].as_str() {
                Some(method::CATALOG_DESCRIBE) => io.reply(
                    id,
                    json!({ "filters": [{ "id": "order", "label": "Order", "default": "name",
                        "options": [{ "id": "name", "label": "Name" }, { "id": "reverse", "label": "Reverse" }] }] }),
                ),
                Some(method::CATALOG_LIST) => {
                    let mut names = NAMES.to_vec();
                    if params["filters"]["order"] == "reverse" {
                        names.reverse();
                    }
                    let start = params["cursor"].as_u64().unwrap_or(0) as usize;
                    let end = (start + 2).min(names.len());
                    let items: Vec<Value> = names[start..end]
                        .iter()
                        .map(|name| json!({ "locator": name, "title": name, "thumbnail": format!("thumb:{name}") }))
                        .collect();
                    let next = if end < names.len() { json!(end) } else { Value::Null };
                    io.reply(id, json!({ "items": items, "nextCursor": next }));
                }
                Some(method::CATALOG_READ_THUMBNAIL) => {
                    io.reply_attachment(id, json!({}), "image/png", &png)
                }
                _ => {}
            }
        })
    }
}

fn install_runtime() -> (
    std::path::PathBuf,
    crate::core::plugin::tests::fake::FakeStats,
) {
    let root = crate::core::plugin::tests::temp_test_dir("catalog-panel");
    let dir = root.join("synth");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plugin.json"),
        json!({
            "id": "synth", "name": "Synth", "version": "1", "protocol": "1",
            "command": "plugin.exe", "contentWarning": true,
            "contributes": {
                "sources": [{ "id": "web", "scheme": "synth" }],
                "catalogs": [{ "id": "colors", "title": "Colors", "source": "web" }]
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(dir.join("plugin.exe"), b"").unwrap();
    let registry = PluginRegistry::scan(&root);
    let enabled: BTreeSet<String> = ["synth".to_owned()].into();
    let runtime = PluginRuntime::with_registry(Some(registry), enabled, Language::EnUs);
    let (host, stats) = fake_host(catalog_plugin(png_bytes()));
    runtime.insert_host("synth", host);
    runtime::replace(Some(Arc::new(runtime)));
    (root, stats)
}

fn settle(ctx: &egui::Context, view: &mut CatalogView) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.poll(ctx);
        if !view.loading() {
            return;
        }
        assert!(Instant::now() < deadline, "catalog jobs did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Run window frames for up to `limit`, stopping once `done` holds.
fn run_frames(
    ctx: &egui::Context,
    panel: &mut CatalogPanel,
    limit: Duration,
    mut done: impl FnMut(&CatalogPanel) -> bool,
) -> bool {
    let i18n = I18n::from_language(Language::EnUs);
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 800.0),
            )),
            ..Default::default()
        };
        let mut chosen = None;
        let _ = ctx.run(input, |ctx| {
            chosen = panel.show(ctx, DecodeOptions::default(), i18n);
        });
        assert_eq!(chosen, None, "no row was clicked");
        if done(panel) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn titles(view: &CatalogView) -> Vec<&str> {
    view.items.iter().map(|item| item.title.as_str()).collect()
}

#[test]
fn the_catalog_view_loads_pages_filters_and_thumbnails_through_the_runtime() {
    let (root, stats) = install_runtime();
    let ctx = egui::Context::default();
    let entry = runtime::current().unwrap().catalogs().remove(0);
    assert!(entry.content_warning);
    let mut view = CatalogView::new(entry);

    view.start_describe(&ctx);
    settle(&ctx, &mut view);
    assert_eq!(view.filters.get("order").map(String::as_str), Some("name"));
    assert_eq!(titles(&view), ["red", "green"]);
    assert_eq!(view.next_cursor, Some(json!(2)));

    view.start_list(&ctx, true);
    settle(&ctx, &mut view);
    assert_eq!(titles(&view), NAMES);
    assert_eq!(view.next_cursor, None);

    view.filters.insert("order".into(), "reverse".into());
    view.start_list(&ctx, false);
    settle(&ctx, &mut view);
    assert_eq!(titles(&view), ["gray", "blue"]);

    assert_eq!(
        view.book_path(&view.items[0]),
        RemoteBookLocation {
            plugin_id: "synth".into(),
            source_id: "web".into(),
            locator: "gray".into(),
        }
        .to_path()
    );

    // Hidden thumbnails are never requested.
    let mut thumbnails = ThumbnailCache::default();
    let i18n = I18n::from_language(Language::EnUs);
    let item = view.items[0].clone();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(76.0, 100.0));
            paint_thumbnail(
                ui,
                ctx,
                rect,
                "synth",
                &item,
                &mut thumbnails,
                false,
                DecodeOptions::default(),
                i18n,
            );
        });
    });
    std::thread::sleep(Duration::from_millis(50));
    assert!(stats
        .received_method(method::CATALOG_READ_THUMBNAIL)
        .is_empty());

    // Shown thumbnails are fetched once, decoded and uploaded.
    let key = ThumbnailKey {
        plugin_id: "synth".into(),
        thumbnail: "thumb:gray".into(),
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        thumbnails.poll(&ctx);
        match thumbnails.get(&ctx, &key, DecodeOptions::default()) {
            Thumbnail::Ready(texture) => {
                assert_eq!(texture.size(), [4, 6]);
                break;
            }
            Thumbnail::Failed => panic!("thumbnail failed"),
            Thumbnail::Loading => {}
        }
        assert!(Instant::now() < deadline, "thumbnail did not arrive");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        stats.received_method(method::CATALOG_READ_THUMBNAIL).len(),
        1
    );

    // The whole window renders headlessly and keeps content-warning
    // thumbnails unrequested until the user shows them.
    let mut panel = CatalogPanel::default();
    panel.open(&ctx, runtime::current().unwrap().catalogs());
    let thumbnail_requests = || stats.received_method(method::CATALOG_READ_THUMBNAIL).len();
    let before = thumbnail_requests();
    // Pages hold two items; the last row is visible, so the window keeps
    // loading until the catalog ends.
    let loaded = run_frames(&ctx, &mut panel, Duration::from_secs(5), |panel| {
        panel.view.as_ref().is_some_and(|view| {
            !view.loading() && view.items.len() == NAMES.len() && view.next_cursor.is_none()
        })
    });
    assert!(loaded, "the window did not load every page");
    run_frames(&ctx, &mut panel, Duration::from_millis(300), |_| false);
    assert_eq!(thumbnail_requests(), before);
    assert!(panel.open);

    panel.revealed.insert("synth".into());
    let fetched = run_frames(&ctx, &mut panel, Duration::from_secs(5), |_| {
        thumbnail_requests() > before
    });
    assert!(fetched, "shown thumbnails were not requested");

    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}
