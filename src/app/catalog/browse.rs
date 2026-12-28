//! A plugin's book list over the whole window, in the look of the thumbnail
//! overview: covers in a grid or rows in columns, with the filters the plugin
//! offers. The app draws everything; the plugin only supplies the content, so
//! every list works and looks the same.
//!
//! Like the overview it replaces the viewer while it is open, and only what the
//! viewport shows is laid out or requested.

use super::board::{self, Columns};
use super::buttons::{self, Wanted};
use super::cells::{item_details, line, ItemPainter};
use super::front::{self, Begun, Front};
use super::gallery::GalleryLayout;
use super::thumbnails::{ThumbnailCache, COVERS_KEPT, GALLERY_KEPT};
use super::{
    entry_label, muted, plugin_locale, search_field_id, select_catalog, CatalogPanel, CatalogView,
    MAX_EMPTY_AUTO_PAGES,
};
use crate::app::overview::card::{self, PICTURE_RATIO};
use crate::app::overview::grid::{GridLayout, GridStep};
use crate::app::overview::header::{self, Header, CHIP_HEIGHT, HEADER_HEIGHT, MARGIN};
use crate::app::ui::theme::{self, Accent};
use crate::app::ui::{fonts, icons};
use crate::core::i18n::I18n;
use crate::core::plugin::catalog::{
    CatalogDescription, CatalogItem, FilterGroup, FilterStyle, ItemsView, SectionKind,
};
use crate::core::plugin::locator::RemoteBookLocation;
use crate::core::plugin::manifest::SourceKind;
use crate::core::plugin::runtime::CatalogEntry;
use crate::core::worker::DecodeOptions;
use egui::{pos2, vec2, Color32, Rect, RichText, Sense};
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;

/// More options than this go into a drop-down instead of a row of chips.
const MAX_FILTER_CHIPS: usize = 8;
/// The narrowest cover, and the room below it for a title of two lines and a
/// line of details.
const COVER_WIDTH: f32 = 156.0;
pub(super) const COVER_LABEL: f32 = 67.0;
pub(super) const COVER_GAP: f32 = 22.0;
const ROW_WIDTH: f32 = 460.0;
const ROW_HEIGHT: f32 = 92.0;
const ROW_GAP: f32 = 14.0;
const FOOTER_HEIGHT: f32 = 48.0;
/// A line of text with a button.
const STATUS_HEIGHT: f32 = 29.0;
/// Covers remembered for the books that were begun.
const MAX_COVERS: usize = 5000;
/// Room above the first row for the marks around a card.
const TOP_ROOM: f32 = 10.0;
/// Rows laid out beyond the viewport, so short scrolls find them ready.
const OVERSCAN_ROWS: usize = 1;

#[derive(Clone, Copy)]
pub(super) struct Look {
    pub(super) i18n: I18n,
    pub(super) decode: DecodeOptions,
    pub(super) as_list: bool,
}

/// Keys the list handles itself while it is open.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Keys {
    pub(super) step: Option<GridStep>,
    pub(super) activate: bool,
    /// Go to the search field.
    pub(super) search: bool,
}

impl Keys {
    pub(super) fn read(ctx: &egui::Context) -> Self {
        ctx.input(|input| {
            let mut keys = Self::default();
            for event in &input.events {
                let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    repeat,
                    ..
                } = event
                else {
                    continue;
                };
                match key {
                    egui::Key::ArrowLeft => keys.step = Some(GridStep::Left),
                    egui::Key::ArrowRight => keys.step = Some(GridStep::Right),
                    egui::Key::ArrowUp => keys.step = Some(GridStep::Up),
                    egui::Key::ArrowDown => keys.step = Some(GridStep::Down),
                    egui::Key::PageUp => keys.step = Some(GridStep::PageUp),
                    egui::Key::PageDown => keys.step = Some(GridStep::PageDown),
                    egui::Key::Home => keys.step = Some(GridStep::First),
                    egui::Key::End => keys.step = Some(GridStep::Last),
                    // Alt+Enter is a shortcut of its own.
                    egui::Key::Enter if modifiers.is_none() && !repeat => keys.activate = true,
                    egui::Key::Slash => keys.search = true,
                    egui::Key::F if modifiers.command => keys.search = true,
                    _ => {}
                }
            }
            keys
        })
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Outcome {
    Open(PathBuf),
    Close,
    ShowAsList(bool),
}

/// How the items are drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    Covers,
    Rows,
    Board,
    Gallery,
}

