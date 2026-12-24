//! A plugin's book list over the whole window: covers in a grid or rows in a
//! list, with the filters the plugin offers. The app draws everything; the
//! plugin only supplies the content, so every list works the same way.
//!
//! Like the thumbnail overview it replaces the viewer while it is open, and
//! only what the viewport shows is laid out or requested.

use super::thumbnails::{Thumbnail, ThumbnailCache, ThumbnailKey};
use super::{
    entry_label, muted, select_catalog, CatalogPanel, CatalogView, Progress, MAX_EMPTY_AUTO_PAGES,
};
use crate::app::overview::grid::{GridLayout, GridStep};
use crate::app::ui::{icons, theme};
use crate::core::i18n::I18n;
use crate::core::plugin::catalog::{CatalogItem, FilterGroup};
use crate::core::worker::DecodeOptions;
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, StrokeKind,
    TextFormat, Vec2,
};
use std::collections::HashMap;
use std::path::PathBuf;

const MARGIN: f32 = 20.0;
const CELL_SIZE: Vec2 = vec2(156.0, 278.0);
const COVER_HEIGHT: f32 = 214.0;
const CELL_GAP: f32 = 16.0;
const ROW_HEIGHT: f32 = 108.0;
const ROW_GAP: f32 = 6.0;
const ROW_THUMBNAIL: Vec2 = vec2(76.0, 100.0);
const FOOTER_HEIGHT: f32 = 48.0;
/// Room for the scroll bar beside the items.
const SCROLL_BAR: f32 = 14.0;
/// Rows laid out beyond the viewport, so short scrolls find them ready.
const OVERSCAN_ROWS: usize = 1;
/// More options than this go into a drop-down instead of a row of chips.
const MAX_FILTER_CHIPS: usize = 8;

#[derive(Clone, Copy)]
pub(super) struct Look {
    pub(super) i18n: I18n,
    pub(super) decode: DecodeOptions,
    /// A book is open behind the list, so closing goes back to it.
    pub(super) has_book: bool,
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
        let mut ui =
            ui.new_child(egui::UiBuilder::new().max_rect(full.shrink2(vec2(MARGIN, 10.0))));
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        let outcome = show_header(&mut ui, ctx, self, look);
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
        };
        let chosen = show_items(&mut ui, view, &mut painter, keys);
        outcome.or_else(|| chosen.map(Outcome::Open))
    }
}

fn show_header(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    panel: &mut CatalogPanel,
    look: Look,
) -> Option<Outcome> {
    let i18n = look.i18n;
    let mut outcome = None;
    let mut selected = None;
    ui.horizontal(|ui| {
        let back = if look.has_book {
            "catalog.back"
        } else {
            "common.close"
        };
        if ui
            .button(icons::icon_text(icons::CHEVRON_LEFT, &i18n.text(back)))
            .clicked()
        {
            outcome = Some(Outcome::Close);
        }
        let current = panel.view.as_ref().map(|view| &view.entry);
        let current_label = current.map_or_else(String::new, |entry| entry_label(entry, i18n));
        if panel.entries.len() > 1 {
            egui::ComboBox::from_id_salt("catalog_select")
                .selected_text(current_label)
                .show_ui(ui, |ui| {
                    for entry in &panel.entries {
                        let is_current = current == Some(entry);
                        let label = entry_label(entry, i18n);
                        if ui.selectable_label(is_current, label).clicked() && !is_current {
                            selected = Some(entry.clone());
                        }
                    }
                });
        } else {
            ui.label(
                RichText::new(current_label)
                    .size(16.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for (as_list, key) in [
                (true, "catalog.layout.list"),
                (false, "catalog.layout.grid"),
            ] {
                let label = ui.selectable_label(look.as_list == as_list, i18n.text(key));
                if label.clicked() && look.as_list != as_list {
                    outcome = Some(Outcome::ShowAsList(as_list));
                }
            }
            let Some(view) = panel.view.as_mut() else {
                return;
            };
            ui.separator();
            let refresh = egui::Button::new(i18n.text("catalog.refresh"));
            if ui.add_enabled(!view.loading(), refresh).clicked() {
                panel.thumbnails.invalidate_pending();
                panel.thumbnails.forget_failures();
                view.start_describe(ctx);
            }
            if view.entry.content_warning {
                let plugin_id = view.entry.plugin_id.clone();
                let mut shown = panel.revealed.contains(&plugin_id);
                if ui
                    .checkbox(&mut shown, i18n.text("catalog.show_thumbnails"))
                    .changed()
                {
                    if shown {
                        panel.revealed.insert(plugin_id);
                    } else {
                        panel.revealed.remove(&plugin_id);
                        panel.thumbnails.invalidate_pending();
                    }
                }
            }
        });
    });
    if let Some(entry) = selected {
        select_catalog(panel, ctx, entry);
    }
    outcome
}

fn show_filters(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    view: &mut CatalogView,
    thumbnails: &mut ThumbnailCache,
) {
    let Some(description) = view.description.as_ref() else {
        return;
    };
    let mut chosen: Option<(String, String)> = None;
    for group in &description.filters {
        let current = view.filters.get(&group.id).cloned().unwrap_or_default();
        if let Some(option) = show_filter_group(ui, group, &current) {
            chosen = Some((group.id.clone(), option));
        }
    }
    if let Some((group, option)) = chosen {
        view.filters.insert(group, option);
        thumbnails.invalidate_pending();
        view.start_list(ctx, false);
    }
}

/// Returns the option that was picked instead of the current one.
fn show_filter_group(ui: &mut egui::Ui, group: &FilterGroup, current: &str) -> Option<String> {
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(muted(group.label.clone()));
        if group.options.len() <= MAX_FILTER_CHIPS {
            for option in &group.options {
                let label = ui.selectable_label(option.id == current, &option.label);
                if label.clicked() && option.id != current {
                    picked = Some(option.id.clone());
                }
            }
            return;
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
        GridLayout::new(width, vec2(width, ROW_HEIGHT), ROW_GAP, false)
    } else {
        GridLayout::new(width, CELL_SIZE, CELL_GAP, false)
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
                    hovered: response.hovered(),
                    selected: selection == Some(index),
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
                    let details = item_details(item, painter.look.i18n);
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
    hovered: bool,
    selected: bool,
    progress: Option<Progress>,
}

/// How a picture fills its box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fit {
    /// All of it, with space around.
    Inside,
    /// Edge to edge; tall pictures show their top.
    Cover,
}

struct ItemPainter<'a> {
    ctx: &'a egui::Context,
    look: Look,
    plugin_id: String,
    show_thumbnails: bool,
    thumbnails: &'a mut ThumbnailCache,
    progress: &'a HashMap<String, Progress>,
}

