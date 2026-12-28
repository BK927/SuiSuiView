//! Drives the catalog view and thumbnail cache against a fake plugin served
//! through the process-wide runtime. One test owns the global runtime.

mod look;

use super::browse::{Keys, Look, Outcome};
use super::cells::picture_of;
use super::thumbnails::{Thumbnail, ThumbnailCache, ThumbnailKey, COVER_EDGE};
use super::{CatalogPanel, CatalogView, Progress};
use crate::app::overview::grid::GridStep;
use crate::app::test_plugin_fake::fake;
use crate::app::test_screen::Screen;
use crate::core::i18n::{I18n, Language};
use crate::core::plugin::host::{HostConfig, PluginHost, PluginStatus};
use crate::core::plugin::locator::RemoteBookLocation;
use crate::core::plugin::protocol::{method, InitializeParams};
use crate::core::plugin::registry::PluginRegistry;
use crate::core::plugin::runtime::{self, PluginRuntime};
use crate::core::worker::DecodeOptions;
use fake::{serve, FakeIo, FakeLauncher, FakeStats};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn fake_host(behavior: impl Fn(FakeIo) + Send + Sync + 'static) -> (Arc<PluginHost>, FakeStats) {
    let (launcher, stats) = FakeLauncher::new(behavior);
    let params = InitializeParams::new("en-US", vec!["image/png".into()], serde_json::Map::new());
    let config = HostConfig {
        restart_backoff: Duration::ZERO,
        ..HostConfig::default()
    };
    (
        Arc::new(PluginHost::new(Box::new(launcher), params, config)),
        stats,
    )
}

fn temp_test_dir(prefix: &str) -> std::path::PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "suisuiview-plugin-{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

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

/// The catalog tests swap the process-wide runtime, so they run one at a time.
static RUNTIME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(in crate::app) fn runtime_lock() -> std::sync::MutexGuard<'static, ()> {
    RUNTIME_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A catalog whose every page is empty but claims a next page.
fn endless_empty_catalog(io: FakeIo) {
    serve(io, |io, message| {
        let id = &message["id"];
        match message["method"].as_str() {
            Some(method::CATALOG_DESCRIBE) => io.reply(id, json!({ "filters": [] })),
            Some(method::CATALOG_LIST) => {
                let page = message["params"]["cursor"].as_u64().unwrap_or(1);
                io.reply(id, json!({ "items": [], "nextCursor": page + 1 }));
            }
            _ => {}
        }
    })
}

pub(in crate::app) fn install_runtime() -> (std::path::PathBuf, FakeStats) {
    install_runtime_with(catalog_plugin(png_bytes()))
}

fn install_runtime_with(
    behavior: impl Fn(FakeIo) + Send + Sync + 'static,
) -> (std::path::PathBuf, FakeStats) {
    let root = temp_test_dir("catalog-panel");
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
    let (host, stats) = fake_host(behavior);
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

/// The list draws icons, so it needs the app's fonts.
fn context_with_fonts() -> egui::Context {
    let ctx = egui::Context::default();
    crate::app::platform::install_app_fonts(&ctx);
    ctx
}

/// One frame of the list. Returns what it asked for and every text it drew.
fn frame(ctx: &egui::Context, panel: &mut CatalogPanel, keys: Keys) -> (Option<Outcome>, String) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1000.0, 800.0),
        )),
        ..Default::default()
    };
    let look = Look {
        i18n: I18n::from_language(Language::EnUs),
        decode: DecodeOptions::default(),
        as_list: false,
    };
    let mut outcome = None;
    let output = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| outcome = panel.show(ui, ctx, look, keys));
    });
    let mut texts = String::new();
    for clipped in &output.shapes {
        if let egui::Shape::Text(text) = &clipped.shape {
            texts.push_str(text.galley.text());
            texts.push('\n');
        }
    }
    (outcome, texts)
}

