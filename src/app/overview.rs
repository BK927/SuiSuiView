//! Thumbnail overview: a full-window grid of the open book's pages, with a
//! second tab for the books beside it in its folder.
//!
//! Thumbnails decode on the overview's own thread at a small size, never on
//! the UI thread and never in the page worker's queue, so page turns do not
//! wait for them. Only the cells the scroll viewport shows are requested, and
//! finished thumbnails stay in a texture cache with a byte budget. The grid,
//! its selection and its cache belong to the open book and live in
//! [`OverviewSession`] inside the `ReaderSession`, so a book switch drops
//! them; the decode thread is app state. While the overview is open it
//! replaces the viewer, which is not painted.

mod cache;
pub(in crate::app) mod grid;
mod worker;

use super::commands::{collect_keyboard_actions, AppCommand, KeyboardAction};
use super::ui::{icons, theme};
use super::{SuiSuiViewApp, ViewMode};
use crate::core::i18n::I18n;
use crate::core::source::PageId;
use crate::core::state::ReadingDirection;
use crate::core::worker::NavigationDirection;
use cache::ByteBudgetCache;
use egui::{
    vec2, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Vec2,
};
use grid::{GridLayout, GridStep};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use worker::{OverviewCommand, OverviewEvent, ThumbRequest, ThumbSource};

pub(in crate::app) use worker::OverviewWorker;

/// Texture bytes one book's thumbnails may keep while the overview is open:
/// about 200 pages.
const THUMB_CACHE_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// What stays after it closes: about the last screen of thumbnails, so a
/// reopen starts filled without keeping the whole grid in memory.
const CLOSED_THUMB_CACHE_BUDGET_BYTES: usize = 8 * 1024 * 1024;
/// Uploads per frame, so a burst of finished thumbnails cannot stall a frame.
const MAX_THUMB_UPLOADS_PER_FRAME: usize = 6;
const MAX_OVERVIEW_EVENTS_PER_FRAME: usize = 32;
const CELL_SIZE: Vec2 = vec2(150.0, 236.0);
const LABEL_HEIGHT: f32 = 24.0;
const CELL_GAP: f32 = 14.0;
const GRID_MARGIN: f32 = 20.0;
const HEADER_HEIGHT: f32 = 48.0;
/// Rows requested beyond the viewport, so short scrolls find them ready.
const OVERSCAN_ROWS: usize = 1;

