//! A plugin's book list over the whole window, on the same cards as the
//! thumbnail overview: covers in a grid or rows in two columns, with the filters
//! the plugin offers. The app draws everything; the plugin only supplies the
//! content, so every list works and looks the same.
//!
//! Like the overview it replaces the viewer while it is open, and only what the
//! viewport shows is laid out or requested.

use super::thumbnails::{Thumbnail, ThumbnailCache, ThumbnailKey};
use super::{
    entry_label, muted, select_catalog, CatalogPanel, CatalogView, Progress, MAX_EMPTY_AUTO_PAGES,
};
use crate::app::overview::card::{self, CardLook};
use crate::app::overview::grid::{GridLayout, GridStep};
use crate::app::ui::{icons, theme};
use crate::core::i18n::I18n;
use crate::core::plugin::catalog::{CatalogItem, FilterGroup};
use crate::core::worker::DecodeOptions;
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Rect, Response, RichText, Sense,
    TextFormat, TextureHandle, Vec2,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const MARGIN: f32 = 20.0;
const HEADER_HEIGHT: f32 = 48.0;
const TAB_HEIGHT: f32 = 30.0;
const FILTER_HEIGHT: f32 = 26.0;
/// More lists than this go into a drop-down instead of tabs.
const MAX_TABS: usize = 4;
/// More options than this go into a drop-down instead of a row of pills.
const MAX_FILTER_PILLS: usize = 8;
const GAP: f32 = 14.0;
/// The overview's card with room for a two-line title and a detail line.
const CELL_SIZE: Vec2 = vec2(150.0, 266.0);
const CELL_LABEL_HEIGHT: f32 = 52.0;
const ROW_HEIGHT: f32 = 96.0;
const ROW_PICTURE: Vec2 = vec2(60.0, 80.0);
/// From this width on rows stand in two columns.
const TWO_COLUMNS_FROM: f32 = 900.0;
const FOOTER_HEIGHT: f32 = 48.0;
/// Room for the scroll bar beside the items.
const SCROLL_BAR: f32 = 12.0;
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
}