/// Run frames for up to `limit`, stopping once `done` holds.
fn run_frames(
    ctx: &egui::Context,
    panel: &mut CatalogPanel,
    limit: Duration,
    mut done: impl FnMut(&CatalogPanel) -> bool,
) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        let (outcome, _) = frame(ctx, panel, Keys::default());
        assert_eq!(outcome, None, "nothing was clicked");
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
fn empty_pages_stop_automatic_loading() {
    let _runtime = runtime_lock();
    let (root, stats) = install_runtime_with(endless_empty_catalog);
    let ctx = context_with_fonts();
    let mut panel = CatalogPanel::default();
    panel.open(&ctx, runtime::current().unwrap().catalogs(), None);
    let stopped = run_frames(&ctx, &mut panel, Duration::from_secs(5), |panel| {
        panel
            .view
            .as_ref()
            .is_some_and(|view| !view.loading() && view.empty_pages >= super::MAX_EMPTY_AUTO_PAGES)
    });
    assert!(stopped, "automatic loading never stopped");
    run_frames(&ctx, &mut panel, Duration::from_millis(300), |_| false);
    assert_eq!(
        stats.received_method(method::CATALOG_LIST).len(),
        super::MAX_EMPTY_AUTO_PAGES as usize
    );
    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

/// Always another page of fifteen books: more than one screen of `frame`, less
/// than two.
fn endless_shelf(io: FakeIo) {
    serve(io, |io, message| {
        let id = &message["id"];
        match message["method"].as_str() {
            Some(method::CATALOG_DESCRIBE) => io.reply(id, json!({ "filters": [] })),
            Some(method::CATALOG_LIST) => {
                let first = message["params"]["cursor"].as_u64().unwrap_or(0);
                let items: Vec<Value> = (first..first + 15)
                    .map(|book| json!({ "locator": book.to_string(), "title": format!("Book {book}") }))
                    .collect();
                io.reply(id, json!({ "items": items, "nextCursor": first + 15 }));
            }
            _ => {}
        }
    })
}

#[test]
fn the_next_page_is_loaded_one_screen_ahead() {
    let _runtime = runtime_lock();
    let (root, stats) = install_runtime_with(endless_shelf);
    let ctx = context_with_fonts();
    let mut panel = CatalogPanel::default();
    panel.open(&ctx, runtime::current().unwrap().catalogs(), None);
    let ahead = run_frames(&ctx, &mut panel, Duration::from_secs(5), |panel| {
        let view = panel.view.as_ref();
        view.is_some_and(|view| !view.loading() && view.items.len() == 30)
    });
    assert!(ahead, "the next page waited for the end of the first one");
    run_frames(&ctx, &mut panel, Duration::from_millis(300), |_| false);
    assert_eq!(
        stats.received_method(method::CATALOG_LIST).len(),
        2,
        "nobody is near the end of the second page"
    );
    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

/// The first answer can take a minute, and nobody waits for it any more.
#[test]
fn another_choice_does_not_wait_for_the_list_of_the_one_before() {
    let _runtime = runtime_lock();
    let (root, _stats) = install_runtime();
    let ctx = egui::Context::default();
    let mut view = CatalogView::new(runtime::current().unwrap().catalogs().remove(0));
    view.start_describe(&ctx);
    settle(&ctx, &mut view);
    let (release, held) = crossbeam_channel::bounded::<()>(0);
    view.list.request(&ctx, move || {
        let _ = held.recv();
        Err("the old answer".to_owned())
    });

    view.query.filters.insert("order".into(), "reverse".into());
    view.start_list(&ctx, false);
    settle(&ctx, &mut view);
    assert_eq!(titles(&view), ["gray", "blue"]);
    drop(release);
    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_catalog_view_loads_pages_filters_and_thumbnails_through_the_runtime() {
    let _runtime = runtime_lock();
    let (root, stats) = install_runtime();
    let ctx = context_with_fonts();
    let entry = runtime::current().unwrap().catalogs().remove(0);
    assert!(entry.content_warning);
    let mut view = CatalogView::new(entry);

    view.start_describe(&ctx);
    settle(&ctx, &mut view);
    assert_eq!(
        view.query.filters.get("order").map(String::as_str),
        Some("name")
    );
    assert_eq!(titles(&view), ["red", "green"]);
    assert_eq!(view.next_cursor, Some(json!(2)));

    view.start_list(&ctx, true);
    settle(&ctx, &mut view);
    assert_eq!(titles(&view), NAMES);
    assert_eq!(view.next_cursor, None);

    view.query.filters.insert("order".into(), "reverse".into());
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
    let hidden = picture_of(
        &ctx,
        "synth",
        item.thumbnail.as_deref().map(|it| (it, COVER_EDGE)),
        &mut thumbnails,
        false,
        DecodeOptions::default(),
        i18n,
    );
    assert!(hidden.is_err());
    std::thread::sleep(Duration::from_millis(50));
    assert!(stats
        .received_method(method::CATALOG_READ_THUMBNAIL)
        .is_empty());

    // Shown thumbnails are fetched once, decoded and uploaded.
    let key = ThumbnailKey {
        edge: COVER_EDGE,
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
    panel.open(&ctx, runtime::current().unwrap().catalogs(), None);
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

#[test]
fn a_book_is_picked_with_the_keys_and_the_list_is_kept_for_the_way_back() {
    let _runtime = runtime_lock();
    let (root, stats) = install_runtime();
    let ctx = context_with_fonts();
    let mut panel = CatalogPanel::default();
    panel.open(&ctx, runtime::current().unwrap().catalogs(), None);
    let loaded = run_frames(&ctx, &mut panel, Duration::from_secs(5), |panel| {
        panel.view.as_ref().is_some_and(|view| {
            !view.loading() && view.items.len() == NAMES.len() && view.next_cursor.is_none()
        })
    });
    assert!(loaded);
    let activate = Keys {
        activate: true,
        ..Keys::default()
    };
    let right = Keys {
        step: Some(GridStep::Right),
        ..Keys::default()
    };
    // Enter does nothing until the keys showed which book it means.
    assert_eq!(frame(&ctx, &mut panel, activate).0, None);
    frame(&ctx, &mut panel, right);
    frame(&ctx, &mut panel, right);
    let green = RemoteBookLocation {
        plugin_id: "synth".into(),
        source_id: "web".into(),
        locator: "green".into(),
    }
    .to_path();
    let picked = frame(&ctx, &mut panel, activate).0;
    assert_eq!(picked, Some(Outcome::Open(green.clone())));
    panel.close();

    let lists = || stats.received_method(method::CATALOG_LIST).len();
    let before = lists();
    panel.progress = [(
        green.to_string_lossy().into_owned(),
        Progress::new(11, 36).unwrap(),
    )]
    .into();
    panel.open(&ctx, runtime::current().unwrap().catalogs(), None);
    let (_, texts) = frame(&ctx, &mut panel, Keys::default());
    for shown in ["red", "green", "12 / 36", "Reading"] {
        assert!(texts.contains(shown), "{shown} is missing in {texts}");
    }
    assert_eq!(lists(), before, "coming back asks the plugin for nothing");
    assert_eq!(panel.view.as_ref().unwrap().selection, 1);

    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

/// A shelf that can be searched, with one group of filters as tabs.
fn searchable_shelf(io: FakeIo) {
    serve(io, |io, message| {
        let id = &message["id"];
        let options = |names: [&str; 2]| {
            names.map(|name| json!({ "id": name.to_lowercase(), "label": name }))
        };
        match message["method"].as_str() {
            Some(method::CATALOG_DESCRIBE) => io.reply(
                id,
                json!({
                    "search": { "placeholder": "Title or author" },
                    "filters": [
                        { "id": "kind", "label": "Kind", "options": options(["Comics", "Art"]) },
                        { "id": "sort", "label": "Sort", "style": "tabs", "options": options(["Newest", "Popular"]) },
                    ]
                }),
            ),
            Some(method::CATALOG_LIST) => {
                let query = message["params"]["query"].as_str().unwrap_or_default();
                let items: Vec<Value> = ["Cat", "Dog"]
                    .iter()
                    .filter(|title| title.to_lowercase().contains(query))
                    .map(|title| json!({ "locator": title, "title": title, "badges": ["Just added"] }))
                    .collect();
                io.reply(id, json!({ "items": items }));
            }
            _ => {}
        }
    })
}

/// Frames until the answers of the plugin are on the screen.
pub(in crate::app) fn wait_for(screen: &mut Screen, done: impl Fn(&Screen) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(screen) {
        assert!(Instant::now() < deadline, "the list did not change");
        std::thread::sleep(Duration::from_millis(5));
        screen.settle();
    }
}

#[test]
fn a_list_is_searched_from_the_keyboard_within_its_tabs() {
    let _runtime = runtime_lock();
    let (root, stats) = install_runtime_with(searchable_shelf);
    let mut screen = Screen::new(&root.join("profile"));
    let ctx = screen.app.egui_ctx.clone();
    screen.app.open_catalog(&ctx);
    wait_for(&mut screen, |screen| screen.shows("Dog"));
    assert!(screen.shows("Title or author") && screen.shows("Just added"));
    // Tabs say for themselves what they are, the other filters do not.
    assert!(screen.shows("Popular") && !screen.shows("Sort"));
    assert!(screen.shows("Comics") && screen.shows("Kind"));
    let asked = || {
        let list = stats.received_method(method::CATALOG_LIST).pop().unwrap();
        list["params"].clone()
    };
    let lists = || stats.received_method(method::CATALOG_LIST).len();
    assert_eq!(asked().get("query"), None);

    // "/" goes to the field without being written into it. Until Enter the
    // plugin is not asked, and the keys belong to the text.
    screen.press(egui::Key::Slash);
    screen.write(" cat ");
    screen.press(egui::Key::ArrowLeft);
    assert_eq!(lists(), 1);
    assert!(!screen.app.catalog.view.as_ref().unwrap().selection_shown);
    screen.press(egui::Key::Enter);
    wait_for(&mut screen, |screen| {
        screen.shows("Cat") && !screen.shows("Dog")
    });
    let filters = json!({ "kind": "comics", "sort": "newest" });
    assert_eq!(
        asked(),
        json!({ "catalogId": "colors", "filters": filters, "query": "cat", "cursor": null })
    );
    assert!(screen.app.catalog_open(), "Enter searched, nothing else");

    // A tab keeps the search.
    screen.click("Popular");
    wait_for(&mut screen, |screen| screen.shows("Cat"));
    let both = asked();
    assert_eq!(
        (&both["query"], &both["filters"]["sort"]),
        (&json!("cat"), &json!("popular"))
    );

    // Now the arrows choose a book again.
    screen.press(egui::Key::ArrowRight);
    assert!(screen.app.catalog.view.as_ref().unwrap().selection_shown);

    // A new search replaces the text of the one before.
    screen.press(egui::Key::Slash);
    screen.write("zzz");
    screen.press(egui::Key::Enter);
    wait_for(&mut screen, |screen| screen.shows("Nothing found for"));
    assert_eq!(asked()["query"], json!("zzz"));

    // Escape leaves the field first, the list only after that.
    screen.press(egui::Key::Slash);
    screen.press(egui::Key::Escape);
    assert!(screen.app.catalog_open());
    screen.click("Clear search");
    wait_for(&mut screen, |screen| screen.shows("Dog"));
    assert_eq!(asked().get("query"), None);
    screen.press(egui::Key::Escape);
    assert!(!screen.app.catalog_open());

    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

/// Two pages of two books. Asking what can be chosen fails once `offline`.
fn shelf_that_goes_offline(offline: Arc<AtomicBool>) -> impl Fn(FakeIo) + Send + Sync + 'static {
    move |io| {
        let offline = Arc::clone(&offline);
        serve(io, move |io, message| {
            let id = &message["id"];
            match message["method"].as_str() {
                Some(method::CATALOG_DESCRIBE) if offline.load(Ordering::SeqCst) => {
                    io.reply_error(id, -32000, "offline", Value::Null)
                }
                Some(method::CATALOG_DESCRIBE) => io.reply(id, json!({ "search": {} })),
                Some(method::CATALOG_LIST) => {
                    let start = message["params"]["cursor"].as_u64().unwrap_or(0) as usize;
                    let items: Vec<Value> = NAMES[start..start + 2]
                        .iter()
                        .map(|name| json!({ "locator": name, "title": name }))
                        .collect();
                    let next = if start == 0 { json!(2) } else { Value::Null };
                    io.reply(id, json!({ "items": items, "nextCursor": next }));
                }
                _ => {}
            }
        })
    }
}

#[test]
fn retry_after_a_failed_refresh_asks_again_instead_of_repeating_books() {
    let _runtime = runtime_lock();
    let offline = Arc::new(AtomicBool::new(false));
    let (root, _stats) = install_runtime_with(shelf_that_goes_offline(Arc::clone(&offline)));
    let ctx = context_with_fonts();
    let mut view = CatalogView::new(runtime::current().unwrap().catalogs().remove(0));
    view.start_describe(&ctx);
    settle(&ctx, &mut view);
    view.start_list(&ctx, true);
    settle(&ctx, &mut view);
    assert_eq!(titles(&view), NAMES);

    offline.store(true, Ordering::SeqCst);
    view.start_describe(&ctx);
    settle(&ctx, &mut view);
    assert!(view.error.is_some());
    offline.store(false, Ordering::SeqCst);
    view.retry(&ctx);
    settle(&ctx, &mut view);
    assert_eq!(view.error, None);
    assert_eq!(titles(&view), NAMES[..2]);

    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

/// The list covers the viewer, so nothing may happen unseen behind it.
#[test]
fn the_book_behind_a_list_is_shown_or_left_alone() {
    let _runtime = runtime_lock();
    let root = install_lists(&[("Alpha", &["Fresh"])]);
    let book = root.join("book");
    std::fs::create_dir(&book).unwrap();
    for page in ["1.png", "2.png"] {
        std::fs::write(book.join(page), png_bytes()).unwrap();
    }
    let mut screen = Screen::new(&root.join("profile"));
    let ctx = screen.app.egui_ctx.clone();
    screen.app.open_path(book.clone());
    wait_for(&mut screen, |screen| screen.app.session.source.is_some());
    let delete = |screen: &mut Screen| {
        screen.press(egui::Key::Delete);
        screen.app.session.pending_delete_dialog.take().is_some()
    };
    assert!(delete(&mut screen), "without a list the shortcut works");

    // A window over the list must not pass keys to the hidden book.
    screen.app.open_catalog(&ctx);
    screen.app.settings_open = true;
    screen.settle();
    assert!(!delete(&mut screen));
    screen.app.settings_open = false;
    assert!(!delete(&mut screen));
    assert!(screen.app.catalog_open());

    // Its header is under the toolbar, which therefore stays above it.
    screen.app.settings.top_bar_pinned = false;
    assert!(screen.app.top_bar_takes_space());

    // Whatever shows a book or its pages leaves the list.
    screen.app.toggle_overview();
    assert!(!screen.app.catalog_open() && screen.app.session.overview.is_open());
    screen.app.open_catalog(&ctx);
    assert!(!screen.app.session.overview.is_open());
    screen.app.open_path(book);
    assert!(!screen.app.catalog_open());
    assert!(!screen.app.top_bar_takes_space());

    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_chosen_list_starts_only_its_own_plugin() {
    let _runtime = runtime_lock();
    let root = install_lists(&[("Alpha", &["Fresh"]), ("Beta", &["Shelf"])]);
    let runtime = runtime::current().unwrap();
    let mut entries = runtime.catalogs();
    let ctx = context_with_fonts();
    let mut panel = CatalogPanel::default();
    panel.open(&ctx, entries.clone(), Some(entries[1].clone()));
    settle(&ctx, panel.view.as_mut().unwrap());
    let running = |id: &str| runtime.existing_host(id).unwrap().status() == PluginStatus::Running;
    assert!(running("beta") && !running("alpha"));

    // It is kept while it is offered, and replaced when it is turned off.
    panel.open(&ctx, entries.clone(), None);
    assert_eq!(panel.view.as_ref().unwrap().entry, entries[1]);
    entries.pop();
    panel.open(&ctx, entries.clone(), None);
    assert_eq!(panel.view.as_ref().unwrap().entry, entries[0]);
    panel.open(&ctx, Vec::new(), None);
    assert!(panel.view.is_none());

    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn only_a_plain_enter_opens_the_chosen_book() {
    let press = |ctx: &egui::Context, modifiers| {
        let event = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            // egui finds out itself, from the keys that are down.
            repeat: false,
            modifiers,
        };
        let input = egui::RawInput {
            events: vec![event],
            ..Default::default()
        };
        let mut activate = false;
        let _ = ctx.run(input, |ctx| activate = Keys::read(ctx).activate);
        activate
    };
    let ctx = egui::Context::default();
    assert!(press(&ctx, egui::Modifiers::NONE));
    assert!(!press(&ctx, egui::Modifiers::NONE), "it is still held down");
    let ctx = egui::Context::default();
    assert!(!press(&ctx, egui::Modifiers::ALT), "that is fullscreen");
}

/// Turns on plugins that each offer `lists` under the same names.
fn install_lists(plugins: &[(&str, &[&str])]) -> std::path::PathBuf {
    let root = temp_test_dir("catalog-lists");
    for (name, lists) in plugins {
        let dir = root.join(name.to_lowercase());
        std::fs::create_dir_all(&dir).unwrap();
        let lists: Vec<Value> = lists
            .iter()
            .map(|title| json!({ "id": title.to_lowercase(), "title": title, "source": "web" }))
            .collect();
        let manifest = json!({
            "id": name.to_lowercase(), "name": name, "version": "1", "protocol": "1",
            "command": "plugin.exe",
            "contributes": {
                "sources": [{ "id": "web", "scheme": name.to_lowercase() }],
                "catalogs": lists
            }
        });
        std::fs::write(dir.join("plugin.json"), manifest.to_string()).unwrap();
        std::fs::write(dir.join("plugin.exe"), b"").unwrap();
    }
    let enabled = plugins
        .iter()
        .map(|(name, _)| name.to_lowercase())
        .collect();
    let registry = PluginRegistry::scan(&root);
    let runtime = PluginRuntime::with_registry(Some(registry), enabled, Language::EnUs);
    for (name, _) in plugins {
        runtime.insert_host(
            &name.to_lowercase(),
            fake_host(catalog_plugin(png_bytes())).0,
        );
    }
    runtime::replace(Some(Arc::new(runtime)));
    root
}

#[test]
fn every_list_is_reached_from_the_header() {
    let _runtime = runtime_lock();
    let root = install_lists(&[("Alpha", &["Fresh", "Classics"]), ("Beta", &["Shelf"])]);
    let mut screen = Screen::new(&root.join("profile"));
    let ctx = screen.app.egui_ctx.clone();
    screen.app.open_catalog(&ctx);
    screen.settle();
    let shown = |screen: &Screen| {
        let entry = &screen.app.catalog.view.as_ref().unwrap().entry;
        (entry.plugin_id.clone(), entry.catalog_id.clone())
    };
    let is = |plugin: &str, list: &str| (plugin.to_owned(), list.to_owned());
    assert_eq!(shown(&screen), is("alpha", "fresh"));

    // The lists of one plugin are tabs, those of the others are behind its name.
    screen.click("Classics");
    assert_eq!(shown(&screen), is("alpha", "classics"));
    assert!(!screen.shows("Shelf"));
    screen.click("Alpha");
    screen.click("Beta · Shelf");
    assert_eq!(shown(&screen), is("beta", "shelf"));
    assert!(!screen.shows("Classics"));

    // Tabs that find no room move there as well, except the open one.
    screen.click("Beta");
    screen.click("Alpha · Classics");
    screen.resize(egui::vec2(400.0, 600.0));
    assert!(screen.shows("Classics") && !screen.shows("Fresh"));
    screen.click("Alpha");
    screen.click("Alpha · Fresh");
    assert_eq!(shown(&screen), is("alpha", "fresh"));

    screen.click(&crate::app::ui::icons::LIST.to_string());
    assert!(screen.app.settings.catalog_as_list);

    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_book_counts_as_read_from_its_last_spread() {
    let at = |last_page, total| Progress::new(last_page, total).unwrap();
    assert!(Progress::new(0, 0).is_none());
    assert!(!at(0, 2).finished());
    assert!(at(1, 2).finished());
    assert!(at(34, 36).finished());
    assert!(!at(33, 36).finished());
    assert_eq!(at(17, 36).fraction(), 0.5);
}

/// Each describe offers different categories, as a login would.
fn changing_categories() -> impl Fn(FakeIo) + Send + Sync + 'static {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    move |io| {
        let calls = Arc::clone(&calls);
        serve(io, move |io, message| {
            let id = &message["id"];
            match message["method"].as_str() {
                Some(method::CATALOG_DESCRIBE) => {
                    let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let categories: &[&str] = match call {
                        0 => &["all", "general"],
                        1 => &["all", "general", "members"],
                        _ => &["all", "members"],
                    };
                    let options: Vec<Value> = categories
                        .iter()
                        .map(|id| json!({ "id": id, "label": id }))
                        .collect();
                    io.reply(
                        id,
                        json!({ "filters": [{ "id": "category", "label": "Category", "default": "all", "options": options }] }),
                    );
                }
                Some(method::CATALOG_LIST) => {
                    io.reply(id, json!({ "items": [], "nextCursor": null }))
                }
                _ => {}
            }
        })
    }
}

#[test]
fn refresh_rereads_the_filters_and_keeps_choices_that_remain() {
    let _runtime = runtime_lock();
    let (root, stats) = install_runtime_with(changing_categories());
    let ctx = egui::Context::default();
    let entry = runtime::current().unwrap().catalogs().remove(0);
    let mut view = CatalogView::new(entry);
    view.start_describe(&ctx);
    settle(&ctx, &mut view);
    view.query
        .filters
        .insert("category".into(), "general".into());

    // Refresh: a new category appears and the current choice stays.
    view.start_describe(&ctx);
    settle(&ctx, &mut view);
    let options: Vec<&str> = view.description.as_ref().unwrap().filters[0]
        .options
        .iter()
        .map(|option| option.id.as_str())
        .collect();
    assert_eq!(options, ["all", "general", "members"]);
    assert_eq!(view.query.filters["category"], "general");
    let last_list = stats.received_method(method::CATALOG_LIST).pop().unwrap();
    assert_eq!(last_list["params"]["filters"]["category"], "general");

    // A choice that is no longer offered falls back to the default.
    view.start_describe(&ctx);
    settle(&ctx, &mut view);
    assert_eq!(view.query.filters["category"], "all");

    runtime::replace(None);
    let _ = std::fs::remove_dir_all(&root);
}
