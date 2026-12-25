use super::fake::{serve, FakeIo, FakeLauncher, FakeStats};
use crate::plugin::catalog::{
    self, Badge, CatalogItem, CatalogQuery, FilterStyle, ItemsView, Rgb, SectionKind, MAX_BADGES,
    MAX_BUTTONS, MAX_COLUMNS, MAX_ITEMS_PER_PAGE,
};
use crate::plugin::host::{HostConfig, PluginError, PluginHost};
use crate::plugin::protocol::{method, InitializeParams, METHOD_NOT_FOUND};
use crate::source::plugin::adjacent_locator;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub(crate) fn fake_host(
    behavior: impl Fn(FakeIo) + Send + Sync + 'static,
) -> (Arc<PluginHost>, FakeStats) {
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

/// Answers each method with the matching fixed result.
fn answering(results: Vec<(&'static str, Value)>) -> impl Fn(FakeIo) + Send + Sync + 'static {
    move |io| {
        let results = results.clone();
        serve(io, move |io, message| {
            let Some(method) = message["method"].as_str() else {
                return;
            };
            match results.iter().find(|(name, _)| *name == method) {
                Some((_, result)) if method == "catalog/readThumbnail" => {
                    io.reply_attachment(&message["id"], result.clone(), "image/png", &[9; 8])
                }
                Some((_, result)) => io.reply(&message["id"], result.clone()),
                None if !message["id"].is_null() => {
                    io.reply_error(&message["id"], METHOD_NOT_FOUND, "no", Value::Null)
                }
                None => {}
            }
        })
    }
}

#[test]
fn describe_keeps_valid_filter_groups_and_defaults() {
    let (host, stats) = fake_host(answering(vec![(
        method::CATALOG_DESCRIBE,
        json!({ "filters": [
            { "id": "sort", "label": "Sort", "default": "new",
              "options": [{ "id": "new", "label": "New" }, { "id": "best", "label": "Best" }] },
            { "id": "category", "label": "Category", "default": "missing",
              "options": [{ "id": "all", "label": "All" }, { "id": "all", "label": "Again" }] },
            { "id": "sort", "label": "Repeated", "options": [{ "id": "x", "label": "X" }] },
            { "id": "empty", "label": "Empty", "options": [] }
        ]}),
    )]));
    let description = catalog::describe(&host, "board").unwrap();
    let ids: Vec<_> = description
        .filters
        .iter()
        .map(|group| group.id.as_str())
        .collect();
    assert_eq!(ids, ["sort", "category"]);
    assert_eq!(description.filters[1].options.len(), 1);
    assert_eq!(description.filters[1].default, None);
    assert_eq!(
        description.default_filters(),
        BTreeMap::from([
            ("category".to_owned(), "all".to_owned()),
            ("sort".to_owned(), "new".to_owned()),
        ])
    );
    let request = &stats.received_method(method::CATALOG_DESCRIBE)[0];
    assert_eq!(request["params"], json!({ "catalogId": "board" }));
}

#[test]
fn list_sends_filters_and_cursor_and_drops_items_without_locators() {
    let (host, stats) = fake_host(answering(vec![(
        method::CATALOG_LIST,
        json!({
            "items": [
                { "locator": "a/1", "title": "One", "author": "x", "pageCountHint": 3, "thumbnail": "t1" },
                { "locator": "", "title": "Broken" },
                { "title": "Broken as well" },
                { "locator": "a/3", "title": "Three", "badges": null },
                { "locator": "a/2", "title": "Two" }
            ],
            "nextCursor": { "page": 2 }
        }),
    )]));
    let query = CatalogQuery {
        filters: BTreeMap::from([("sort".to_owned(), "new".to_owned())]),
        search: String::new(),
    };
    let page = catalog::list(&host, "board", &query, Some(&json!("c1"))).unwrap();
    assert_eq!(page.items.len(), 3);
    assert_eq!(
        page.items[0],
        CatalogItem {
            locator: "a/1".into(),
            title: "One".into(),
            author: Some("x".into()),
            page_count_hint: Some(3),
            thumbnail: Some("t1".into()),
            ..CatalogItem::default()
        }
    );
    assert_eq!(page.next_cursor, Some(json!({ "page": 2 })));
    let request = &stats.received_method(method::CATALOG_LIST)[0];
    assert_eq!(
        request["params"],
        json!({ "catalogId": "board", "filters": { "sort": "new" }, "cursor": "c1" })
    );
}

/// The messages in PLUGINS.md, which authors copy.
#[test]
fn the_published_catalog_messages_match_this_build() {
    let contract = include_str!("../../../../../PLUGINS.md").replace("\r\n", "\n");
    let example = |heading: &str| -> Value {
        let section = contract.split(heading).nth(1).expect(heading);
        let block = section.split("```json\n").nth(1).expect("an example");
        serde_json::from_str(block.split("```").next().unwrap()).expect(heading)
    };
    let (host, stats) = fake_host(answering(vec![
        (
            method::CATALOG_DESCRIBE,
            example("**`catalog/describe` result**"),
        ),
        (method::CATALOG_LIST, example("**`catalog/list` result**")),
        (method::CATALOG_READ_THUMBNAIL, json!({})),
    ]));

    let description = catalog::describe(&host, "all").unwrap();
    let search = description.search.as_ref().unwrap();
    assert_eq!(search.placeholder.as_deref(), Some("Title or author"));
    let styles: Vec<FilterStyle> = description
        .filters
        .iter()
        .map(|group| group.style)
        .collect();
    assert_eq!(styles, [FilterStyle::Tabs, FilterStyle::Usual]);

    let query = CatalogQuery {
        filters: description.default_filters(),
        search: "cat".into(),
    };
    let page = catalog::list(&host, "all", &query, None).unwrap();
    let item = &page.items[0];
    assert!(item.subtitle.is_some() && item.author.is_some() && item.time.is_some());
    assert!(item.page_count_hint.is_some() && page.next_cursor.is_some());
    let highlights: Vec<bool> = item.badges.iter().map(|badge| badge.highlight).collect();
    assert_eq!(highlights, [true, false]);
    catalog::read_thumbnail(&host, item.thumbnail.as_deref().unwrap()).unwrap();

    for (method, heading) in [
        (
            method::CATALOG_DESCRIBE,
            "**`catalog/describe` parameters**",
        ),
        (method::CATALOG_LIST, "**`catalog/list` parameters**"),
        (
            method::CATALOG_READ_THUMBNAIL,
            "**`catalog/readThumbnail` parameters**",
        ),
    ] {
        let sent = &stats.received_method(method)[0]["params"];
        assert_eq!(*sent, example(heading), "{method}");
    }
}

/// The part of PLUGINS.md about a plugin's own look.
#[test]
fn the_published_look_sections_and_buttons_match_this_build() {
    let contract = include_str!("../../../../../PLUGINS.md").replace("\r\n", "\n");
    let example = |heading: &str| -> Value {
        let section = contract.split(heading).nth(1).expect(heading);
        let block = section.split("```json\n").nth(1).expect("an example");
        serde_json::from_str(block.split("```").next().unwrap()).expect(heading)
    };
    let (host, stats) = fake_host(answering(vec![
        (
            method::CATALOG_DESCRIBE,
            example("**`catalog/describe` result with a look**"),
        ),
        (
            method::CATALOG_LIST,
            example("**`catalog/list` result with sections**"),
        ),
        (
            method::CATALOG_RUN_BUTTON,
            example("**`catalog/runButton` result**"),
        ),
    ]));

    let description = catalog::describe(&host, "all").unwrap();
    assert!(description.color.is_some());
    assert_eq!(description.view, ItemsView::Board);
    assert_eq!(description.columns[0].id, "votes");
    assert_eq!(description.buttons[0].id, "like");

    let page = catalog::list(&host, "all", &CatalogQuery::default(), None).unwrap();
    let kinds: Vec<_> = page.sections.iter().map(|section| section.kind).collect();
    assert_eq!(
        kinds,
        [
            SectionKind::Banner,
            SectionKind::Continue,
            SectionKind::Ranking
        ]
    );
    let banner = &page.sections[0].items[0];
    assert!(banner.picture.is_some() && banner.description.is_some());
    assert!(!page.items_title.is_empty() && !page.sections[2].more.is_empty());

    let done = catalog::run_button(&host, "all", "like", "books/1024").unwrap();
    assert!(done.message.is_some());
    let sent = &stats.received_method(method::CATALOG_RUN_BUTTON)[0]["params"];
    assert_eq!(*sent, example("**`catalog/runButton` parameters**"));
}

#[test]
fn null_stands_for_an_empty_list_of_filters() {
    let (host, _) = fake_host(answering(vec![(
        method::CATALOG_DESCRIBE,
        json!({ "filters": null, "search": null }),
    )]));
    let description = catalog::describe(&host, "board").unwrap();
    assert!(description.filters.is_empty() && description.search.is_none());
}

#[test]
fn a_later_style_and_a_second_row_of_tabs_are_shown_the_usual_way() {
    let group = |id: &str, style: &str| json!({ "id": id, "label": id, "style": style, "options": [{ "id": "a", "label": "A" }] });
    let (host, _) = fake_host(answering(vec![(
        method::CATALOG_DESCRIBE,
        json!({ "filters": [group("one", "wheel"), group("two", "tabs"), group("three", "tabs")] }),
    )]));
    let description = catalog::describe(&host, "board").unwrap();
    let styles: Vec<FilterStyle> = description
        .filters
        .iter()
        .map(|group| group.style)
        .collect();
    assert_eq!(
        styles,
        [FilterStyle::Usual, FilterStyle::Tabs, FilterStyle::Usual]
    );
    assert_eq!(description.search, None);
}

#[test]
fn blank_badges_are_dropped_and_the_rest_are_capped() {
    let badges = json!([" ", "New", { "label": " Hot ", "highlight": true }, "a", "b", "c"]);
    let (host, _) = fake_host(answering(vec![(
        method::CATALOG_LIST,
        json!({ "items": [{ "locator": "a/1", "title": "One", "badges": badges }] }),
    )]));
    let page = catalog::list(&host, "board", &CatalogQuery::default(), None).unwrap();
    let badge = |label: &str, highlight| Badge {
        label: label.to_owned(),
        highlight,
    };
    assert_eq!(page.items[0].badges.len(), MAX_BADGES);
    assert_eq!(
        page.items[0].badges[..2],
        [badge("New", false), badge("Hot", true)]
    );
}

#[test]
fn a_plugin_chooses_a_colour_a_view_columns_and_buttons() {
    let entries = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|index| json!({ "id": format!("e{index}"), "label": "x" }))
            .collect()
    };
    let mut buttons = vec![
        json!({ "id": "like", "label": "Recommend" }),
        json!({ "id": "like", "label": "Again" }),
        json!({ "id": "blank", "label": " " }),
    ];
    buttons.extend(entries(9));
    let (host, _) = fake_host(answering(vec![(
        method::CATALOG_DESCRIBE,
        json!({ "color": "#40bea0", "view": "board", "columns": entries(9), "buttons": buttons }),
    )]));
    let description = catalog::describe(&host, "board").unwrap();
    assert_eq!(description.color, Some(Rgb(0x40, 0xbe, 0xa0)));
    assert_eq!(description.view, ItemsView::Board);
    assert_eq!(description.columns.len(), MAX_COLUMNS);
    assert_eq!(description.buttons.len(), MAX_BUTTONS);
    let labels: Vec<_> = description.buttons.iter().map(|it| &it.label).collect();
    assert_eq!(labels, ["Recommend", "x", "x", "x"]);
}

#[test]
fn a_look_that_cannot_be_read_falls_back_to_the_usual_one() {
    for (color, view) in [
        (json!("green"), json!("carousel")),
        (json!("#12345"), Value::Null),
        (json!("#가나"), json!("covers")),
        (json!(12), json!("covers")),
        (Value::Null, json!("covers")),
    ] {
        let (host, _) = fake_host(answering(vec![(
            method::CATALOG_DESCRIBE,
            json!({ "color": color, "view": view, "columns": null, "buttons": null }),
        )]));
        let description = catalog::describe(&host, "board").unwrap();
        assert_eq!(description.color, None, "{color}");
        assert_eq!(description.view, ItemsView::Covers, "{view}");
    }
}

#[test]
fn sections_stand_above_the_first_page_and_unknown_ones_are_skipped() {
    let item = |locator: &str| json!({ "locator": locator, "title": locator });
    let result = json!({
        "sections": [
            { "type": "banner", "items": [item("a/1"), item("a/2")] },
            { "type": "continue", "title": " Go on ", "items": [item("a/3")] },
            { "type": "continue" },
            { "type": "hologram", "items": "something else" },
            { "type": "ranking", "title": "Popular", "items": [item(""), item("a/4")],
              "more": { "sort": "popular" } },
            { "type": "row", "title": "Empty", "items": [] }
        ],
        "itemsTitle": "New",
        "items": [item("a/5")]
    });
    let (host, _) = fake_host(answering(vec![(method::CATALOG_LIST, result)]));
    let page = catalog::list(&host, "board", &CatalogQuery::default(), None).unwrap();
    let kinds: Vec<_> = page
        .sections
        .iter()
        .map(|section| (section.kind, section.items.len()))
        .collect();
    assert_eq!(
        kinds,
        [
            (SectionKind::Banner, 1),
            (SectionKind::Continue, 0),
            (SectionKind::Ranking, 1)
        ]
    );
    assert_eq!(page.sections[1].title, "Go on");
    assert_eq!(page.sections[2].more["sort"], "popular");
    assert_eq!((page.items_title.as_str(), page.items.len()), ("New", 1));

    let next = catalog::list(&host, "board", &CatalogQuery::default(), Some(&json!(2))).unwrap();
    assert!(next.sections.is_empty());
}

#[test]
fn a_broken_section_of_a_known_kind_is_reported() {
    let (host, _) = fake_host(answering(vec![(
        method::CATALOG_LIST,
        json!({ "sections": [{ "type": "row", "items": [{ "locator": "a/1" }] }], "items": [] }),
    )]));
    let error = catalog::list(&host, "board", &CatalogQuery::default(), None).unwrap_err();
    assert!(error.to_string().contains("section"), "{error}");
}

#[test]
fn a_button_is_told_which_item_and_may_ask_for_a_refresh() {
    let (host, stats) = fake_host(answering(vec![(
        method::CATALOG_RUN_BUTTON,
        json!({ "message": "Recommended", "refresh": true }),
    )]));
    let done = catalog::run_button(&host, "board", "like", "a/1").unwrap();
    assert_eq!(done.message.as_deref(), Some("Recommended"));
    assert!(done.refresh);
    let request = &stats.received_method(method::CATALOG_RUN_BUTTON)[0];
    assert_eq!(
        request["params"],
        json!({ "catalogId": "board", "buttonId": "like", "locator": "a/1" })
    );
}

#[test]
fn a_null_cursor_ends_the_catalog_and_pages_are_capped() {
    let items: Vec<Value> = (0..MAX_ITEMS_PER_PAGE + 10)
        .map(|index| json!({ "locator": format!("a/{index}"), "title": "t" }))
        .collect();
    let (host, _) = fake_host(answering(vec![(
        method::CATALOG_LIST,
        json!({ "items": items, "nextCursor": null }),
    )]));
    let page = catalog::list(&host, "board", &CatalogQuery::default(), None).unwrap();
    assert_eq!(page.items.len(), MAX_ITEMS_PER_PAGE);
    assert_eq!(page.next_cursor, None);
}

#[test]
fn a_misshapen_result_is_an_invalid_result_and_keeps_the_plugin() {
    let (host, stats) = fake_host(answering(vec![(
        method::CATALOG_LIST,
        json!({ "items": "not a list" }),
    )]));
    let error = catalog::list(&host, "board", &CatalogQuery::default(), None).unwrap_err();
    assert!(matches!(error, PluginError::InvalidResult(_)), "{error:?}");
    assert!(catalog::list(&host, "board", &CatalogQuery::default(), None).is_err());
    assert_eq!(stats.launches(), 1);
}

#[test]
fn thumbnails_arrive_as_attachments() {
    let (host, stats) = fake_host(answering(vec![(method::CATALOG_READ_THUMBNAIL, json!({}))]));
    let thumbnail = catalog::read_thumbnail(&host, "t1").unwrap();
    assert_eq!(thumbnail.bytes, vec![9; 8]);
    let request = &stats.received_method(method::CATALOG_READ_THUMBNAIL)[0];
    assert_eq!(request["params"], json!({ "ref": "t1" }));
}

#[test]
fn adjacent_returns_the_neighbouring_locator_or_none() {
    let (host, stats) = fake_host(|io| {
        serve(io, |io, message| {
            let locator = message["params"]["locator"].as_str().unwrap_or_default();
            let direction = message["params"]["direction"].as_i64().unwrap_or_default();
            let next = match (locator, direction) {
                ("a/2", 1) => json!({ "locator": "a/3" }),
                ("a/2", -1) => json!({ "locator": "a/1" }),
                ("a/1", -1) => json!({ "locator": null }),
                _ => json!({ "locator": locator }),
            };
            io.reply(&message["id"], next);
        })
    });
    assert_eq!(
        adjacent_locator(&host, "post", "a/2", 1).as_deref(),
        Some("a/3")
    );
    assert_eq!(
        adjacent_locator(&host, "post", "a/2", -5).as_deref(),
        Some("a/1")
    );
    assert_eq!(adjacent_locator(&host, "post", "a/1", -1), None);
    // A plugin that answers with the same locator has no neighbour.
    assert_eq!(adjacent_locator(&host, "post", "a/9", 1), None);
    let request = &stats.received_method(method::SOURCE_ADJACENT)[0];
    assert_eq!(
        request["params"],
        json!({ "sourceId": "post", "locator": "a/2", "direction": 1 })
    );
}

#[test]
fn a_plugin_without_adjacent_has_no_neighbours() {
    let (host, _) = fake_host(answering(Vec::new()));
    assert_eq!(adjacent_locator(&host, "post", "a/2", 1), None);
}