impl Keys {
    pub(super) fn read(ctx: &egui::Context) -> Self {
        ctx.input(|input| {
            let mut keys = Self::default();
            for event in &input.events {
                let egui::Event::Key {
                    key, pressed: true, ..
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
                    egui::Key::Enter => keys.activate = true,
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

impl CatalogPanel {
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        look: Look,
        keys: Keys,
    ) -> Option<Outcome> {
        self.thumbnails.poll(ctx);
        if let Some(view) = self.view.as_mut() {
            view.poll(ctx);
        }
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, theme::VIEWER_BG);
        let header = Rect::from_min_size(full.min, vec2(full.width(), HEADER_HEIGHT));
        let mut header_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(header.shrink2(vec2(MARGIN, 0.0)))
                .layout(egui::Layout::left_to_right(Align::Center)),
        );
        let outcome = show_header(&mut header_ui, ctx, self, look);
        let body = Rect::from_min_max(
            pos2(full.left() + MARGIN, header.bottom()),
            pos2(full.right() - MARGIN, full.bottom()),
        );
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        if self.entries.is_empty() {
            ui.label(muted(look.i18n.text("catalog.none")));
            return outcome;
        }
        let Some(view) = self.view.as_mut() else {
            return outcome;
        };
        show_filters(&mut ui, ctx, view, &mut self.thumbnails);
        show_status(&mut ui, ctx, view, &mut self.thumbnails, look.i18n);
        let mut painter = ItemPainter {
            ctx,
            look,
            plugin_id: view.entry.plugin_id.clone(),
            show_thumbnails: !view.entry.content_warning
                || self.revealed.contains(&view.entry.plugin_id),
            thumbnails: &mut self.thumbnails,
            progress: &self.progress,
            open_book: self.open_book.as_deref(),
        };
        let chosen = show_items(&mut ui, view, &mut painter, keys);
        outcome.or_else(|| chosen.map(Outcome::Open))
    }
}

/// The lists as tabs, and on the right what changes how they are shown.
fn show_header(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    panel: &mut CatalogPanel,
    look: Look,
) -> Option<Outcome> {
    let i18n = look.i18n;
    let mut outcome = None;
    let mut selected = None;
    ui.spacing_mut().item_spacing.x = 8.0;
    let current = panel.view.as_ref().map(|view| &view.entry);
    if panel.entries.len() <= MAX_TABS {
        for entry in &panel.entries {
            let active = current == Some(entry);
            let tab = card::pill(ui, &entry_label(entry, i18n), TAB_HEIGHT, active);
            if tab.clicked() && !active {
                selected = Some(entry.clone());
            }
        }
    } else {
        egui::ComboBox::from_id_salt("catalog_select")
            .selected_text(current.map_or_else(String::new, |entry| entry_label(entry, i18n)))
            .show_ui(ui, |ui| {
                for entry in &panel.entries {
                    let active = current == Some(entry);
                    let label = entry_label(entry, i18n);
                    if ui.selectable_label(active, label).clicked() && !active {
                        selected = Some(entry.clone());
                    }
                }
            });
    }
    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let close = close_button(ui).on_hover_text(i18n.text("common.close"));
        if close.clicked() {
            outcome = Some(Outcome::Close);
        }
        ui.add_space(4.0);
        for (as_list, key) in [
            (true, "catalog.layout.list"),
            (false, "catalog.layout.grid"),
        ] {
            let active = look.as_list == as_list;
            if card::pill(ui, &i18n.text(key), FILTER_HEIGHT, active).clicked() && !active {
                outcome = Some(Outcome::ShowAsList(as_list));
            }
        }
        let Some(view) = panel.view.as_mut() else {
            return;
        };
        ui.add_space(12.0);
        let refresh = ui.add_enabled_ui(!view.loading(), |ui| {
            card::pill(ui, &i18n.text("catalog.refresh"), FILTER_HEIGHT, false)
        });
        if refresh.inner.clicked() {
            panel.thumbnails.invalidate_pending();
            panel.thumbnails.forget_failures();
            view.start_describe(ctx);
        }
        if view.entry.content_warning {
            let plugin_id = view.entry.plugin_id.clone();
            let shown = panel.revealed.contains(&plugin_id);
            let label = i18n.text("catalog.show_thumbnails");
            if card::pill(ui, &label, FILTER_HEIGHT, shown).clicked() {
                if shown {
                    panel.revealed.remove(&plugin_id);
                    panel.thumbnails.invalidate_pending();
                } else {
                    panel.revealed.insert(plugin_id);
                }
            }
        }
    });
    if let Some(entry) = selected {
        select_catalog(panel, ctx, entry);
    }
    outcome
}

/// The overview's close button.
fn close_button(ui: &mut egui::Ui) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::CLICK);
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), theme::CONTROL_FILL_HOVER);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icons::DISMISS,
        icons::icon_font(icons::IconStyle::Regular, 18.0),
        theme::TEXT_PRIMARY,
    );
    response
}

/// All groups in one line, as long as they fit.
fn show_filters(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    view: &mut CatalogView,
    thumbnails: &mut ThumbnailCache,
) {
    let groups = match view.description.as_ref() {
        Some(description) if !description.filters.is_empty() => &description.filters,
        _ => return,
    };
    let mut chosen: Option<(String, String)> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                ui.add_space(18.0);
            }
            let current = view.filters.get(&group.id).cloned().unwrap_or_default();
            if let Some(option) = show_filter_group(ui, group, &current) {
                chosen = Some((group.id.clone(), option));
            }
        }
    });
    if let Some((group, option)) = chosen {
        view.filters.insert(group, option);
        thumbnails.invalidate_pending();
        view.start_list(ctx, false);
    }
}