impl Shown {
    fn new(view: &CatalogView, as_list: bool) -> Self {
        match view.items_view() {
            ItemsView::Gallery => Self::Gallery,
            ItemsView::Board if !view.as_covers => Self::Board,
            ItemsView::Covers if as_list => Self::Rows,
            _ => Self::Covers,
        }
    }
}

/// Where the items go: in equal cells, or each in its own shape.
enum Placing {
    Grid(GridLayout),
    Gallery(GalleryLayout),
}

impl Placing {
    fn new(shown: Shown, width: f32, items: &[CatalogItem]) -> Self {
        let cover = |width: f32| width * PICTURE_RATIO + COVER_LABEL;
        Self::Grid(match shown {
            Shown::Covers => GridLayout::new(width, COVER_WIDTH, cover, COVER_GAP, false),
            Shown::Rows => GridLayout::new(width, ROW_WIDTH, |_| ROW_HEIGHT, ROW_GAP, false),
            Shown::Board => GridLayout::new(width, width, |_| board::ROW_HEIGHT, 0.0, false),
            Shown::Gallery => {
                let sizes = items.iter().map(|item| item.thumbnail_size);
                return Self::Gallery(GalleryLayout::new(width, sizes));
            }
        })
    }

    fn height(&self, count: usize) -> f32 {
        match self {
            Self::Grid(grid) => grid.content_height(count),
            Self::Gallery(gallery) => gallery.content_height(),
        }
    }

    fn cell(&self, index: usize) -> Rect {
        match self {
            Self::Grid(grid) => grid.cell_rect(index),
            Self::Gallery(gallery) => gallery.cell_rect(index),
        }
    }

    fn visible(&self, count: usize, top: f32, bottom: f32) -> Range<usize> {
        match self {
            Self::Grid(grid) => grid.visible_items(count, top, bottom, OVERSCAN_ROWS),
            Self::Gallery(gallery) => gallery.visible_items(top, bottom),
        }
    }

    fn step(&self, index: usize, count: usize, step: GridStep, page: f32) -> usize {
        match self {
            Self::Grid(grid) => grid.step(index, count, step, grid.rows_per_page(page)),
            Self::Gallery(gallery) => gallery.step(index, step, page),
        }
    }
}

impl CatalogView {
    fn items_view(&self) -> ItemsView {
        self.description
            .as_ref()
            .map_or(ItemsView::Covers, |it| it.view)
    }
}

