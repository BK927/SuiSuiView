//! Typed `catalog/*` calls to a plugin. Every call blocks until the plugin
//! answers, so callers run them on background threads.
//!
//! Labels arrive already localized: the plugin learned the locale in
//! `initialize`.

mod parts;

pub use self::parts::{
    ButtonResult, Category, Column, ItemButton, ItemsView, Rgb, Section, SectionKind, MAX_BUTTONS,
    MAX_COLUMNS, MAX_SECTIONS, MAX_SECTION_ITEMS, MAX_TAGS,
};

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
const BUTTON_TIMEOUT: Duration = Duration::from_secs(30);
/// Items kept from one `catalog/list` page; more is a plugin bug, and the
/// panel should not grow without bound.
pub const MAX_ITEMS_PER_PAGE: usize = 500;
/// Badges kept from one item; a cover has no room for more.
pub const MAX_BADGES: usize = 3;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogDescription {
    pub filters: Vec<FilterGroup>,
    /// `None`: the catalog cannot be searched, and no query is ever sent.
    pub search: Option<CatalogSearch>,
    /// Marks what is chosen, instead of the app's own colour.
    pub color: Option<Rgb>,
    pub view: ItemsView,
    pub columns: Vec<Column>,
    pub buttons: Vec<ItemButton>,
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

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct CatalogSearch {
    /// What can be searched, shown in the empty field.
    #[serde(default)]
    pub placeholder: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct FilterGroup {
    pub id: String,
    pub label: String,
    pub options: Vec<FilterOption>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub style: FilterStyle,
}

/// How a plugin would like a group to look. A style of a later version is
/// shown the usual way.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FilterStyle {
    /// Beside the name of the list. At most one group.
    Tabs,
    #[default]
    #[serde(other)]
    Usual,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct FilterOption {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CatalogPage {
    /// Above the items, on the first page only.
    pub sections: Vec<Section>,
    /// Over the items, where sections stand above them.
    pub items_title: String,
    pub items: Vec<CatalogItem>,
    /// Opaque cursor for the next page; `None` at the end.
    pub next_cursor: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogItem {
    /// Locator for the catalog's source.
    #[serde(default)]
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
    #[serde(default, deserialize_with = "null_is_default")]
    pub badges: Vec<Badge>,
    /// A few sentences, where there is room for them.
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "null_is_default")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub category: Option<Category>,
    #[serde(default)]
    pub comments: Option<u32>,
    /// What a board shows in its columns, by `Column::id`.
    #[serde(default, deserialize_with = "null_is_default")]
    pub values: BTreeMap<String, String>,
    /// A wide picture for a banner, for `catalog/readThumbnail`.
    #[serde(default)]
    pub picture: Option<String>,
    /// Width and height of the thumbnail, so a gallery can place it before it
    /// has arrived.
    #[serde(default)]
    pub thumbnail_size: Option<[u32; 2]>,
}

/// A word or two on an item, such as "New".
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(from = "RawBadge")]
pub struct Badge {
    pub label: String,
    pub highlight: bool,
}

/// Either just the label or an object.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawBadge {
    Label(String),
    Badge {
        label: String,
        #[serde(default)]
        highlight: bool,
    },
}

impl From<RawBadge> for Badge {
    fn from(raw: RawBadge) -> Self {
        let (label, highlight) = match raw {
            RawBadge::Label(label) => (label, false),
            RawBadge::Badge { label, highlight } => (label, highlight),
        };
        Self {
            label: label.trim().to_owned(),
            highlight,
        }
    }
}

/// What to list.
#[derive(Debug, Clone, Default)]
pub struct CatalogQuery {
    pub filters: BTreeMap<String, String>,
    /// Empty: everything. Only for a catalog that offers a search.
    pub search: String,
}

/// Some JSON writers put `null` where there is nothing.
fn null_is_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// The items that can be opened, with what they carry kept in bounds.
fn kept_items(items: Vec<CatalogItem>, limit: usize) -> Vec<CatalogItem> {
    let mut items: Vec<CatalogItem> = items
        .into_iter()
        .filter(|item| !item.locator.is_empty())
        .take(limit)
        .collect();
    for item in &mut items {
        item.badges.retain(|badge| !badge.label.is_empty());
        item.badges.truncate(MAX_BADGES);
        item.tags.retain(|tag| !tag.trim().is_empty());
        item.tags.truncate(MAX_TAGS);
        item.category
            .take_if(|category| category.label.trim().is_empty());
        item.thumbnail_size
            .take_if(|[width, height]| *width == 0 || *height == 0);
    }
    items
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPage {
    #[serde(default, deserialize_with = "null_is_default")]
    sections: Vec<Value>,
    #[serde(default, deserialize_with = "null_is_default")]
    items_title: String,
    items: Vec<CatalogItem>,
    #[serde(default)]
    next_cursor: Option<Value>,
}

#[derive(Deserialize)]
struct RawDescription {
    #[serde(default, deserialize_with = "null_is_default")]
    filters: Vec<FilterGroup>,
    #[serde(default)]
    search: Option<CatalogSearch>,
    #[serde(default, deserialize_with = "parts::color")]
    color: Option<Rgb>,
    #[serde(default, deserialize_with = "null_is_default")]
    view: ItemsView,
    #[serde(default, deserialize_with = "null_is_default")]
    columns: Vec<Column>,
    #[serde(default, deserialize_with = "null_is_default")]
    buttons: Vec<ItemButton>,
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
    let mut tabs = false;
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
        if group.style == FilterStyle::Tabs && std::mem::replace(&mut tabs, true) {
            group.style = FilterStyle::Usual;
        }
        filters.push(group);
    }
    Ok(CatalogDescription {
        filters,
        search: raw.search,
        color: raw.color,
        view: raw.view,
        columns: parts::columns(raw.columns),
        buttons: parts::buttons(raw.buttons),
    })
}

pub fn list(
    host: &PluginHost,
    catalog_id: &str,
    query: &CatalogQuery,
    cursor: Option<&Value>,
) -> Result<CatalogPage, PluginError> {
    let mut params = json!({
        "catalogId": catalog_id, "filters": query.filters, "cursor": cursor
    });
    if !query.search.is_empty() {
        params["query"] = json!(query.search);
    }
    let raw: RawPage = call(host, method::CATALOG_LIST, params, LIST_TIMEOUT)?;
    let sections = if cursor.is_none() {
        parts::sections(raw.sections)
            .map_err(|error| PluginError::InvalidResult(format!("an invalid section: {error}")))?
    } else {
        Vec::new()
    };
    Ok(CatalogPage {
        sections,
        items_title: raw.items_title.trim().to_owned(),
        items: kept_items(raw.items, MAX_ITEMS_PER_PAGE),
        next_cursor: raw.next_cursor.filter(|cursor| !cursor.is_null()),
    })
}

/// Runs one of the plugin's buttons on an item.
pub fn run_button(
    host: &PluginHost,
    catalog_id: &str,
    button_id: &str,
    locator: &str,
) -> Result<ButtonResult, PluginError> {
    let params = parts::RunButton {
        catalog_id,
        button_id,
        locator,
    };
    call(
        host,
        method::CATALOG_RUN_BUTTON,
        json!(params),
        BUTTON_TIMEOUT,
    )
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