/// Returns the option that was picked instead of the current one.
fn show_filter_group(ui: &mut egui::Ui, group: &FilterGroup, current: &str) -> Option<String> {
    let mut picked = None;
    // As tall as the pills, so the name stands on their line.
    let name = ui.painter().layout_no_wrap(
        group.label.clone(),
        FontId::proportional(13.0),
        theme::TEXT_MUTED,
    );
    let size = vec2(name.size().x + 4.0, FILTER_HEIGHT);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let at = pos2(rect.left(), rect.center().y - name.size().y * 0.5);
    ui.painter().galley(at, name, theme::TEXT_MUTED);
    if group.options.len() <= MAX_FILTER_PILLS {
        for option in &group.options {
            let active = option.id == current;
            if card::pill(ui, &option.label, FILTER_HEIGHT, active).clicked() && !active {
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
            ui.label(
                RichText::new(i18n.with_vars("catalog.failed", &[("error", error)]))
                    .color(theme::TEXT_PRIMARY),
            );
            if ui.button(i18n.text("catalog.retry")).clicked() {
                thumbnails.invalidate_pending();
                thumbnails.forget_failures();
                view.retry(ctx);
            }
        });
    } else if view.describe.pending() {
        // List pages show their spinner in the footer row.
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(muted(i18n.text("catalog.loading")));
        });
    } else if view.items.is_empty() && !view.list.pending() {
        ui.label(muted(i18n.text("catalog.empty")));
    }
}

/// Draws the items in view and returns the one that was chosen.
fn show_items(
    ui: &mut egui::Ui,
    view: &mut CatalogView,
    painter: &mut ItemPainter<'_>,
    keys: Keys,
) -> Option<PathBuf> {
    let as_list = painter.look.as_list;
    let body = ui.available_size();
    let width = (body.x - SCROLL_BAR).max(CELL_SIZE.x);
    let layout = if as_list {
        let columns = if width >= TWO_COLUMNS_FROM { 2.0 } else { 1.0 };
        let cell = (width - (columns - 1.0) * GAP) / columns;
        // A little less, so rounding cannot drop the second column.
        GridLayout::new(width, vec2(cell - 0.5, ROW_HEIGHT), GAP, false)
    } else {
        GridLayout::new(width, CELL_SIZE, GAP, false)
    };
    let count = view.items.len();
    if count > 0 {
        if let Some(step) = keys.step {
            let rows = layout.rows_per_page(body.y);
            // The first key shows where the selection is.
            if view.selection_shown {
                view.selection = layout.step(view.selection, count, step, rows);
            }
            view.selection_shown = true;
            view.reveal_selection = true;
        } else if keys.activate && view.selection_shown {
            return Some(view.book_path(&view.items[view.selection.min(count - 1)]));
        }
    }
    let selection = view.selection_shown.then_some(view.selection);
    let reveal = std::mem::take(&mut view.reveal_selection);
    // Below the items: a spinner while a page loads, or what loads the next.
    let has_footer =
        view.description.is_some() && (view.list.pending() || view.next_cursor.is_some());
    let items_height = layout.content_height(count);
    let footer = if has_footer { FOOTER_HEIGHT } else { 0.0 };
    let mut chosen = None;
    let mut load_more = false;
    egui::ScrollArea::vertical()
        .id_salt((
            "catalog_items",
            &view.entry.plugin_id,
            &view.entry.catalog_id,
            as_list,
        ))
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            ui.set_min_size(vec2(ui.available_width(), items_height + footer + 12.0));
            let origin = ui.max_rect().min.to_vec2() + vec2(0.0, 4.0);
            if let Some(selection) = selection.filter(|_| reveal) {
                let rect = layout.cell_rect(selection).translate(origin);
                ui.scroll_to_rect(rect.expand(8.0), None);
            }
            let visible =
                layout.visible_items(count, viewport.top(), viewport.bottom(), OVERSCAN_ROWS);
            for index in visible {
                let item = &view.items[index];
                let rect = layout.cell_rect(index).translate(origin);
                let response = ui.interact(rect, ui.id().with(("item", index)), Sense::CLICK);
                let path = view.book_path(item);
                let state = ItemState {
                    card: CardLook {
                        current: painter.open_book == Some(path.as_path()),
                        selected: selection == Some(index),
                        hovered: response.hovered(),
                    },
                    progress: painter
                        .progress
                        .get(path.to_string_lossy().as_ref())
                        .copied(),
                };
                if as_list {
                    painter.row(ui, rect, item, state);
                } else {
                    painter.cell(ui, rect, item, state);
                }
                if response.clicked() {
                    chosen = Some(path);
                }
                response.on_hover_ui(|ui| {
                    ui.label(&item.title);
                    let details = item_details(item, true, painter.look.i18n).join(" · ");
                    for line in [Some(details), item.subtitle.clone()].into_iter().flatten() {
                        if !line.is_empty() {
                            ui.label(muted(line));
                        }
                    }
                });
            }
            if has_footer && viewport.bottom() >= items_height {
                let rect = Rect::from_min_size(
                    ui.max_rect().min + vec2(0.0, items_height + 12.0),
                    vec2(ui.available_width(), FOOTER_HEIGHT),
                );
                let mut footer = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                load_more = show_footer(&mut footer, view, painter.look.i18n);
            }
        });
    if load_more {
        view.start_list(painter.ctx, true);
    }
    chosen
}