/// Tells a session's replies from an earlier session's after a book switch.
static NEXT_OVERVIEW_TOKEN: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(in crate::app) enum ThumbKey {
    Page(PageId),
    Book(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum OverviewTab {
    #[default]
    Pages,
    Books,
}

enum BookList {
    NotRequested,
    Loading,
    Ready {
        books: Vec<PathBuf>,
        current: Option<usize>,
    },
    Unavailable,
}

/// The overview of one book. Lives in the `ReaderSession`.
pub(in crate::app) struct OverviewSession {
    open: bool,
    tab: OverviewTab,
    /// 0 until the overview first opens for this book.
    token: u64,
    /// The pass that opened it: its key events (the shortcut, Enter) were
    /// meant for the viewer and must not act on the grid as well.
    opened_pass: Option<u64>,
    page_selection: usize,
    book_selection: usize,
    /// Scroll the selection into view on the next frame (centred on open).
    reveal: Option<Option<egui::Align>>,
    thumbs: ByteBudgetCache<ThumbKey, TextureHandle>,
    pending: HashSet<ThumbKey>,
    failed: HashSet<ThumbKey>,
    books: BookList,
    last_want: Vec<ThumbKey>,
}

impl Default for OverviewSession {
    fn default() -> Self {
        Self {
            open: false,
            tab: OverviewTab::Pages,
            token: 0,
            opened_pass: None,
            page_selection: 0,
            book_selection: 0,
            reveal: None,
            thumbs: ByteBudgetCache::new(THUMB_CACHE_BUDGET_BYTES),
            pending: HashSet::new(),
            failed: HashSet::new(),
            books: BookList::NotRequested,
            last_want: Vec::new(),
        }
    }
}

impl OverviewSession {
    pub(in crate::app) fn is_open(&self) -> bool {
        self.open
    }

    fn selection(&self) -> usize {
        match self.tab {
            OverviewTab::Pages => self.page_selection,
            OverviewTab::Books => self.book_selection,
        }
    }

    fn set_selection(&mut self, index: usize) {
        match self.tab {
            OverviewTab::Pages => self.page_selection = index,
            OverviewTab::Books => self.book_selection = index,
        }
    }
}

/// Keys the overview handles itself while it is open.
#[derive(Default)]
struct OverviewKeys {
    step: Option<GridStep>,
    activate: bool,
    switch_tab: bool,
    close: bool,
}

#[derive(Clone, Copy)]
struct CellLook {
    current: bool,
    selected: bool,
    hovered: bool,
    failed: bool,
}

impl SuiSuiViewApp {
    pub(in crate::app) fn toggle_overview(&mut self) {
        if self.session.overview.open {
            self.close_overview();
        } else {
            self.open_overview();
        }
    }

    fn open_overview(&mut self) {
        let Some(page_count) = self.session.source.as_ref().map(|s| s.page_count()) else {
            self.notify(self.i18n().text("status.no_current_book"));
            return;
        };
        if self.overview_worker.is_none() {
            self.overview_worker = OverviewWorker::start(self.egui_ctx.clone());
        }
        if self.bookmark_popover_open {
            self.close_bookmark_popover();
        }
        self.session.edge_prompt = None;
        let current_page = self.session.current_page;
        let overview = &mut self.session.overview;
        // Issue a fresh request token on every open so the worker drops its
        // recently-delivered set (evicted UI thumbnails can be re-requested)
        // and any late reply from a prior open is ignored, while keeping UI
        // textures still retained inside the closed cache budget.
        overview.token = NEXT_OVERVIEW_TOKEN.fetch_add(1, Ordering::Relaxed);
        overview.open = true;
        overview.thumbs.set_budget(THUMB_CACHE_BUDGET_BYTES);
        overview.opened_pass = Some(self.egui_ctx.cumulative_pass_nr());
        overview.tab = OverviewTab::Pages;
        overview.page_selection = current_page.min(page_count.saturating_sub(1));
        overview.reveal = Some(Some(egui::Align::Center));
        overview.last_want.clear();
        self.egui_ctx.request_repaint();
    }

    pub(in crate::app) fn close_overview(&mut self) {
        let overview = &mut self.session.overview;
        if !overview.open {
            return;
        }
        overview.open = false;
        overview.thumbs.set_budget(CLOSED_THUMB_CACHE_BUDGET_BYTES);
        overview.last_want.clear();
        overview.pending.clear();
        // `OverviewCommand::Release` cancels an in-flight folder listing on the
        // worker, so reset `Loading` back to `NotRequested` (keep `Ready`).
        if matches!(overview.books, BookList::Loading) {
            overview.books = BookList::NotRequested;
        }
        if let Some(worker) = self.overview_worker.as_ref() {
            worker.send(OverviewCommand::Release);
        }
        self.egui_ctx.request_repaint();
    }

    pub(in crate::app) fn drain_overview_events(&mut self, ctx: &egui::Context) {
        let Some(worker) = self.overview_worker.as_ref() else {
            return;
        };
        let overview = &mut self.session.overview;
        let mut uploads = 0;
        let mut processed = 0;
        while uploads < MAX_THUMB_UPLOADS_PER_FRAME && processed < MAX_OVERVIEW_EVENTS_PER_FRAME {
            let Ok(event) = worker.events.try_recv() else {
                return;
            };
            processed += 1;
            match event {
                OverviewEvent::Thumb { token, key, image } => {
                    if token != overview.token {
                        continue;
                    }
                    overview.pending.remove(&key);
                    match image {
                        Some(image) => {
                            let bytes = image.pixels.len() * 4;
                            let texture =
                                ctx.load_texture("overview-thumb", image, TextureOptions::LINEAR);
                            overview.thumbs.insert(key, texture, bytes);
                            uploads += 1;
                        }
                        None => {
                            overview.failed.insert(key);
                        }
                    }
                }
                OverviewEvent::Books { token, books } => {
                    if token != overview.token {
                        continue;
                    }
                    overview.books = match books {
                        Some((books, current)) => {
                            overview.book_selection = current.unwrap_or(0);
                            if overview.tab == OverviewTab::Books {
                                overview.reveal = Some(Some(egui::Align::Center));
                            }
                            BookList::Ready { books, current }
                        }
                        None => BookList::Unavailable,
                    };
                }
            }
        }
        // Stopped at a per-frame limit: the rest waits for the next frame.
        ctx.request_repaint();
    }

    fn request_overview_books(&mut self) {
        if !matches!(self.session.overview.books, BookList::NotRequested) {
            return;
        }
        let current = self
            .current_book_reference_path()
            .filter(|path| !crate::core::plugin::locator::is_virtual_book_path(path));
        let (Some(current), Some(worker)) = (current, self.overview_worker.as_ref()) else {
            self.session.overview.books = BookList::Unavailable;
            return;
        };
        worker.send(OverviewCommand::ListBooks {
            token: self.session.overview.token,
            current,
        });
        self.session.overview.books = BookList::Loading;
    }

    fn overview_keys(&self, ctx: &egui::Context) -> OverviewKeys {
        ctx.input(|input| {
            let mut keys = OverviewKeys::default();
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
                    egui::Key::Tab => keys.switch_tab = true,
                    _ => {}
                }
            }
            // The overview's own shortcut closes it again.
            keys.close = collect_keyboard_actions(input, &self.settings)
                .iter()
                .any(|action| {
                    matches!(
                        action,
                        KeyboardAction::Command {
                            command: AppCommand::ToggleOverview,
                            ..
                        }
                    )
                });
            keys
        })
    }

    /// Draws the overview in place of the viewer.
    pub(in crate::app) fn show_overview(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(source) = self.session.source.clone() else {
            self.close_overview();
            return;
        };
        let i18n = self.i18n();
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, theme::VIEWER_BG);

        let keys = if self.session.overview.opened_pass == Some(ctx.cumulative_pass_nr()) {
            OverviewKeys::default()
        } else {
            self.overview_keys(ctx)
        };
        if keys.close {
            self.close_overview();
            return;
        }
        if keys.switch_tab {
            self.switch_overview_tab(match self.session.overview.tab {
                OverviewTab::Pages => OverviewTab::Books,
                OverviewTab::Books => OverviewTab::Pages,
            });
        }

        let header = Rect::from_min_size(full.min, vec2(full.width(), HEADER_HEIGHT));
        if let Some(tab) = self.paint_overview_header(ui, header, i18n) {
            self.switch_overview_tab(tab);
        }
        if !self.session.overview.open {
            return;
        }

        let tab = self.session.overview.tab;
        let (count, mirrored) = match tab {
            OverviewTab::Pages => (
                source.page_count(),
                self.reading_direction == ReadingDirection::RightToLeft,
            ),
            OverviewTab::Books => (
                match &self.session.overview.books {
                    BookList::Ready { books, .. } => books.len(),
                    _ => 0,
                },
                false,
            ),
        };
        let body = Rect::from_min_max(
            egui::pos2(full.left() + GRID_MARGIN, header.bottom()),
            egui::pos2(full.right() - GRID_MARGIN, full.bottom()),
        );
        if count == 0 {
            if let Some(message) = self.overview_empty_message(i18n) {
                ui.painter().text(
                    body.center(),
                    Align2::CENTER_CENTER,
                    message,
                    FontId::proportional(16.0),
                    theme::TEXT_MUTED,
                );
            }
            return;
        }

        let layout = GridLayout::new(body.width() - 12.0, CELL_SIZE, CELL_GAP, mirrored);
        let page_rows = layout.rows_per_page(body.height());
        if let Some(step) = keys.step {
            let overview = &mut self.session.overview;
            let next = layout.step(overview.selection(), count, step, page_rows);
            overview.set_selection(next);
            overview.reveal = Some(None);
        }
        if keys.activate {
            let selection = self.session.overview.selection();
            self.activate_overview_item(selection);
            return;
        }

        let current = self.overview_current_indices();
        let mut activated = None;
        let mut want = Vec::new();
        let reveal = self.session.overview.reveal.take();
        let selection = self.session.overview.selection().min(count - 1);
        let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
        egui::ScrollArea::vertical()
            .id_salt(("overview", tab == OverviewTab::Books))
            .auto_shrink([false, false])
            .show_viewport(&mut body_ui, |ui, viewport| {
                ui.set_min_size(vec2(
                    ui.available_width(),
                    layout.content_height(count) + 16.0,
                ));
                let origin = ui.max_rect().min + vec2(0.0, 8.0);
                if let Some(align) = reveal {
                    let rect = layout.cell_rect(selection).translate(origin.to_vec2());
                    ui.scroll_to_rect(rect.expand(8.0), align);
                }
                let visible = layout.visible_items(
                    count,
                    viewport.top() - 8.0,
                    viewport.bottom(),
                    OVERSCAN_ROWS,
                );
                for index in visible {
                    let rect = layout.cell_rect(index).translate(origin.to_vec2());
                    let response = ui.interact(rect, ui.id().with(("cell", index)), Sense::CLICK);
                    if response.clicked() {
                        activated = Some(index);
                    }
                    let (key, label, tooltip) = match self.overview_cell(&source, tab, index) {
                        Some(cell) => cell,
                        None => continue,
                    };
                    let overview = &mut self.session.overview;
                    let texture = overview.thumbs.get(&key).cloned();
                    let failed = overview.failed.contains(&key);
                    if texture.is_none() && !failed {
                        want.push((key.clone(), index));
                    }
                    let look = CellLook {
                        current: current.contains(&index),
                        selected: index == selection,
                        hovered: response.hovered(),
                        failed,
                    };
                    paint_cell(ui, rect, texture.as_ref(), look, &label);
                    if let Some(tooltip) = tooltip {
                        response.on_hover_text(tooltip);
                    }
                }
            });

        self.request_overview_thumbs(&source, tab, want);
        if let Some(index) = activated {
            self.activate_overview_item(index);
        }
    }

    fn switch_overview_tab(&mut self, tab: OverviewTab) {
        if self.session.overview.tab == tab {
            return;
        }
        self.session.overview.tab = tab;
        self.session.overview.reveal = Some(Some(egui::Align::Center));
        self.session.overview.last_want.clear();
        if tab == OverviewTab::Books {
            self.request_overview_books();
        }
    }

    /// The tab strip, the item count and a close button. Returns a clicked tab.
    fn paint_overview_header(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        i18n: I18n,
    ) -> Option<OverviewTab> {
        let painter = ui.painter().clone();
        let mut x = rect.left() + GRID_MARGIN;
        let mut clicked = None;
        for (tab, label) in [
            (OverviewTab::Pages, i18n.text("overview.tab.pages")),
            (OverviewTab::Books, i18n.text("overview.tab.books")),
        ] {
            let galley =
                painter.layout_no_wrap(label, FontId::proportional(15.0), theme::TEXT_PRIMARY);
            let tab_rect = Rect::from_min_size(
                egui::pos2(x, rect.center().y - 15.0),
                vec2(galley.size().x + 24.0, 30.0),
            );
            let response = ui.interact(
                tab_rect,
                ui.id().with(("overview_tab", tab == OverviewTab::Books)),
                Sense::CLICK,
            );
            let active = self.session.overview.tab == tab;
            let fill = if active {
                theme::CONTROL_FILL_ACTIVE
            } else if response.hovered() {
                theme::CONTROL_FILL_HOVER
            } else {
                theme::CONTROL_FILL
            };
            painter.rect_filled(tab_rect, CornerRadius::same(6), fill);
            painter.galley(
                tab_rect.center() - galley.size() * 0.5,
                galley,
                theme::TEXT_PRIMARY,
            );
            if response.clicked() {
                clicked = Some(tab);
            }
            x = tab_rect.right() + 8.0;
        }

        let close_rect = Rect::from_center_size(
            egui::pos2(rect.right() - GRID_MARGIN - 15.0, rect.center().y),
            vec2(30.0, 30.0),
        );
        let close = ui.interact(close_rect, ui.id().with("overview_close"), Sense::CLICK);
        if close.hovered() {
            painter.rect_filled(close_rect, CornerRadius::same(6), theme::CONTROL_FILL_HOVER);
        }
        painter.text(
            close_rect.center(),
            Align2::CENTER_CENTER,
            icons::DISMISS,
            icons::icon_font(icons::IconStyle::Regular, 18.0),
            theme::TEXT_PRIMARY,
        );
        let close_clicked = close.on_hover_text(i18n.text("overview.close")).clicked();
        painter.text(
            egui::pos2(close_rect.left() - 12.0, rect.center().y),
            Align2::RIGHT_CENTER,
            i18n.text("overview.hint"),
            FontId::proportional(12.5),
            theme::TEXT_MUTED,
        );
        if close_clicked {
            self.close_overview();
        }
        clicked
    }

    fn overview_empty_message(&self, i18n: I18n) -> Option<String> {
        match (&self.session.overview.tab, &self.session.overview.books) {
            (OverviewTab::Pages, _) => None,
            (OverviewTab::Books, BookList::NotRequested | BookList::Loading) => {
                Some(i18n.text("overview.books.loading"))
            }
            (OverviewTab::Books, BookList::Unavailable) => {
                Some(i18n.text("overview.books.unavailable"))
            }
            (OverviewTab::Books, BookList::Ready { .. }) => Some(i18n.text("overview.books.none")),
        }
    }

    /// The pages on screen in the viewer, or the open book in the book tab.
    fn overview_current_indices(&self) -> Vec<usize> {
        match self.session.overview.tab {
            OverviewTab::Pages if self.view_mode == ViewMode::VerticalStrip => {
                vec![self.session.current_page]
            }
            OverviewTab::Pages => self.spread_indices(),
            OverviewTab::Books => match &self.session.overview.books {
                BookList::Ready {
                    current: Some(current),
                    ..
                } => vec![*current],
                _ => Vec::new(),
            },
        }
    }

    /// Cache key, label and tooltip of one cell.
    fn overview_cell(
        &self,
        source: &crate::core::source::SharedSource,
        tab: OverviewTab,
        index: usize,
    ) -> Option<(ThumbKey, String, Option<String>)> {
        match tab {
            OverviewTab::Pages => {
                let id = source.page_id(index)?;
                let tooltip = source
                    .page_display_name(index)
                    .map(|name| name.into_owned());
                Some((ThumbKey::Page(id), (index + 1).to_string(), tooltip))
            }
            OverviewTab::Books => {
                let BookList::Ready { books, .. } = &self.session.overview.books else {
                    return None;
                };
                let path = books.get(index)?;
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Some((ThumbKey::Book(path.clone()), name.clone(), Some(name)))
            }
        }
    }

    /// Sends the visible cells that still lack a thumbnail, when they changed.
    fn request_overview_thumbs(
        &mut self,
        source: &crate::core::source::SharedSource,
        tab: OverviewTab,
        want: Vec<(ThumbKey, usize)>,
    ) {
        let want: Vec<(ThumbKey, usize)> = want
            .into_iter()
            .filter(|(key, _)| !self.session.overview.thumbs.contains(key))
            .collect();
        let keys: Vec<ThumbKey> = want.iter().map(|(key, _)| key.clone()).collect();
        if keys == self.session.overview.last_want {
            return;
        }
        let Some(worker) = self.overview_worker.as_ref() else {
            return;
        };
        let requests = want
            .into_iter()
            .map(|(key, index)| {
                let source = match (&key, tab) {
                    (ThumbKey::Book(path), _) => ThumbSource::Book { path: path.clone() },
                    (ThumbKey::Page(_), _) => ThumbSource::Page {
                        source: source.clone(),
                        index,
                    },
                };
                ThumbRequest { key, source }
            })
            .collect();
        worker.send(OverviewCommand::Want {
            token: self.session.overview.token,
            decode: self.decode_options(),
            requests,
        });
        let overview = &mut self.session.overview;
        overview.pending.extend(keys.iter().cloned());
        overview.last_want = keys;
    }

    fn activate_overview_item(&mut self, index: usize) {
        match self.session.overview.tab {
            OverviewTab::Pages => {
                let current = self.session.current_page;
                self.close_overview();
                let direction = if index >= current {
                    NavigationDirection::Forward
                } else {
                    NavigationDirection::Backward
                };
                self.jump_to_page(index, direction);
            }
            OverviewTab::Books => {
                let BookList::Ready { books, current } = &self.session.overview.books else {
                    return;
                };
                let Some(path) = books.get(index).cloned() else {
                    return;
                };
                let is_current = *current == Some(index);
                self.close_overview();
                if !is_current {
                    // Like `[` and `]`: the view carries over to a book
                    // without a saved position of its own.
                    self.clear_pending_sibling_book_turns();
                    let fallback = self.open_view_fallback();
                    self.open_path_with_explicit_page(
                        path,
                        NavigationDirection::Forward,
                        None,
                        Some(fallback),
                    );
                }
            }
        }
    }
}