impl ItemPainter<'_> {
    fn thumbnail(&mut self, ui: &egui::Ui, rect: Rect, item: &CatalogItem, fit: Fit) {
        paint_thumbnail(
            ui,
            self.ctx,
            rect,
            fit,
            &self.plugin_id,
            item,
            self.thumbnails,
            self.show_thumbnails,
            self.look.decode,
            self.look.i18n,
        );
    }

    fn cell(&mut self, ui: &egui::Ui, rect: Rect, item: &CatalogItem, state: ItemState) {
        let i18n = self.look.i18n;
        paint_background(ui, rect, state);
        let cover = Rect::from_min_size(rect.min, vec2(rect.width(), COVER_HEIGHT));
        self.thumbnail(ui, cover, item, Fit::Cover);
        let pages = match state.progress {
            Some(progress) if !progress.finished() => {
                Some(format!("{} / {}", progress.page, progress.total))
            }
            _ => item
                .page_count_hint
                .map(|count| i18n.with_vars("catalog.pages", &[("count", count.to_string())])),
        };
        if let Some(pages) = pages {
            paint_badge(ui, cover, &pages);
        }
        if let Some(progress) = state.progress {
            let done = cover.width() * progress.fraction();
            let bar =
                Rect::from_min_size(pos2(cover.left(), cover.bottom() - 3.0), vec2(done, 3.0));
            ui.painter().rect_filled(bar, 0.0, theme::SELECT_STROKE);
        }
        let text = Rect::from_min_max(
            pos2(rect.left() + 4.0, cover.bottom() + 5.0),
            rect.max - vec2(4.0, 2.0),
        );
        let title = paint_text(ui, text, &item.title, 13.0, theme::TEXT_PRIMARY, 2);
        let detail = state.progress.map_or_else(
            || {
                let time = item.time.clone().filter(|text| !text.is_empty());
                time.or_else(|| item.author.clone()).unwrap_or_default()
            },
            |progress| i18n.text(progress.text_key()),
        );
        let below = Rect::from_min_max(pos2(text.left(), title + 2.0), text.max);
        paint_text(ui, below, &detail, 12.0, theme::TEXT_MUTED, 1);
    }

    fn row(&mut self, ui: &egui::Ui, rect: Rect, item: &CatalogItem, state: ItemState) {
        let i18n = self.look.i18n;
        paint_background(ui, rect, state);
        let thumbnail = Rect::from_min_size(
            rect.min + vec2(6.0, (rect.height() - ROW_THUMBNAIL.y) / 2.0),
            ROW_THUMBNAIL,
        );
        self.thumbnail(ui, thumbnail, item, Fit::Inside);
        let text = Rect::from_min_max(
            pos2(thumbnail.right() + 12.0, rect.top() + 9.0),
            rect.max - vec2(10.0, 8.0),
        );
        let next = paint_text(ui, text, &item.title, 14.0, theme::TEXT_PRIMARY, 1);
        let mut details = item_details(item, i18n);
        if let Some(progress) = state.progress {
            let read = format!(
                "{} {} / {}",
                i18n.text(progress.text_key()),
                progress.page,
                progress.total
            );
            details = if details.is_empty() {
                read
            } else {
                format!("{read} · {details}")
            };
        }
        let below = Rect::from_min_max(pos2(text.left(), next + 3.0), text.max);
        let next = paint_text(ui, below, &details, 12.5, theme::TEXT_MUTED, 1);
        let below = Rect::from_min_max(pos2(text.left(), next + 3.0), text.max);
        let subtitle = item.subtitle.as_deref().unwrap_or_default();
        paint_text(ui, below, subtitle, 12.5, theme::TEXT_MUTED, 2);
    }
}