/// Below the last item. Returns whether to load the next page: on its own
/// while recent pages added items, otherwise when the user asks.
fn show_footer(ui: &mut egui::Ui, view: &CatalogView, i18n: I18n) -> bool {
    if view.list.pending() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(muted(i18n.text("catalog.loading")));
        });
        return false;
    }
    if view.error.is_some() || view.next_cursor.is_none() {
        return false;
    }
    if view.empty_pages < MAX_EMPTY_AUTO_PAGES {
        return true;
    }
    ui.button(i18n.text("catalog.load_more")).clicked()
}

#[derive(Clone, Copy)]
struct ItemState {
    card: CardLook,
    progress: Option<Progress>,
}

struct ItemPainter<'a> {
    ctx: &'a egui::Context,
    look: Look,
    plugin_id: String,
    show_thumbnails: bool,
    thumbnails: &'a mut ThumbnailCache,
    progress: &'a HashMap<String, Progress>,
    open_book: Option<&'a Path>,
}

impl ItemPainter<'_> {
    fn picture(&mut self, item: &CatalogItem) -> Result<TextureHandle, String> {
        picture_of(
            self.ctx,
            &self.plugin_id,
            item,
            self.thumbnails,
            self.show_thumbnails,
            self.look.decode,
            self.look.i18n,
        )
    }

    fn cell(&mut self, ui: &egui::Ui, rect: Rect, item: &CatalogItem, state: ItemState) {
        let i18n = self.look.i18n;
        let picture = self.picture(item);
        let texture = picture.as_ref().ok();
        let (area, label) = card::paint_card(ui, rect, CELL_LABEL_HEIGHT, texture, state.card);
        paint_note(ui, area, &picture);
        if let Some(progress) = state.progress {
            paint_progress(ui, area, progress);
        }
        let below = paint_text(ui, label, &item.title, 13.0, theme::TEXT_PRIMARY, 2, true);
        let detail = match state.progress {
            Some(progress) => progress_text(progress, i18n),
            None => {
                let pages = item
                    .page_count_hint
                    .map(|count| i18n.with_vars("catalog.pages", &[("count", count.to_string())]));
                let time = item.time.clone().filter(|text| !text.is_empty());
                let parts: Vec<String> = [pages, time].into_iter().flatten().collect();
                parts.join(" · ")
            }
        };
        let rest = Rect::from_min_max(pos2(label.left(), below + 1.0), label.max);
        paint_text(ui, rest, &detail, 11.5, theme::TEXT_MUTED, 1, true);
    }

    fn row(&mut self, ui: &egui::Ui, rect: Rect, item: &CatalogItem, state: ItemState) {
        let i18n = self.look.i18n;
        card::paint_frame(ui, rect, state.card);
        let area = Rect::from_min_size(rect.min + Vec2::splat(8.0), ROW_PICTURE);
        let picture = self.picture(item);
        card::paint_picture(ui, area, picture.as_ref().ok());
        paint_note(ui, area, &picture);
        if let Some(progress) = state.progress {
            paint_progress(ui, area, progress);
        }
        let mut details = item_details(item, state.progress.is_none(), i18n);
        if let Some(progress) = state.progress {
            details.insert(0, progress_text(progress, i18n));
        }
        let mut text = Rect::from_min_max(
            pos2(area.right() + 12.0, rect.top() + 14.0),
            rect.max - vec2(12.0, 6.0),
        );
        let lines = [
            (item.title.as_str(), 14.0, theme::TEXT_PRIMARY),
            (&details.join(" · "), 12.5, theme::TEXT_MUTED),
            (
                item.subtitle.as_deref().unwrap_or_default(),
                12.5,
                theme::TEXT_MUTED,
            ),
        ];
        for (line, size, color) in lines {
            text.min.y = paint_text(ui, text, line, size, color, 1, false) + 4.0;
        }
    }
}

