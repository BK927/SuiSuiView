//! A plugin's book list over the whole window, in the look of the thumbnail
//! overview: covers in a grid or rows in columns, with the filters the plugin
//! offers. The app draws everything; the plugin only supplies the content, so
//! every list works and looks the same.
//!
//! Like the overview it replaces the viewer while it is open, and only what the
//! viewport shows is laid out or requested.

use super::thumbnails::{Thumbnail, ThumbnailCache, ThumbnailKey};
use super::{
    entry_label, muted, plugin_locale, select_catalog, CatalogPanel, CatalogView, Progress,
    MAX_EMPTY_AUTO_PAGES,
};
use crate::app::overview::card::{self, CardLook, Fit, Line, PICTURE_RATIO};
use crate::app::overview::grid::{GridLayout, GridStep};
use crate::app::overview::header::{self, Header, CHIP_HEIGHT, HEADER_HEIGHT, MARGIN};
use crate::app::ui::{fonts, icons, theme};
use crate::core::i18n::I18n;
use crate::core::plugin::catalog::{CatalogItem, FilterGroup};
use crate::core::plugin::runtime::CatalogEntry;
use crate::core::worker::DecodeOptions;
use egui::{
    pos2, vec2, Align, Align2, Color32, CornerRadius, Rect, RichText, Sense, TextureHandle, Vec2,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// More options than this go into a drop-down instead of a row of chips.
const MAX_FILTER_CHIPS: usize = 8;
/// The narrowest cover, and the room below it for a title of two lines and a
/// line of details.
const COVER_WIDTH: f32 = 156.0;
const COVER_LABEL: f32 = 67.0;
const COVER_GAP: f32 = 22.0;
const ROW_WIDTH: f32 = 460.0;
const ROW_HEIGHT: f32 = 92.0;
const ROW_GAP: f32 = 14.0;
const FOOTER_HEIGHT: f32 = 48.0;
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
        let outcome = show_header(Header::new(ui, header), ctx, self, look);
        let body = Rect::from_min_max(
            pos2(full.left() + MARGIN, header.bottom() + 13.0),
            // The scroll bar stands in the margin.
            pos2(full.right() - 6.0, full.bottom()),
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

/// The plugin with its lists as tabs, and on the right what changes how they are
/// shown.
fn show_header(
    mut header: Header<'_>,
    ctx: &egui::Context,
    panel: &mut CatalogPanel,
    look: Look,
) -> Option<Outcome> {
    let i18n = look.i18n;
    let mut outcome = None;
    let close = header.icon(icons::DISMISS, &i18n.text("common.close"), false, true);
    if close.clicked() {
        outcome = Some(Outcome::Close);
    }
    header.gap();
    for (as_list, icon, key) in [
        (true, icons::LIST, "catalog.layout.list"),
        (false, icons::GRID, "catalog.layout.grid"),
    ] {
        let active = look.as_list == as_list;
        if header.icon(icon, &i18n.text(key), active, true).clicked() && !active {
            outcome = Some(Outcome::ShowAsList(as_list));
        }
    }
    let view = panel.view.as_mut()?;
    let refresh = i18n.text("catalog.refresh");
    let refresh = header.icon(icons::ARROW_CLOCKWISE, &refresh, false, !view.loading());
    if refresh.clicked() {
        panel.thumbnails.invalidate_pending();
        panel.thumbnails.forget_failures();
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
    let current = view.entry.clone();
    if let Some(entry) = show_lists(&mut header, &panel.entries, &current, i18n) {
        select_catalog(panel, ctx, entry);
    }
    outcome
}

/// The lists of the plugin as tabs, and all lists behind its name when tabs
/// cannot show them. Returns the list that was picked instead of `current`.
fn show_lists(
    header: &mut Header<'_>,
    entries: &[CatalogEntry],
    current: &CatalogEntry,
    i18n: I18n,
) -> Option<CatalogEntry> {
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
            if (all || active) && header.tab(title, active, theme::SELECT_STROKE).clicked() {
                picked = Some(entry.clone());
            }
        }
    }
    picked.filter(|entry| entry != current)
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
        ui.spacing_mut().item_spacing = vec2(2.0, 6.0);
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                ui.add_space(20.0);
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
            if header::chip(ui, &option.label, active).clicked() && !active {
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
    // The body reaches into the right margin.
    let width = body.x - MARGIN + 6.0;
    let layout = if as_list {
        GridLayout::new(width, ROW_WIDTH, |_| ROW_HEIGHT, ROW_GAP, false)
    } else {
        let height = |width: f32| width * PICTURE_RATIO + COVER_LABEL;
        GridLayout::new(width, COVER_WIDTH, height, COVER_GAP, false)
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
            let origin = ui.max_rect().min.to_vec2() + vec2(0.0, TOP_ROOM);
            if let Some(selection) = selection.filter(|_| reveal) {
                let rect = layout.cell_rect(selection).translate(origin);
                ui.scroll_to_rect(rect.expand(TOP_ROOM), None);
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
                        hover: card::hover(ui, &response),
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
        let place = vec2(rect.width(), rect.width() * PICTURE_RATIO);
        let place = Rect::from_min_size(rect.min, place);
        let texture = picture.as_ref().ok();
        card::paint_picture(ui, place, texture, Fit::Cover, 8, state.card);
        paint_note(ui, place, &picture);
        if let Some(progress) = state.progress {
            paint_progress(ui, place, 8.0, progress);
        }
        let mut below = Rect::from_min_max(place.left_bottom() + vec2(0.0, 10.0), rect.max);
        let title = line(fonts::bold(13.5), theme::TEXT_PRIMARY, 2);
        below.min.y += card::paint_text(ui, below, &item.title, title).y + 3.0;

        let time = item.time.clone().unwrap_or_default();
        let (left, color, right) = match state.progress {
            Some(progress) => (
                progress_text(progress, i18n),
                theme::SELECT_TEXT,
                String::new(),
            ),
            None => match item.page_count_hint {
                Some(count) => (pages_text(count, i18n), theme::TEXT_MUTED, time),
                None => (time, theme::TEXT_MUTED, String::new()),
            },
        };
        let details = |color| line(fonts::text(12.0), color, 1);
        let taken = card::paint_text(ui, below, &left, details(color)).x;
        // What is left of the line, so the two never run into each other.
        below.min.x += taken + 8.0;
        let right_line = Line {
            align: Align::Max,
            ..details(theme::TEXT_MUTED)
        };
        card::paint_text(ui, below, &right, right_line);
    }

    fn row(&mut self, ui: &egui::Ui, rect: Rect, item: &CatalogItem, state: ItemState) {
        let i18n = self.look.i18n;
        let ground = theme::INPUT_FILL.lerp_to_gamma(theme::CONTROL_FILL, state.card.hover);
        let round = CornerRadius::same(10);
        ui.painter().rect_filled(rect, round, ground);
        card::paint_rings(ui, rect, 10, state.card);
        let height = rect.height() - 16.0;
        let place = Rect::from_min_size(
            rect.min + Vec2::splat(8.0),
            vec2(height / PICTURE_RATIO, height),
        );
        let picture = self.picture(item);
        let texture = picture.as_ref().ok();
        card::paint_picture(ui, place, texture, Fit::Cover, 5, CardLook::default());
        paint_note(ui, place, &picture);

        let mut text = Rect::from_min_max(
            pos2(place.right() + 16.0, rect.top() + 13.0),
            rect.max - vec2(16.0, 0.0),
        );
        let title = line(fonts::bold(14.0), theme::TEXT_PRIMARY, 1);
        text.min.y += card::paint_text(ui, text, &item.title, title).y + 3.0;
        let muted = || line(fonts::text(12.5), theme::TEXT_MUTED, 1);
        let mut details = item_details(item, state.progress.is_none(), i18n);
        if let Some(progress) = state.progress {
            details.insert(0, progress_text(progress, i18n));
        }
        text.min.y += card::paint_text(ui, text, &details.join(" · "), muted()).y + 2.0;
        match state.progress {
            Some(progress) => {
                let left = pos2(text.left(), rect.bottom() - 19.0);
                paint_bar(ui, left, text.width(), theme::CONTROL_FILL, progress);
            }
            None => {
                let subtitle = item.subtitle.as_deref().unwrap_or_default();
                card::paint_text(ui, text, subtitle, muted());
            }
        }
    }
}

fn line(font: egui::FontId, color: Color32, rows: usize) -> Line {
    Line {
        font,
        color,
        rows,
        align: Align::Min,
    }
}

/// Why there is no picture, where it would be.
fn paint_note(ui: &egui::Ui, area: Rect, picture: &Result<TextureHandle, String>) {
    if let Err(note) = picture {
        ui.painter().text(
            area.center(),
            Align2::CENTER_CENTER,
            note,
            fonts::text(12.0),
            theme::TEXT_MUTED,
        );
    }
}

/// How far the book was read, on the lower edge of its cover.
fn paint_progress(ui: &egui::Ui, cover: Rect, round: f32, progress: Progress) {
    if progress.finished() {
        let center = cover.max - Vec2::splat(19.0);
        ui.painter()
            .circle_filled(center, 11.0, theme::SELECT_STROKE);
        ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            icons::CHECKMARK_FILLED,
            icons::icon_font(icons::IconStyle::Filled, 14.0),
            theme::VIEWER_BG,
        );
        return;
    }
    card::paint_shade(ui, cover, cover.height() * 0.3, round);
    let track = Color32::WHITE.gamma_multiply(0.3);
    let left = pos2(cover.left() + 10.0, cover.bottom() - 13.0);
    paint_bar(ui, left, cover.width() - 20.0, track, progress);
}

fn paint_bar(ui: &egui::Ui, left: egui::Pos2, width: f32, track: Color32, progress: Progress) {
    let bar = |part: f32| Rect::from_min_size(left, vec2((width * part).max(3.0), 3.0));
    let round = CornerRadius::same(1);
    ui.painter().rect_filled(bar(1.0), round, track);
    ui.painter()
        .rect_filled(bar(progress.fraction()), round, theme::SELECT_STROKE);
}

fn progress_text(progress: Progress, i18n: I18n) -> String {
    let word = i18n.text(progress.text_key());
    if progress.finished() {
        word
    } else {
        format!("{} / {} {word}", progress.page, progress.total)
    }
}

fn pages_text(count: u32, i18n: I18n) -> String {
    i18n.with_vars("catalog.pages", &[("count", count.to_string())])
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
        .map(|count| pages_text(count, i18n));
    [text(&item.author), text(&item.time), pages]
        .into_iter()
        .flatten()
        .collect()
}