fn paint_background(ui: &egui::Ui, rect: Rect, state: ItemState) {
    if state.hovered || state.selected {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), theme::ROW_FILL);
    }
    if state.selected {
        ui.painter().rect_stroke(
            rect.expand(3.0),
            CornerRadius::same(8),
            Stroke::new(2.0_f32, theme::SELECT_STROKE),
            StrokeKind::Inside,
        );
    }
}

fn paint_badge(ui: &egui::Ui, cover: Rect, text: &str) {
    let painter = ui.painter();
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        FontId::proportional(11.5),
        theme::TEXT_PRIMARY,
    );
    let size = galley.size() + vec2(12.0, 4.0);
    let rect = Rect::from_min_size(cover.max - size - vec2(6.0, 8.0), size);
    painter.rect_filled(rect, CornerRadius::same(4), Color32::from_black_alpha(190));
    painter.galley(rect.min + vec2(6.0, 2.0), galley, theme::TEXT_PRIMARY);
}

/// Text cut off with an ellipsis after `rows`. Returns where it ends.
fn paint_text(
    ui: &egui::Ui,
    rect: Rect,
    text: &str,
    size: f32,
    color: Color32,
    rows: usize,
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
    let galley = ui.painter().layout_job(job);
    let bottom = rect.top() + galley.size().y;
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(rect.min, galley, color);
    bottom
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_thumbnail(
    ui: &egui::Ui,
    ctx: &egui::Context,
    rect: Rect,
    fit: Fit,
    plugin_id: &str,
    item: &CatalogItem,
    thumbnails: &mut ThumbnailCache,
    show_thumbnails: bool,
    decode: DecodeOptions,
    i18n: I18n,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(5), theme::INPUT_FILL);
    let placeholder = |text: String| {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(12.0),
            theme::TEXT_MUTED,
        );
    };
    let Some(reference) = item.thumbnail.as_deref() else {
        return;
    };
    if !show_thumbnails {
        placeholder(i18n.text("catalog.thumbnail_hidden"));
        return;
    }
    let key = ThumbnailKey {
        plugin_id: plugin_id.to_owned(),
        thumbnail: reference.to_owned(),
    };
    match thumbnails.get(ctx, &key, decode) {
        Thumbnail::Ready(texture) => {
            let (target, uv) = placed(texture.size_vec2(), rect, fit);
            egui::Image::new((texture.id(), texture.size_vec2()))
                .uv(uv)
                .corner_radius(CornerRadius::same(5))
                .paint_at(ui, target);
        }
        Thumbnail::Loading => placeholder("…".to_owned()),
        Thumbnail::Failed => placeholder("×".to_owned()),
    }
}

/// Where a picture of `size` goes and which part of it is shown.
fn placed(size: Vec2, rect: Rect, fit: Fit) -> (Rect, Rect) {
    let (x, y) = (rect.width() / size.x, rect.height() / size.y);
    match fit {
        Fit::Inside => (
            Rect::from_center_size(rect.center(), size * x.min(y)),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        ),
        Fit::Cover => {
            let shown = rect.size() / (size * x.max(y));
            let left = (1.0 - shown.x) / 2.0;
            let uv = Rect::from_min_size(pos2(left, 0.0), shown);
            (rect, uv)
        }
    }
}

fn item_details(item: &CatalogItem, i18n: I18n) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(author) = item.author.as_deref().filter(|text| !text.is_empty()) {
        parts.push(author.to_owned());
    }
    if let Some(time) = item.time.as_deref().filter(|text| !text.is_empty()) {
        parts.push(time.to_owned());
    }
    if let Some(count) = item.page_count_hint {
        parts.push(i18n.with_vars("catalog.pages", &[("count", count.to_string())]));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cover_fills_its_box_and_keeps_the_top_of_tall_pictures() {
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(100.0, 140.0));
        let (target, uv) = placed(vec2(100.0, 1000.0), rect, Fit::Cover);
        assert_eq!(target, rect);
        assert_eq!((uv.min, uv.max), (pos2(0.0, 0.0), pos2(1.0, 0.14)));
        let (target, uv) = placed(vec2(400.0, 140.0), rect, Fit::Cover);
        assert_eq!(target, rect);
        assert_eq!((uv.min, uv.max), (pos2(0.375, 0.0), pos2(0.625, 1.0)));
        let (target, _) = placed(vec2(400.0, 140.0), rect, Fit::Inside);
        assert_eq!(target.size(), vec2(100.0, 35.0));
    }
}
