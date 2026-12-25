use super::fake::{serve, FakeIo, FakeLauncher, FakeStats};
use crate::plugin::catalog::{
    self, Badge, CatalogItem, CatalogQuery, FilterStyle, MAX_BADGES, MAX_ITEMS_PER_PAGE,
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
            subtitle: None,
            author: Some("x".into()),
            time: None,
            page_count_hint: Some(3),
            thumbnail: Some("t1".into()),
            badges: Vec::new(),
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