fn paint_cell(
    ui: &egui::Ui,
    rect: Rect,
    texture: Option<&TextureHandle>,
    look: CellLook,
    label: &str,
) {
    let painter = ui.painter();
    let fill = if look.hovered {
        theme::CONTROL_FILL_HOVER
    } else {
        theme::ROW_FILL
    };
    painter.rect_filled(rect, CornerRadius::same(8), fill);
    let image_area = Rect::from_min_max(rect.min, rect.max - vec2(0.0, LABEL_HEIGHT)).shrink(8.0);
    match texture {
        Some(texture) => {
            let size = texture.size_vec2();
            let scale = (image_area.width() / size.x).min(image_area.height() / size.y);
            let image_rect = Rect::from_center_size(image_area.center(), size * scale);
            painter.image(
                texture.id(),
                image_rect,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            painter.rect_filled(image_area, CornerRadius::same(4), theme::INPUT_FILL);
            if look.failed {
                painter.text(
                    image_area.center(),
                    Align2::CENTER_CENTER,
                    "!",
                    FontId::proportional(22.0),
                    theme::TEXT_MUTED,
                );
            }
        }
    }
    let label_rect = Rect::from_min_max(
        egui::pos2(rect.left() + 6.0, rect.bottom() - LABEL_HEIGHT),
        egui::pos2(rect.right() - 6.0, rect.bottom() - 2.0),
    );
    let color = if look.current {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_MUTED
    };
    let galley = painter.layout(
        label.to_owned(),
        FontId::proportional(13.0),
        color,
        label_rect.width(),
    );
    let text_pos = egui::pos2(
        label_rect.center().x - galley.size().x.min(label_rect.width()) * 0.5,
        label_rect.top() + 3.0,
    );
    painter
        .with_clip_rect(label_rect)
        .galley(text_pos, galley, color);
    if look.current {
        painter.rect_stroke(
            rect,
            CornerRadius::same(8),
            Stroke::new(2.0_f32, theme::ACCENT),
            StrokeKind::Inside,
        );
    }
    if look.selected {
        painter.rect_stroke(
            rect.expand(3.0),
            CornerRadius::same(10),
            Stroke::new(2.0_f32, theme::SELECT_STROKE),
            StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{runtime, OpenOrigin};
    use crate::core::source::{BookSource, SharedSource, SourceError};
    use crate::core::state::StateStore;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct SyntheticBook {
        path: PathBuf,
        bytes: Vec<u8>,
        reads: Arc<AtomicUsize>,
        gate: Option<(
            crossbeam_channel::Sender<()>,
            crossbeam_channel::Receiver<()>,
        )>,
    }

    impl BookSource for SyntheticBook {
        fn title(&self) -> &str {
            "Overview test"
        }
        fn source_path(&self) -> &Path {
            &self.path
        }
        fn book_id(&self) -> &str {
            "overview-test"
        }
        fn page_count(&self) -> usize {
            40
        }
        fn page_name(&self, _: usize) -> Option<&str> {
            Some("generated.png")
        }
        fn read_page(&self, idx: usize) -> Result<Vec<u8>, SourceError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            if let Some((tx, rx)) = &self.gate {
                if idx == 0 {
                    let _ = tx.send(());
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
            }
            Ok(self.bytes.clone())
        }
    }

    fn synthetic_320_png() -> Vec<u8> {
        use image::ImageEncoder;
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                &vec![128; 320 * 320 * 3],
                320,
                320,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        bytes
    }

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("suisuiview-overview-{name}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn want(i: usize) -> (ThumbKey, usize) {
        (ThumbKey::Page(PageId(i as u32)), i)
    }

    fn wait_for_thumb(app: &mut SuiSuiViewApp, ctx: &egui::Context, idx: usize) {
        let until = Instant::now() + Duration::from_secs(12);
        while !app.session.overview.thumbs.contains(&want(idx).0) {
            app.drain_overview_events(ctx);
            assert!(Instant::now() < until, "timed out waiting for thumb {idx}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn close_reopen_redecodes_evicted_thumbnails_and_reuses_kept_cache() {
        let dir = temp_dir("reopen-evicted");
        let ctx = egui::Context::default();
        let store = StateStore::open_in(&dir);
        let mut app = SuiSuiViewApp::new(
            runtime::AppRuntime::new(ctx.clone(), runtime::StartupReveal::HostManaged),
            store,
            None,
            None,
            None,
        );
        let reads = Arc::new(AtomicUsize::new(0));
        let path = dir.join("book.cbz");
        let src: SharedSource = Arc::new(SyntheticBook {
            path: path.clone(),
            bytes: synthetic_320_png(),
            reads: reads.clone(),
            gate: None,
        });
        app.session.source = Some(src.clone());
        app.session.book_id = Some("overview-test".to_owned());
        app.session.opened_path = Some(path);
        app.session.open_origin = Some(OpenOrigin::ZipCbz);

        app.open_overview();
        let first_token = app.session.overview.token;
        app.request_overview_thumbs(&src, OverviewTab::Pages, (0..32).map(want).collect());
        wait_for_thumb(&mut app, &ctx, 31);
        assert_eq!(app.session.overview.thumbs.bytes(), 32 * 320 * 320 * 4);

        app.close_overview();
        let kept_count = (0..32)
            .filter(|&i| app.session.overview.thumbs.contains(&want(i).0))
            .count();
        let missing: Vec<_> = (0..32)
            .map(want)
            .filter(|(k, _)| !app.session.overview.thumbs.contains(k))
            .collect();
        assert_eq!(kept_count, 20);
        assert_eq!(missing.len(), 12);

        reads.store(0, Ordering::Relaxed);
        app.open_overview();
        assert_ne!(app.session.overview.token, first_token);
        // Kept 20 thumbnails are still in cache; request all 32 + marker 32.
        app.request_overview_thumbs(&src, OverviewTab::Pages, (0..=32).map(want).collect());
        wait_for_thumb(&mut app, &ctx, 32);

        // Every evicted cell is back, and the 20 kept cells were reused without re-reading.
        let absent = (0..32)
            .filter(|&i| !app.session.overview.thumbs.contains(&want(i).0))
            .count();
        assert_eq!(absent, 0);
        assert_eq!(reads.load(Ordering::Relaxed), 13);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_during_folder_list_resets_loading_and_reissues_on_reopen() {
        let dir = temp_dir("reopen-books");
        let ctx = egui::Context::default();
        let store = StateStore::open_in(&dir);
        let mut app = SuiSuiViewApp::new(
            runtime::AppRuntime::new(ctx.clone(), runtime::StartupReveal::HostManaged),
            store,
            None,
            None,
            None,
        );
        let (started_tx, started_rx) = crossbeam_channel::bounded(1);
        let (go_tx, go_rx) = crossbeam_channel::bounded(1);
        let books_dir = dir.join("shelf");
        std::fs::create_dir_all(&books_dir).unwrap();
        let path = books_dir.join("synthetic.cbz");
        std::fs::write(&path, b"fixture").unwrap();
        let src: SharedSource = Arc::new(SyntheticBook {
            path: path.clone(),
            bytes: synthetic_320_png(),
            reads: Arc::new(AtomicUsize::new(0)),
            gate: Some((started_tx, go_rx)),
        });
        app.session.source = Some(src.clone());
        app.session.book_id = Some("overview-test".to_owned());
        app.session.opened_path = Some(path);
        app.session.open_origin = Some(OpenOrigin::ZipCbz);

        app.open_overview();
        app.request_overview_thumbs(&src, OverviewTab::Pages, vec![want(0)]);
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        app.switch_overview_tab(OverviewTab::Books);
        assert!(matches!(app.session.overview.books, BookList::Loading));

        app.close_overview();
        assert!(matches!(app.session.overview.books, BookList::NotRequested));

        app.open_overview();
        app.switch_overview_tab(OverviewTab::Books);
        assert!(matches!(app.session.overview.books, BookList::Loading));
        go_tx.send(()).unwrap();

        let until = Instant::now() + Duration::from_secs(5);
        while matches!(app.session.overview.books, BookList::Loading) {
            app.drain_overview_events(&ctx);
            assert!(Instant::now() < until, "folder tab remained stuck loading");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(app.session.overview.books, BookList::Ready { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