/// Why there is no picture, where it would be.
fn paint_note(ui: &egui::Ui, area: Rect, picture: &Result<TextureHandle, String>) {
    if let Err(note) = picture {
        ui.painter().text(
            area.center(),
            Align2::CENTER_CENTER,
            note,
            FontId::proportional(12.0),
            theme::TEXT_MUTED,
        );
    }
}

/// How far the book was read, just below its picture.
fn paint_progress(ui: &egui::Ui, picture: Rect, progress: Progress) {
    let track = Rect::from_min_size(
        pos2(picture.left(), picture.bottom() + 3.0),
        vec2(picture.width(), 3.0),
    );
    let done = Rect::from_min_size(track.min, vec2(track.width() * progress.fraction(), 3.0));
    let round = CornerRadius::same(1);
    ui.painter().rect_filled(track, round, theme::INPUT_FILL);
    ui.painter().rect_filled(done, round, theme::SELECT_STROKE);
}

fn progress_text(progress: Progress, i18n: I18n) -> String {
    let word = i18n.text(progress.text_key());
    if progress.finished() {
        word
    } else {
        format!("{} / {} {word}", progress.page, progress.total)
    }
}

/// Text cut off with an ellipsis after `rows`. Returns where it ends.
fn paint_text(
    ui: &egui::Ui,
    rect: Rect,
    text: &str,
    size: f32,
    color: Color32,
    rows: usize,
    centered: bool,
) -> f32 {
    if text.is_empty() || rect.width() <= 0.0 {
        return rect.top();
    }
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat::simple(FontId::proportional(size), color),
    );
    job.wrap = TextWrapping {
        max_width: rect.width(),
        max_rows: rows,
        ..Default::default()
    };
    let x = if centered {
        job.halign = Align::Center;
        rect.center().x
    } else {
        rect.left()
    };
    let galley = ui.painter().layout_job(job);
    let bottom = rect.top() + galley.size().y;
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(pos2(x, rect.top()), galley, color);
    bottom
}

/// The item's picture, or what to say in its place. Asks the plugin for it if
/// it may be shown.
pub(super) fn picture_of(
    ctx: &egui::Context,
    plugin_id: &str,
    item: &CatalogItem,
    thumbnails: &mut ThumbnailCache,
    show_thumbnails: bool,
    decode: DecodeOptions,
    i18n: I18n,
) -> Result<TextureHandle, String> {
    let Some(reference) = item.thumbnail.as_deref() else {
        return Err(String::new());
    };
    if !show_thumbnails {
        return Err(i18n.text("catalog.thumbnail_hidden"));
    }
    let key = ThumbnailKey {
        plugin_id: plugin_id.to_owned(),
        thumbnail: reference.to_owned(),
    };
    match thumbnails.get(ctx, &key, decode) {
        Thumbnail::Ready(texture) => Ok(texture.clone()),
        Thumbnail::Loading => Err(String::new()),
        Thumbnail::Failed => Err("!".to_owned()),
    }
}

fn item_details(item: &CatalogItem, with_pages: bool, i18n: I18n) -> Vec<String> {
    let text = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let pages = item
        .page_count_hint
        .filter(|_| with_pages)
        .map(|count| i18n.with_vars("catalog.pages", &[("count", count.to_string())]));
    [text(&item.author), text(&item.time), pages]
        .into_iter()
        .flatten()
        .collect()
}