impl CatalogPanel {
    /// Remembers the pictures of the listed books for those the user begins.
    pub(super) fn keep_covers(&mut self) {
        let Some(view) = self.view.as_ref() else {
            return;
        };
        if self.covers.len() > MAX_COVERS {
            self.covers.clear();
        }
        let above = view.sections.iter().flat_map(|section| &section.items);
        for item in above.chain(&view.items) {
            if let Some(thumbnail) = &item.thumbnail {
                let path = view.book_path(item).to_string_lossy().into_owned();
                self.covers.insert(path, thumbnail.clone());
            }
        }
        for begun in &mut self.begun {
            let cover = self.covers.get(begun.path.to_string_lossy().as_ref());
            begun.item.thumbnail = cover.cloned();
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        look: Look,
        keys: Keys,
    ) -> Option<Outcome> {
        self.thumbnails.poll(ctx);
        if self.view.as_mut().is_some_and(|view| view.poll(ctx)) {
            self.keep_covers();
        }
        let accent = self.view.as_ref().map(CatalogView::accent);
        let accent = accent.unwrap_or_default();
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, theme::VIEWER_BG);
        let header = Rect::from_min_size(full.min, vec2(full.width(), HEADER_HEIGHT));
        let line = Header::new(ui, header).with_accent(accent);
        let (outcome, tab_group) = show_header(line, ctx, self, look, accent, keys);
        let body = Rect::from_min_max(
            pos2(full.left() + MARGIN, header.bottom() + 13.0),
            // The scroll bar stands in the margin.
            pos2(full.right() - 6.0, full.bottom()),
        );
        let mut ui = ui.new_child(egui::UiBuilder::new().id_salt("catalog").max_rect(body));
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        if self.entries.is_empty() {
            ui.label(muted(look.i18n.text("catalog.none")));
            return outcome;
        }
        let Some(view) = self.view.as_mut() else {
            return outcome;
        };
        show_filters(&mut ui, ctx, view, &mut self.thumbnails, tab_group, accent);
        show_status(&mut ui, ctx, view, &mut self.thumbnails, look.i18n);
        let mut painter = ItemPainter {
            ctx,
            look,
            accent,
            entry: view.entry.clone(),
            description: view.description.clone(),
            busy: view.button.pending(),
            wanted: Wanted::default(),
            show_thumbnails: !view.entry.content_warning
                || self.revealed.contains(&view.entry.plugin_id),
            thumbnails: &mut self.thumbnails,
            progress: &self.progress,
            open_book: self.open_book.as_deref(),
        };
        let begun: Vec<&Begun> = self
            .begun
            .iter()
            .filter(|begun| {
                begun.plugin_id == view.entry.plugin_id && begun.source_id == view.entry.source_id
            })
            .collect();
        // As wide as the window: the items keep their own margins, a banner
        // has none.
        let mut top = ui.cursor().top();
        let first = view.sections.first().map(|section| section.kind);
        if top <= body.top() && first == Some(SectionKind::Banner) {
            top = header.bottom();
        }
        let area = Rect::from_min_max(pos2(full.left(), top), body.max);
        let more = show_items(&mut ui, area, view, &mut painter, &begun, keys);
        let Wanted { open, pressed } = painter.wanted;
        if let Some(pressed) = pressed {
            view.start_button(ctx, pressed);
        }
        if let Some(more) = more {
            show_all(ctx, view, &mut self.thumbnails, more);
        }
        buttons::show_notice(&ui, area, view, look.i18n);
        outcome.or_else(|| open.map(Outcome::Open))
    }
}

pub(super) fn book_path(entry: &CatalogEntry, item: &CatalogItem) -> PathBuf {
    match entry.source_kind {
        SourceKind::Remote => RemoteBookLocation {
            plugin_id: entry.plugin_id.clone(),
            source_id: entry.source_id.clone(),
            locator: item.locator.clone(),
        }
        .to_path(),
        SourceKind::FileBacked => PathBuf::from(&item.locator),
    }
}

/// Lists what a section shows a part of.
fn show_all(
    ctx: &egui::Context,
    view: &mut CatalogView,
    thumbnails: &mut ThumbnailCache,
    more: BTreeMap<String, String>,
) {
    let Some(description) = view.description.clone() else {
        return;
    };
    for (group, option) in more {
        if offers(&description, &group, &option) {
            view.query.filters.insert(group, option);
        }
    }
    view.query.search.clear();
    view.typed.clear();
    thumbnails.invalidate_pending();
    view.start_list(ctx, false);
}

pub(super) fn offers(description: &CatalogDescription, group: &str, option: &str) -> bool {
    let mut groups = description.filters.iter().filter(|it| it.id == group);
    groups.any(|group| group.options.iter().any(|it| it.id == option))
}

