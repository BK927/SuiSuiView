//! Lists that a plugin gave a look of its own, used on the whole screen.

use super::*;
use crate::core::state::{BookRecordInput, FitMode, ReadingDirection};

fn answers(describe: Value, list: fn(&Value) -> Value) -> impl Fn(&mut FakeIo, Value) {
    move |io, message| {
        let id = &message["id"];
        match message["method"].as_str() {
            Some(method::CATALOG_DESCRIBE) => io.reply(id, describe.clone()),
            Some(method::CATALOG_LIST) => io.reply(id, list(&message["params"])),
            Some(method::CATALOG_RUN_BUTTON) => {
                io.reply(id, json!({ "message": "Thank you", "refresh": true }))
            }
            _ if !id.is_null() => io.reply_error(id, -32601, "not here", Value::Null),
            _ => {}
        }
    }
}

fn list_open(look: Value, list: fn(&Value) -> Value) -> (Screen, std::path::PathBuf, FakeStats) {
    let (root, stats) = install_runtime_with(move |io| {
        let answer = answers(look.clone(), list);
        serve(io, move |io, message| answer(io, message))
    });
    let mut screen = Screen::new(&root.join("profile"));
    let ctx = screen.app.egui_ctx.clone();
    screen.app.open_catalog(&ctx);
    (screen, root, stats)
}

fn done(screen: Screen, root: std::path::PathBuf) {
    drop(screen);
    runtime::replace(None);
    let _ = std::fs::remove_dir_all(root);
}

fn front_page(params: &Value) -> Value {
    let book = |title: &str| json!({ "locator": title, "title": title });
    if params["filters"]["part"] == "popular" {
        return json!({ "items": [book("Winter Train")] });
    }
    json!({
        "sections": [
            { "type": "banner", "items": [{ "locator": "letters", "title": "Letters",
                "description": "An island postman finds a letter." }] },
            { "type": "continue" },
            { "type": "ranking", "title": "This week", "items": [book("Sunflower"), book("Repairs")],
              "more": { "part": "popular" } },
            { "type": "row", "title": "Elsewhere", "items": [book("Teahouse")],
              "more": { "part": "nowhere" } }
        ],
        "itemsTitle": "New books",
        "items": [book("Moonlight")]
    })
}

#[test]
fn a_front_page_leads_to_books_and_to_whole_sections() {
    let _runtime = runtime_lock();
    let look = json!({ "color": "#40BEA0", "filters": [{ "id": "part", "label": "Part",
        "style": "tabs", "options": [{ "id": "home", "label": "Home" }, { "id": "popular", "label": "Favourites" }] }] });
    let (mut screen, root, stats) = list_open(look, front_page);
    screen.resize(egui::vec2(1400.0, 1600.0));
    wait_for(&mut screen, |screen| screen.shows("Moonlight"));
    for text in [
        "island postman",
        "This week",
        "Repairs",
        "Teahouse",
        "New books",
    ] {
        assert!(screen.shows(text), "{text}");
    }
    // Nothing was begun yet, so there is nothing to continue.
    assert!(!screen.shows("Continue reading"));

    screen.click("Read");
    assert!(!screen.app.catalog_open(), "the banner opens its book");

    let path = RemoteBookLocation {
        plugin_id: "synth".into(),
        source_id: "web".into(),
        locator: "cat".into(),
    }
    .to_path();
    screen
        .app
        .store
        .upsert_book_record(BookRecordInput {
            book_id: "cat",
            title: "The Cat's Bookshop",
            last_page: 11,
            last_page_name: None,
            total_pages: 23,
            path: &path,
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    let ctx = screen.app.egui_ctx.clone();
    screen.app.open_catalog(&ctx);
    screen.settle();
    assert!(screen.shows("Continue reading") && screen.shows("Cat's Bookshop"));
    assert!(screen.shows("12 / 23"));

    // Only the ranking names a filter that exists.
    screen.click("Show all");
    wait_for(&mut screen, |screen| screen.shows("Winter Train"));
    assert!(
        !screen.shows("This week"),
        "the sections belong to the home tab"
    );
    let asked = stats.received_method(method::CATALOG_LIST).pop().unwrap();
    assert_eq!(asked["params"]["filters"]["part"], "popular");
    assert!(
        !stats
            .received()
            .iter()
            .any(|sent| sent.to_string().contains("\"cat\"")),
        "the plugin does not learn what the user reads"
    );
    done(screen, root);
}

fn posts(_: &Value) -> Value {
    let post = |title: &str, votes: &str| {
        json!({ "locator": title.to_lowercase(), "title": title, "author": "Kim", "time": "now",
            "description": format!("About {title}"), "tags": ["Night sky"], "comments": 7,
            "category": { "label": "Story", "color": "#40BEA0" }, "values": { "votes": votes } })
    };
    json!({ "items": [post("Alpha", "148"), post("Bravo", "312")] })
}

#[test]
fn a_board_shows_the_chosen_post_and_runs_the_plugins_button_on_it() {
    let _runtime = runtime_lock();
    let look = json!({ "view": "board", "columns": [{ "id": "votes", "label": "Votes" }],
        "buttons": [{ "id": "like", "label": "Recommend" }] });
    let (mut screen, root, stats) = list_open(look, posts);
    wait_for(&mut screen, |screen| screen.shows("Bravo"));
    for text in ["Votes", "312", "Story", "About Alpha", "Night sky"] {
        assert!(screen.shows(text), "{text}");
    }

    // The first click only shows the post beside the board.
    screen.click("Bravo");
    assert!(screen.app.catalog_open() && screen.shows("About Bravo"));
    screen.click("Recommend");
    wait_for(&mut screen, |screen| screen.shows("Thank you"));
    let asked = stats.received_method(method::CATALOG_RUN_BUTTON);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["params"]["locator"], "bravo");
    // It asked for the list again, and the same post stays chosen.
    wait_for(&mut screen, |screen| screen.shows("About Bravo"));
    assert_eq!(stats.received_method(method::CATALOG_LIST).len(), 2);

    screen.click("Bravo");
    assert!(!screen.app.catalog_open(), "the second click opens it");

    // Without room beside the board the first click opens.
    let ctx = screen.app.egui_ctx.clone();
    screen.app.open_catalog(&ctx);
    screen.resize(egui::vec2(860.0, 600.0));
    assert!(screen.shows("Alpha") && !screen.shows("About"));
    screen.click("Alpha");
    assert!(!screen.app.catalog_open());
    done(screen, root);
}

fn pictures(_: &Value) -> Value {
    let picture = |title: &str, size: [u32; 2]| json!({ "locator": title, "title": title, "thumbnailSize": size });
    json!({ "items": [picture("Dusk", [1500, 1000]), picture("Harbour", [700, 1000])] })
}

#[test]
fn a_gallery_names_a_picture_once_it_is_chosen() {
    let _runtime = runtime_lock();
    let (mut screen, root, _) = list_open(json!({ "view": "gallery" }), pictures);
    let items = |screen: &Screen| screen.app.catalog.view.as_ref().unwrap().items.len();
    wait_for(&mut screen, |screen| items(screen) == 2);
    screen.press(egui::Key::ArrowRight);
    screen.press(egui::Key::ArrowRight);
    assert!(screen.shows("Harbour"));
    screen.press(egui::Key::Enter);
    assert!(!screen.app.catalog_open());
    done(screen, root);
}
