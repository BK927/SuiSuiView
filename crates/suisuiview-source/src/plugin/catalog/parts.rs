//! What a plugin can say about the look of its catalog: a colour, how items
//! are shown, sections above them, and buttons of its own. Everything here is
//! optional, and what a later version adds is skipped.

use super::{kept_items, null_is_default, CatalogItem};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// Sections kept from one page, and items of one section.
pub const MAX_SECTIONS: usize = 12;
pub const MAX_SECTION_ITEMS: usize = 40;
/// Columns beside the title of a board; more leave no room for the title.
pub const MAX_COLUMNS: usize = 3;
pub const MAX_BUTTONS: usize = 4;
pub const MAX_TAGS: usize = 12;

/// `"#RRGGBB"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    fn parse(text: &str) -> Option<Self> {
        let digits = text.trim().strip_prefix('#')?;
        // Also keeps the slices below on character borders.
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let part = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        Some(Self(part(0)?, part(2)?, part(4)?))
    }
}

/// A colour that cannot be read is left out: it is no reason to lose the list.
pub(super) fn color<'de, D>(deserializer: D) -> Result<Option<Rgb>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.as_ref().and_then(Value::as_str).and_then(Rgb::parse))
}

/// How the items are shown until the user picks something else.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ItemsView {
    /// Lines with columns, and the chosen item beside them.
    Board,
    /// Pictures in their own shape, without titles.
    Gallery,
    #[default]
    #[serde(other)]
    Covers,
}

/// A column of a board, filled from `CatalogItem::values`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Column {
    pub id: String,
    pub label: String,
}

/// Something the plugin can do with an item, such as recommending it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ItemButton {
    pub id: String,
    pub label: String,
}

/// The kind of an item, in a colour of its own.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Category {
    pub label: String,
    #[serde(default, deserialize_with = "color")]
    pub color: Option<Rgb>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    /// One item over the whole width, in front of its `picture`.
    Banner,
    /// What the user has begun to read. SuiSuiView fills it, and the plugin
    /// does not learn what is in it.
    Continue,
    /// Numbered from 1.
    Ranking,
    Row,
}

/// A part of the page above its items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub kind: SectionKind,
    pub title: String,
    pub items: Vec<CatalogItem>,
    /// The filters that show all of it.
    pub more: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawSection {
    #[serde(default, deserialize_with = "null_is_default")]
    title: String,
    #[serde(default, deserialize_with = "null_is_default")]
    items: Vec<CatalogItem>,
    #[serde(default, deserialize_with = "null_is_default")]
    more: BTreeMap<String, String>,
}

/// A kind of a later version is skipped, whatever it carries. A known one that
/// cannot be read is an error, so the author learns of it.
pub(super) fn sections(raw: Vec<Value>) -> Result<Vec<Section>, serde_json::Error> {
    let mut sections = Vec::new();
    for value in raw {
        let (kind, limit) = match value["type"].as_str() {
            Some("banner") => (SectionKind::Banner, 1),
            Some("continue") => (SectionKind::Continue, 0),
            Some("ranking") => (SectionKind::Ranking, MAX_SECTION_ITEMS),
            Some("row") => (SectionKind::Row, MAX_SECTION_ITEMS),
            _ => continue,
        };
        let raw: RawSection = serde_json::from_value(value)?;
        let items = kept_items(raw.items, limit);
        let useful = match kind {
            SectionKind::Continue => !sections
                .iter()
                .any(|section: &Section| section.kind == SectionKind::Continue),
            _ => !items.is_empty(),
        };
        if useful && sections.len() < MAX_SECTIONS {
            sections.push(Section {
                kind,
                title: raw.title.trim().to_owned(),
                items,
                more: raw.more,
            });
        }
    }
    Ok(sections)
}

pub(super) fn columns(raw: Vec<Column>) -> Vec<Column> {
    let mut ids = HashSet::new();
    raw.into_iter()
        .filter(|column| !column.id.is_empty() && ids.insert(column.id.clone()))
        .take(MAX_COLUMNS)
        .collect()
}

pub(super) fn buttons(raw: Vec<ItemButton>) -> Vec<ItemButton> {
    let mut ids = HashSet::new();
    raw.into_iter()
        .filter(|button| !button.label.trim().is_empty())
        .filter(|button| !button.id.is_empty() && ids.insert(button.id.clone()))
        .take(MAX_BUTTONS)
        .collect()
}

/// What `catalog/runButton` is asked.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunButton<'a> {
    pub(super) catalog_id: &'a str,
    pub(super) button_id: &'a str,
    pub(super) locator: &'a str,
}

/// What a button did.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct ButtonResult {
    /// Shown to the user for a moment.
    #[serde(default)]
    pub message: Option<String>,
    /// The list changed and should be asked for again.
    #[serde(default, deserialize_with = "null_is_default")]
    pub refresh: bool,
}