/// The plugin with its tabs, and on the right the search and what changes how
/// the list is shown. Also returns the filter group that became the tabs.
fn show_header(
    mut header: Header<'_>,
    ctx: &egui::Context,
    panel: &mut CatalogPanel,
    look: Look,
    accent: Accent,
    keys: Keys,
) -> (Option<Outcome>, Option<usize>) {
    let i18n = look.i18n;
    let mut outcome = None;
    let close = header.icon(icons::DISMISS, &i18n.text("common.close"), false, true);
    if close.clicked() {
        outcome = Some(Outcome::Close);
    }
    header.gap();
    let items_view = panel.view.as_ref().map(CatalogView::items_view);
    let listed = match items_view {
        Some(ItemsView::Gallery) => None,
        Some(ItemsView::Board) => panel.view.as_ref().map(|view| !view.as_covers),
        _ => Some(look.as_list),
    };
    let choices = [
        (true, icons::LIST, "catalog.layout.list"),
        (false, icons::GRID, "catalog.layout.grid"),
    ];
    // A gallery has only its own look.
    for (as_list, icon, key) in choices.into_iter().filter(|_| listed.is_some()) {
        let active = listed == Some(as_list);
        if header.icon(icon, &i18n.text(key), active, true).clicked() && !active {
            match panel.view.as_mut() {
                Some(view) if items_view == Some(ItemsView::Board) => view.as_covers = !as_list,
                _ => outcome = Some(Outcome::ShowAsList(as_list)),
            }
        }
    }
    let Some(view) = panel.view.as_mut() else {
        return (outcome, None);
    };
    let refresh = i18n.text("catalog.refresh");
    let refresh = header.icon(icons::ARROW_CLOCKWISE, &refresh, false, !view.loading());
    if refresh.clicked() {
        panel.thumbnails.invalidate_pending();
        view.start_describe(ctx);
    }
    if view.entry.content_warning {
        let plugin_id = view.entry.plugin_id.clone();
        let shown = panel.revealed.contains(&plugin_id);
        let label = i18n.text("catalog.show_thumbnails");
        if header.chip(&label, shown).clicked() {
            if shown {
                panel.revealed.remove(&plugin_id);
                panel.thumbnails.invalidate_pending();
            } else {
                panel.revealed.insert(plugin_id);
            }
        }
    }
    let search = view.description.as_ref().and_then(|it| it.search.clone());
    if let Some(search) = search {
        let hint = search
            .placeholder
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| i18n.text("common.search"));
        let field = header.search(search_field_id(), &mut view.typed, &hint);
        if field.submitted {
            panel.thumbnails.invalidate_pending();
            view.start_search(ctx);
        }
        // After the field was drawn, so it does not take the "/" as text.
        if keys.search {
            field.enter();
        }
    }
    let current = view.entry.clone();
    let (picked, lists_are_tabs) = show_lists(&mut header, &panel.entries, &current, i18n, accent);
    let mut tab_group = None;
    if !lists_are_tabs {
        tab_group = show_filter_tabs(&mut header, ctx, view, &mut panel.thumbnails, accent);
    }
    if let Some(entry) = picked {
        select_catalog(panel, ctx, entry);
    }
    (outcome, tab_group)
}

/// The filter group the plugin wants as tabs, if there is room. Returns which.
fn show_filter_tabs(
    header: &mut Header<'_>,
    ctx: &egui::Context,
    view: &mut CatalogView,
    thumbnails: &mut ThumbnailCache,
    accent: Accent,
) -> Option<usize> {
    let description = view.description.clone()?;
    let groups = &description.filters;
    let index = groups
        .iter()
        .position(|group| group.style == FilterStyle::Tabs)?;
    let group = &groups[index];
    if !header.fits(group.options.iter().map(|option| option.label.as_str())) {
        return None;
    }
    let current = view.query.filters.get(&group.id);
    let mut picked = None;
    for option in &group.options {
        let active = current == Some(&option.id);
        if header.tab(&option.label, active, accent.mark) && !active {
            picked = Some((group.id.clone(), option.id.clone()));
        }
    }
    if let Some((group, option)) = picked {
        choose(ctx, view, thumbnails, group, option);
    }
    Some(index)
}

fn choose(
    ctx: &egui::Context,
    view: &mut CatalogView,
    thumbnails: &mut ThumbnailCache,
    group: String,
    option: String,
) {
    view.query.filters.insert(group, option);
    thumbnails.invalidate_pending();
    view.start_list(ctx, false);
}

/// The lists of the plugin as tabs, and all lists behind its name when tabs
/// cannot show them. Returns the list that was picked instead of `current`, and
/// whether there are tabs.
fn show_lists(
    header: &mut Header<'_>,
    entries: &[CatalogEntry],
    current: &CatalogEntry,
    i18n: I18n,
    accent: Accent,
) -> (Option<CatalogEntry>, bool) {
    let locale = plugin_locale(i18n);
    let siblings: Vec<(&CatalogEntry, &str)> = entries
        .iter()
        .filter(|entry| entry.plugin_id == current.plugin_id)
        .map(|entry| (entry, entry.title.resolve(locale)))
        .collect();
    let others = siblings.len() < entries.len();
    let titles = || siblings.iter().map(|(_, title)| *title);
    let tabs = siblings.len() > 1;
    let menu = others || (tabs && !header.fits_after_title(titles()));
    let mut picked = None;
    let name = header.title(current.plugin_name.resolve(locale), menu);
    if let Some(name) = name {
        egui::Popup::menu(&name).show(|ui| {
            for entry in entries {
                let label = entry_label(entry, i18n);
                if ui.selectable_label(entry == current, label).clicked() {
                    picked = Some(entry.clone());
                }
            }
        });
    }
    if tabs {
        let all = header.fits(titles());
        for (entry, title) in siblings {
            let active = entry == current;
            if (all || active) && header.tab(title, active, accent.mark) {
                picked = Some(entry.clone());
            }
        }
    }
    (picked.filter(|entry| entry != current), tabs)
}

