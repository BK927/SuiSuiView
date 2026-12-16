//! Typed `catalog/*` calls to a plugin. Every call blocks until the plugin
//! answers, so callers run them on background threads.
//!
//! Labels arrive already localized: the plugin learned the locale in
//! `initialize`.

use super::host::{Attachment, PluginError, PluginHost};
use super::protocol::method;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

const DESCRIBE_TIMEOUT: Duration = Duration::from_secs(30);
const LIST_TIMEOUT: Duration = Duration::from_secs(60);
const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(30);
/// Items kept from one `catalog/list` page; more is a plugin bug, and the
/// panel should not grow without bound.
pub const MAX_ITEMS_PER_PAGE: usize = 500;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogDescription {
    pub filters: Vec<FilterGroup>,
}

impl CatalogDescription {
    /// Each group's declared default, or its first option.
    pub fn default_filters(&self) -> BTreeMap<String, String> {
        self.filters
            .iter()
            .filter_map(|group| {
                let option = group
                    .default
                    .clone()
                    .or_else(|| group.options.first().map(|option| option.id.clone()))?;
                Some((group.id.clone(), option))
            })
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct FilterGroup {
    pub id: String,
    pub label: String,
    pub options: Vec<FilterOption>,
    #[serde(default)]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct FilterOption {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CatalogPage {
    pub items: Vec<CatalogItem>,
    /// Opaque cursor for the next page; `None` at the end.
    pub next_cursor: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogItem {
    /// Locator for the catalog's source.
    pub locator: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub time: Option<String>,
    #[serde(default)]
    pub page_count_hint: Option<u32>,
    /// Reference for `catalog/readThumbnail`.
    #[serde(default)]
    pub thumbnail: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPage {
    items: Vec<CatalogItem>,
    #[serde(default)]
    next_cursor: Option<Value>,
}

#[derive(Deserialize)]
struct RawDescription {
    #[serde(default)]
    filters: Vec<FilterGroup>,
}

pub fn describe(host: &PluginHost, catalog_id: &str) -> Result<CatalogDescription, PluginError> {
    let raw: RawDescription = call(
        host,
        method::CATALOG_DESCRIBE,
        json!({ "catalogId": catalog_id }),
        DESCRIBE_TIMEOUT,
    )?;
    let mut ids = HashSet::new();
    let mut filters = Vec::new();
    for mut group in raw.filters {
        let mut option_ids = HashSet::new();
        group
            .options
            .retain(|option| !option.id.is_empty() && option_ids.insert(option.id.clone()));
        if group.id.is_empty() || group.options.is_empty() || !ids.insert(group.id.clone()) {
            continue;
        }
        if group
            .default
            .as_ref()
            .is_some_and(|default| !option_ids.contains(default))
        {
            group.default = None;
        }
        filters.push(group);
    }
    Ok(CatalogDescription { filters })
}

pub fn list(
    host: &PluginHost,
    catalog_id: &str,
    filters: &BTreeMap<String, String>,
    cursor: Option<&Value>,
) -> Result<CatalogPage, PluginError> {
    let raw: RawPage = call(
        host,
        method::CATALOG_LIST,
        json!({ "catalogId": catalog_id, "filters": filters, "cursor": cursor }),
        LIST_TIMEOUT,
    )?;
    let items = raw
        .items
        .into_iter()
        .filter(|item| !item.locator.is_empty())
        .take(MAX_ITEMS_PER_PAGE)
        .collect();
    Ok(CatalogPage {
        items,
        next_cursor: raw.next_cursor.filter(|cursor| !cursor.is_null()),
    })
}

pub fn read_thumbnail(host: &PluginHost, thumbnail: &str) -> Result<Attachment, PluginError> {
    let reply = host.request(
        method::CATALOG_READ_THUMBNAIL,
        json!({ "ref": thumbnail }),
        THUMBNAIL_TIMEOUT,
    )?;
    reply
        .attachment
        .ok_or_else(|| PluginError::InvalidResult("a thumbnail without bytes".into()))
}

fn call<T: DeserializeOwned>(
    host: &PluginHost,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<T, PluginError> {
    let reply = host.request(method, params, timeout)?;
    serde_json::from_value(reply.result)
        .map_err(|error| PluginError::InvalidResult(format!("an invalid {method} result: {error}")))
}
