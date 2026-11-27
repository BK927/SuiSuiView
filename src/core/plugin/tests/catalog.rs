use super::fake::{serve, FakeIo, FakeLauncher, FakeStats};
use crate::core::plugin::catalog::{self, CatalogItem, MAX_ITEMS_PER_PAGE};
use crate::core::plugin::host::{HostConfig, PluginError, PluginHost};
use crate::core::plugin::protocol::{method, InitializeParams, METHOD_NOT_FOUND};
use crate::core::source::plugin::adjacent_locator;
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
                { "locator": "a/2", "title": "Two" }
            ],
            "nextCursor": { "page": 2 }
        }),
    )]));
    let filters = BTreeMap::from([("sort".to_owned(), "new".to_owned())]);
    let page = catalog::list(&host, "board", &filters, Some(&json!("c1"))).unwrap();
    assert_eq!(page.items.len(), 2);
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
        }
    );
    assert_eq!(page.next_cursor, Some(json!({ "page": 2 })));
    let request = &stats.received_method(method::CATALOG_LIST)[0];
    assert_eq!(
        request["params"],
        json!({ "catalogId": "board", "filters": { "sort": "new" }, "cursor": "c1" })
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
    let page = catalog::list(&host, "board", &BTreeMap::new(), None).unwrap();
    assert_eq!(page.items.len(), MAX_ITEMS_PER_PAGE);
    assert_eq!(page.next_cursor, None);
}

#[test]
fn a_misshapen_result_is_an_invalid_result_and_keeps_the_plugin() {
    let (host, stats) = fake_host(answering(vec![(
        method::CATALOG_LIST,
        json!({ "items": "not a list" }),
    )]));
    let error = catalog::list(&host, "board", &BTreeMap::new(), None).unwrap_err();
    assert!(matches!(error, PluginError::InvalidResult(_)), "{error:?}");
    assert!(catalog::list(&host, "board", &BTreeMap::new(), None).is_err());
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