/// All groups in one line, as long as they fit, except the one that is already
/// shown as tabs.
fn show_filters(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    view: &mut CatalogView,
    thumbnails: &mut ThumbnailCache,
    tab_group: Option<usize>,
    accent: Accent,
) {
    let Some(description) = view.description.clone() else {
        return;
    };
    let groups: Vec<&FilterGroup> = description
        .filters
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != tab_group)
        .map(|(_, group)| group)
        .collect();
    if groups.is_empty() {
        return;
    }
    let mut chosen: Option<(String, String)> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(2.0, 6.0);
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                ui.add_space(20.0);
            }
            let current = view
                .query
                .filters
                .get(&group.id)
                .cloned()
                .unwrap_or_default();
            if let Some(option) = show_filter_group(ui, group, &current, accent) {
                chosen = Some((group.id.clone(), option));
            }
        }
    });
    if let Some((group, option)) = chosen {
        choose(ctx, view, thumbnails, group, option);
    }
}

/// Returns the option that was picked instead of the current one.
fn show_filter_group(
    ui: &mut egui::Ui,
    group: &FilterGroup,
    current: &str,
    accent: Accent,
) -> Option<String> {
    let mut picked = None;
    // As tall as the chips, so the name stands on their line.
    let name =
        ui.painter()
            .layout_no_wrap(group.label.clone(), fonts::text(12.5), theme::TEXT_MUTED);
    let size = vec2(name.size().x + 8.0, CHIP_HEIGHT);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let at = pos2(rect.left(), rect.center().y - name.size().y * 0.5);
    ui.painter().galley(at, name, theme::TEXT_MUTED);
    if group.options.len() <= MAX_FILTER_CHIPS {
        for option in &group.options {
            let active = option.id == current;
            if header::chip(ui, &option.label, active, accent).clicked() && !active {
                picked = Some(option.id.clone());
            }
        }
        return picked;
    }
    let selected = group.options.iter().find(|option| option.id == current);
    egui::ComboBox::from_id_salt(("catalog_filter", &group.id))
        .selected_text(selected.map_or("", |option| option.label.as_str()))
        .show_ui(ui, |ui| {
            for option in &group.options {
                let label = ui.selectable_label(option.id == current, &option.label);
                if label.clicked() && option.id != current {
                    picked = Some(option.id.clone());
                }
            }
        });
    picked
}

fn show_status(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    view: &mut CatalogView,
    thumbnails: &mut ThumbnailCache,
    i18n: I18n,
) {
    if let Some(error) = view.error.clone() {
        ui.horizontal_wrapped(|ui| {
            ui.set_min_height(STATUS_HEIGHT);
            ui.label(
                RichText::new(i18n.with_vars("catalog.failed", &[("error", error)]))
                    .color(theme::TEXT_PRIMARY),
            );
            if ui.button(i18n.text("catalog.retry")).clicked() {
                thumbnails.invalidate_pending();
                view.retry(ctx);
            }
        });
    } else if view.describe.pending() {
        // List pages show their spinner in the footer row.
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(muted(i18n.text("catalog.loading")));
        });
    } else if view.items.is_empty() && view.sections.is_empty() && !view.list.pending() {
        if view.query.search.is_empty() {
            ui.label(muted(i18n.text("catalog.empty")));
            return;
        }
        ui.horizontal(|ui| {
            // As tall as the button, or the text before it stands too high.
            ui.set_min_height(STATUS_HEIGHT);
            let query = view.query.search.clone();
            ui.label(muted(
                i18n.with_vars("catalog.nothing_found", &[("query", query)]),
            ));
            if ui.button(i18n.text("catalog.clear_search")).clicked() {
                view.typed.clear();
                view.start_search(ctx);
            }
        });
    }
}

/// Draws what is in view. What was chosen is left in `painter.wanted`; returns
/// the filters of a section that is to be shown as a whole.
fn show_items(
    ui: &mut egui::Ui,
    area: Rect,
    view: &mut CatalogView,
    painter: &mut ItemPainter<'_>,
    begun: &[&Begun],
    keys: Keys,
) -> Option<BTreeMap<String, String>> {
    let shown = Shown::new(view, painter.look.as_list);
    let count = view.items.len();
    let mut edge = area.right() + 6.0;
    let mut area = area;
    let pane = board::pane_width(area.width()).filter(|_| shown == Shown::Board && count > 0);
    if let Some(width) = pane {
        // The keyboard and the pane always have an item.
        view.selection_shown = true;
        view.selection = view.selection.min(count - 1);
        // To the window's edge: there is no scroll bar beside it.
        let min = pos2(edge - width, area.top());
        let pane = Rect::from_min_max(min, pos2(edge, area.bottom()));
        let item = view.items[view.selection].clone();
        let path = view.book_path(&item);
        let beside = ui.new_child(egui::UiBuilder::new().id_salt("pane").max_rect(pane));
        painter.pane(&beside, pane, &item, &path);
        area.max.x = pane.left();
        edge = pane.left();
    }
    // The scroll bar stands in the right margin.
    let width = area.width() - 2.0 * MARGIN + 6.0;
    let left = area.left() + MARGIN;
    let columns = (shown == Shown::Board).then(|| {
        let offered = view.description.as_ref().map_or(&[][..], |it| &it.columns);
        Columns::new(left, left + width, &view.items, offered)
    });
    let cover = match Placing::new(Shown::Covers, width, &[]) {
        Placing::Grid(grid) => grid.cell.x,
        Placing::Gallery(_) => COVER_WIDTH,
    };
    let above = front::total_height(&view.sections, begun.len(), cover);
    if let Some(columns) = columns.as_ref().filter(|_| above == 0.0 && count > 0) {
        columns.show_head(ui, area.top(), painter.look.i18n);
        area.min.y += board::HEAD_HEIGHT;
    }
    let placing = Placing::new(shown, width, &view.items);
    if count > 0 {
        if let Some(step) = keys.step {
            // The first key shows where the selection is.
            if view.selection_shown {
                view.selection = placing.step(view.selection, count, step, area.height());
            }
            view.selection_shown = true;
            view.reveal_selection = true;
        } else if keys.activate && view.selection_shown {
            let item = &view.items[view.selection.min(count - 1)];
            painter.wanted.open = Some(view.book_path(item));
        }
    }
    let selection = view.selection_shown.then_some(view.selection);
    let reveal = std::mem::take(&mut view.reveal_selection);
    let titled = above > 0.0 && count > 0 && !view.items_title.is_empty();
    // Where the items begin, and where they end.
    let top = above
        + if titled { front::TITLE_HEIGHT } else { 0.0 }
        + if above == 0.0 && shown != Shown::Board {
            TOP_ROOM
        } else {
            0.0
        };
    let bottom = top + placing.height(count);
    // Below the items: a spinner while a page loads, or what loads the next.
    let has_footer =
        view.description.is_some() && (view.list.pending() || view.next_cursor.is_some());
    let footer = if has_footer { FOOTER_HEIGHT } else { 0.0 };
    let sections = std::mem::take(&mut view.sections);
    let mut more = None;
    let mut touched = None;
    let mut load_more = false;
    let mut scrolled = 0.0;
    let salt = (
        "catalog_items",
        &view.entry.plugin_id,
        &view.entry.catalog_id,
        shown as u8,
    );
    let mut ui = ui.new_child(egui::UiBuilder::new().id_salt("items").max_rect(area));
    egui::ScrollArea::vertical()
        .id_salt(salt)
        .auto_shrink([false, false])
        .show_viewport(&mut ui, |ui, viewport| {
            scrolled = viewport.top();
            ui.set_min_size(vec2(ui.available_width(), bottom + footer + 24.0));
            let page = ui.max_rect().min;
            let origin = vec2(left, page.y + top);
            if above > 0.0 && viewport.top() < above {
                let front = Front {
                    page: Rect::from_min_size(page, vec2(area.width(), above)),
                    edge,
                    seen: ui.clip_rect().y_range(),
                    cover,
                    begun,
                };
                more = front.show(ui, painter, &sections, &mut view.turned);
            }
            if titled {
                let at = Rect::from_min_size(pos2(left, page.y + above), vec2(width, 30.0));
                let title = line(fonts::bold(17.0), theme::TEXT_PRIMARY, 1);
                card::paint_text(ui, at, &view.items_title, title);
            }
            if let Some(selection) = selection.filter(|_| reveal && count > 0) {
                let rect = placing.cell(selection).translate(origin);
                ui.scroll_to_rect(rect.expand(TOP_ROOM), None);
            }
            let visible = placing.visible(count, viewport.top() - top, viewport.bottom() - top);
            let others: usize = sections.iter().map(|section| section.items.len()).sum();
            let kept = if shown == Shown::Gallery {
                GALLERY_KEPT
            } else {
                COVERS_KEPT
            };
            painter
                .thumbnails
                .make_room(visible.len() + others + begun.len(), kept);
            for index in visible {
                let item = &view.items[index];
                let rect = placing.cell(index).translate(origin);
                let response = ui.interact(rect, ui.id().with(("item", index)), Sense::CLICK);
                let path = view.book_path(item);
                let selected = selection == Some(index);
                let state = painter.state(&path, selected, card::hover(ui, &response));
                match (shown, columns.as_ref()) {
                    (Shown::Board, Some(columns)) => {
                        painter.board_row(ui, rect, columns, item, state)
                    }
                    (Shown::Gallery, _) => painter.framed(ui, rect, item, state),
                    (Shown::Rows, _) => painter.row(ui, rect, item, state),
                    _ => painter.cell(ui, rect, item, state),
                }
                painter.menu(&response, item, &path);
                if response.clicked() {
                    // Beside a pane the first click shows the item there.
                    if pane.is_some() && !selected {
                        touched = Some(index);
                    } else {
                        painter.wanted.open = Some(path);
                    }
                }
                if pane.is_none() && shown != Shown::Gallery {
                    response.on_hover_ui(|ui| item_tip(ui, item, painter.look.i18n));
                }
            }
            // One screen ahead, so the reader does not run into the spinner.
            load_more = has_footer
                && viewport.bottom() + viewport.height() >= bottom
                && view.loads_more_by_itself();
            if has_footer && viewport.bottom() >= bottom {
                let rect = Rect::from_min_size(
                    pos2(left, page.y + bottom + 12.0),
                    vec2(width, FOOTER_HEIGHT),
                );
                let footer = egui::UiBuilder::new().id_salt("footer").max_rect(rect);
                load_more |= show_footer(&mut ui.new_child(footer), view, painter.look.i18n);
            }
        });
    // What scrolls away under the filters fades instead of being cut.
    let ground = theme::VIEWER_BG.gamma_multiply((scrolled / 24.0).clamp(0.0, 1.0));
    let clear = Color32::TRANSPARENT;
    let under = Rect::from_min_size(area.min, vec2(edge - area.left(), 14.0));
    card::paint_fade(&ui, under, [ground, ground, clear, clear]);
    view.sections = sections;
    if let Some(index) = touched {
        view.selection = index;
        painter.ctx.request_repaint();
    }
    if load_more {
        view.start_list(painter.ctx, true);
    }
    more
}

fn item_tip(ui: &mut egui::Ui, item: &CatalogItem, i18n: I18n) {
    ui.label(&item.title);
    let details = item_details(item, true, i18n).join(" · ");
    for line in [Some(details), item.subtitle.clone()].into_iter().flatten() {
        if !line.is_empty() {
            ui.label(muted(line));
        }
    }
}

/// Below the last item: a spinner, or a button for a page that does not load by
/// itself. Returns whether the user asks for it.
fn show_footer(ui: &mut egui::Ui, view: &CatalogView, i18n: I18n) -> bool {
    if view.list.pending() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(muted(i18n.text("catalog.loading")));
        });
        return false;
    }
    let by_itself = view.empty_pages < MAX_EMPTY_AUTO_PAGES;
    if view.error.is_some() || view.next_cursor.is_none() || by_itself {
        return false;
    }
    ui.button(i18n.text("catalog.load_more")).clicked()
}
