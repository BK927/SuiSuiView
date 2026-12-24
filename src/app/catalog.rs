//! Catalog window: browse a plugin catalog, filter it, page
//! through it, and open an item as a book. Every plugin call runs on a
//! background job; this module only draws, polls and starts jobs.

#[cfg(test)]
pub(in crate::app) mod tests;
mod thumbnails;

use self::thumbnails::{Thumbnail, ThumbnailCache, ThumbnailKey};
use super::background_job::BackgroundJob;
use super::ui::theme;
use super::SuiSuiViewApp;
use crate::core::i18n::{I18n, ResolvedLanguage};
use crate::core::plugin::catalog::{self, CatalogDescription, CatalogItem, CatalogPage};
use crate::core::plugin::locator::RemoteBookLocation;
use crate::core::plugin::manifest::SourceKind;
use crate::core::plugin::runtime::{self, CatalogEntry};
use egui::{RichText, Sense};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

/// Height of one item row, without the item spacing between rows. The scroll
/// area lays rows out by this height, so `show_row` must use exactly this.
const ROW_HEIGHT: f32 = 108.0;
const MAX_EMPTY_AUTO_PAGES: u32 = 3;
const THUMBNAIL_BOX: egui::Vec2 = egui::vec2(76.0, 100.0);

#[derive(Default)]
pub(in crate::app) struct CatalogPanel {
    open: bool,
    entries: Vec<CatalogEntry>,
    view: Option<CatalogView>,
    /// Plugins whose content-warning thumbnails the user chose to show in
    /// this session.
    revealed: HashSet<String>,
    thumbnails: ThumbnailCache,
}

struct CatalogView {
    entry: CatalogEntry,
    description: Option<CatalogDescription>,
    filters: BTreeMap<String, String>,
    items: Vec<CatalogItem>,
    next_cursor: Option<Value>,
    error: Option<String>,
    describe: BackgroundJob<Result<CatalogDescription, String>>,
    list: BackgroundJob<Result<CatalogPage, String>>,
    /// Whether the running list job appends a page or replaces the items.
    appending: bool,
    /// Consecutive pages that added no item. Automatic loading stops after
    /// `MAX_EMPTY_AUTO_PAGES` so a filter that matches nothing cannot walk
    /// the whole board; the footer then offers a button.
    empty_pages: u32,
}

impl CatalogView {
    fn new(entry: CatalogEntry) -> Self {
        Self {
            entry,
            description: None,
            filters: BTreeMap::new(),
            items: Vec::new(),
            next_cursor: None,
            error: None,
            describe: BackgroundJob::default(),
            list: BackgroundJob::default(),
            appending: false,
            empty_pages: 0,
        }
    }

    fn loading(&self) -> bool {
        self.describe.pending() || self.list.pending()
    }

    fn start_describe(&mut self, ctx: &egui::Context) {
        self.error = None;
        let plugin_id = self.entry.plugin_id.clone();
        let catalog_id = self.entry.catalog_id.clone();
        self.describe.request(ctx, move || {
            let host = enabled_host(&plugin_id)?;
            catalog::describe(&host, &catalog_id).map_err(|error| error.to_string())
        });
    }

    /// Load the first page for the current filters, or the next page.
    fn start_list(&mut self, ctx: &egui::Context, append: bool) {
        self.error = None;
        self.appending = append;
        let cursor = if append {
            self.next_cursor.clone()
        } else {
            None
        };
        if !append {
            self.items.clear();
            self.next_cursor = None;
            self.empty_pages = 0;
        }
        let plugin_id = self.entry.plugin_id.clone();
        let catalog_id = self.entry.catalog_id.clone();
        let filters = self.filters.clone();
        self.list.request(ctx, move || {
            let host = enabled_host(&plugin_id)?;
            catalog::list(&host, &catalog_id, &filters, cursor.as_ref())
                .map_err(|error| error.to_string())
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.describe.poll() {
            match result.and_then(|result| result) {
                Ok(description) => {
                    self.filters = kept_filters(&description, &self.filters);
                    self.description = Some(description);
                    self.start_list(ctx, false);
                }
                Err(error) => self.error = Some(error),
            }
        }
        if let Some(result) = self.list.poll() {
            match result.and_then(|result| result) {
                Ok(page) => {
                    if !self.appending {
                        self.items.clear();
                    }
                    self.empty_pages = if page.items.is_empty() {
                        self.empty_pages + 1
                    } else {
                        0
                    };
                    self.items.extend(page.items);
                    self.next_cursor = page.next_cursor;
                }
                Err(error) => self.error = Some(error),
            }
        }
    }

    fn retry(&mut self, ctx: &egui::Context) {
        if self.description.is_none() {
            self.start_describe(ctx);
        } else {
            let append = self.appending && !self.items.is_empty();
            self.start_list(ctx, append);
        }
    }

    fn book_path(&self, item: &CatalogItem) -> PathBuf {
        match self.entry.source_kind {
            SourceKind::Remote => RemoteBookLocation {
                plugin_id: self.entry.plugin_id.clone(),
                source_id: self.entry.source_id.clone(),
                locator: item.locator.clone(),
            }
            .to_path(),
            SourceKind::FileBacked => PathBuf::from(&item.locator),
        }
    }
}

/// The current choice for each group when the new description still offers
/// it, otherwise the group's default.
fn kept_filters(
    description: &CatalogDescription,
    current: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut filters = description.default_filters();
    for group in &description.filters {
        if let Some(chosen) = current.get(&group.id) {
            if group.options.iter().any(|option| &option.id == chosen) {
                filters.insert(group.id.clone(), chosen.clone());
            }
        }
    }
    filters
}

/// Runs on the job thread: creating a host reads the plugin's settings file.
fn enabled_host(
    plugin_id: &str,
) -> Result<std::sync::Arc<crate::core::plugin::host::PluginHost>, String> {
    runtime::current()
        .and_then(|runtime| runtime.host(plugin_id))
        .ok_or_else(|| format!("plugin \"{plugin_id}\" is not enabled"))
}

impl SuiSuiViewApp {
    pub(in crate::app) fn open_catalog(&mut self, ctx: &egui::Context) {
        let entries = runtime::current()
            .map(|runtime| runtime.catalogs())
            .unwrap_or_default();
        self.catalog.open(ctx, entries);
    }

    pub(in crate::app) fn has_plugin_catalogs(&self) -> bool {
        runtime::current().is_some_and(|runtime| !runtime.catalogs().is_empty())
    }

    pub(in crate::app) fn catalog_open(&self) -> bool {
        self.catalog.open
    }

    pub(in crate::app) fn show_catalog_window(&mut self, ctx: &egui::Context) {
        if !self.catalog.open {
            return;
        }
        let i18n = self.i18n();
        let decode = self.decode_options();
        if let Some(path) = self.catalog.show(ctx, decode, i18n) {
            self.open_path(path);
        }
    }
}

impl CatalogPanel {
    /// Show the window, keeping the selected catalog and its items when it
    /// is still offered.
    fn open(&mut self, ctx: &egui::Context, entries: Vec<CatalogEntry>) {
        self.open = true;
        let still_listed = self
            .view
            .as_ref()
            .is_some_and(|view| entries.contains(&view.entry));
        if !still_listed {
            self.view = None;
            self.thumbnails.invalidate_pending();
        }
        self.entries = entries;
        if self.view.is_none() {
            if let Some(entry) = self.entries.first().cloned() {
                select_catalog(self, ctx, entry);
            }
        }
    }

    /// Draw one frame; returns the book the user chose, which also closes
    /// the window.
    fn show(
        &mut self,
        ctx: &egui::Context,
        decode: crate::core::worker::DecodeOptions,
        i18n: I18n,
    ) -> Option<PathBuf> {
        self.thumbnails.poll(ctx);
        if let Some(view) = self.view.as_mut() {
            view.poll(ctx);
        }
        let mut open = true;
        let mut chosen: Option<PathBuf> = None;
        egui::Window::new(i18n.text("catalog.window"))
            .open(&mut open)
            .default_size([720.0, 640.0])
            .collapsible(false)
            .show(ctx, |ui| {
                if self.entries.is_empty() {
                    ui.label(muted(i18n.text("catalog.none")));
                    return;
                }
                show_header(ui, ctx, self, i18n);
                let Some(view) = self.view.as_mut() else {
                    return;
                };
                ui.separator();
                show_status(ui, ctx, view, &mut self.thumbnails, i18n);
                let show_thumbnails =
                    !view.entry.content_warning || self.revealed.contains(&view.entry.plugin_id);
                if let Some(index) = show_rows(
                    ui,
                    ctx,
                    view,
                    &mut self.thumbnails,
                    show_thumbnails,
                    decode,
                    i18n,
                ) {
                    chosen = Some(view.book_path(&view.items[index]));
                }
            });
        if !open || chosen.is_some() {
            self.open = false;
            self.thumbnails.invalidate_pending();
        }
        chosen
    }
}

fn select_catalog(panel: &mut CatalogPanel, ctx: &egui::Context, entry: CatalogEntry) {
    panel.thumbnails.invalidate_pending();
    let mut view = CatalogView::new(entry);
    view.start_describe(ctx);
    panel.view = Some(view);
}

fn show_header(ui: &mut egui::Ui, ctx: &egui::Context, panel: &mut CatalogPanel, i18n: I18n) {
    let locale = locale(i18n);
    let label = |entry: &CatalogEntry| {
        format!(
            "{} · {}",
            entry.plugin_name.resolve(locale),
            entry.title.resolve(locale)
        )
    };
    let mut selected = None;
    ui.horizontal_wrapped(|ui| {
        let current = panel
            .view
            .as_ref()
            .map(|view| label(&view.entry))
            .unwrap_or_default();
        egui::ComboBox::from_id_salt("catalog_select")
            .selected_text(current)
            .show_ui(ui, |ui| {
                for entry in &panel.entries {
                    let is_current = panel.view.as_ref().is_some_and(|view| &view.entry == entry);
                    if ui.selectable_label(is_current, label(entry)).clicked() && !is_current {
                        selected = Some(entry.clone());
                    }
                }
            });
        if let Some(view) = panel.view.as_mut() {
            if ui
                .add_enabled(
                    !view.loading(),
                    egui::Button::new(i18n.text("catalog.refresh")),
                )
                .clicked()
            {
                panel.thumbnails.invalidate_pending();
                panel.thumbnails.forget_failures();
                // Filters can change too (a login shows member-only
                // categories), so refresh re-describes, then lists.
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
        }
    });
    if let Some(entry) = selected {
        select_catalog(panel, ctx, entry);
    }

    let Some(view) = panel.view.as_mut() else {
        return;
    };
    let Some(description) = view.description.as_ref() else {
        return;
    };
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        for group in &description.filters {
            let current = view.filters.get(&group.id).cloned().unwrap_or_default();
            let current_label = group
                .options
                .iter()
                .find(|option| option.id == current)
                .map_or_else(String::new, |option| option.label.clone());
            ui.label(muted(group.label.clone()));
            egui::ComboBox::from_id_salt(("catalog_filter", &group.id))
                .selected_text(current_label)
                .show_ui(ui, |ui| {
                    for option in &group.options {
                        if ui
                            .selectable_label(option.id == current, &option.label)
                            .clicked()
                            && option.id != current
                        {
                            view.filters.insert(group.id.clone(), option.id.clone());
                            changed = true;
                        }
                    }
                });
        }
    });
    if changed {
        panel.thumbnails.invalidate_pending();
        view.start_list(ctx, false);
    }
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

/// Draw the item rows; returns the index of a clicked item.
fn show_rows(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    view: &mut CatalogView,
    thumbnails: &mut ThumbnailCache,
    show_thumbnails: bool,
    decode: crate::core::worker::DecodeOptions,
    i18n: I18n,
) -> Option<usize> {
    let mut clicked = None;
    let mut load_more = false;
    let item_count = view.items.len();
    // A footer row inside the scroll area: a spinner while a page loads, or
    // the trigger for the next page.
    let has_footer =
        view.description.is_some() && (view.list.pending() || view.next_cursor.is_some());
    let row_count = item_count + usize::from(has_footer);
    egui::ScrollArea::vertical()
        .id_salt((
            "catalog_rows",
            &view.entry.plugin_id,
            &view.entry.catalog_id,
        ))
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, row_count, |ui, range| {
            for index in range {
                if index == item_count {
                    load_more = show_footer(ui, view, i18n);
                    continue;
                }
                let item = &view.items[index];
                if show_row(
                    ui,
                    ctx,
                    &view.entry.plugin_id,
                    item,
                    thumbnails,
                    show_thumbnails,
                    decode,
                    i18n,
                ) {
                    clicked = Some(index);
                }
            }
        });
    if load_more {
        view.start_list(ctx, true);
    }
    clicked
}

/// The row after the last item. Returns whether to load the next page: on
/// its own while recent pages added items, otherwise when the user asks.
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

#[allow(clippy::too_many_arguments)]
fn show_row(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    plugin_id: &str,
    item: &CatalogItem,
    thumbnails: &mut ThumbnailCache,
    show_thumbnails: bool,
    decode: crate::core::worker::DecodeOptions,
    i18n: I18n,
) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 6.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let thumbnail_rect = egui::Rect::from_min_size(
        rect.min + egui::vec2(6.0, (rect.height() - THUMBNAIL_BOX.y) / 2.0),
        THUMBNAIL_BOX,
    );
    paint_thumbnail(
        ui,
        ctx,
        thumbnail_rect,
        plugin_id,
        item,
        thumbnails,
        show_thumbnails,
        decode,
        i18n,
    );
    let text_rect = egui::Rect::from_min_max(
        egui::pos2(thumbnail_rect.right() + 12.0, rect.top() + 8.0),
        rect.right_bottom() - egui::vec2(8.0, 8.0),
    );
    // A child UI, not a scope: a scope moves this UI's cursor back to just
    // below the text when it ends, so the next row would start inside this
    // one. The text is clipped to the row.
    let mut text_ui = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
    text_ui.set_clip_rect(text_rect.intersect(ui.clip_rect()));
    text_ui.add(
        egui::Label::new(
            RichText::new(&item.title)
                .strong()
                .color(theme::TEXT_PRIMARY),
        )
        .truncate()
        .selectable(false),
    );
    let details = item_details(item, i18n);
    if !details.is_empty() {
        text_ui.add(
            egui::Label::new(muted(details))
                .truncate()
                .selectable(false),
        );
    }
    if let Some(subtitle) = item.subtitle.as_deref().filter(|text| !text.is_empty()) {
        text_ui.add(
            egui::Label::new(muted(subtitle.to_owned()))
                .wrap()
                .selectable(false),
        );
    }
    response.clicked()
}

#[allow(clippy::too_many_arguments)]
fn paint_thumbnail(
    ui: &egui::Ui,
    ctx: &egui::Context,
    rect: egui::Rect,
    plugin_id: &str,
    item: &CatalogItem,
    thumbnails: &mut ThumbnailCache,
    show_thumbnails: bool,
    decode: crate::core::worker::DecodeOptions,
    i18n: I18n,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    let placeholder = |text: String| {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(12.0),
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
            let size = texture.size_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            let fitted = egui::Rect::from_center_size(rect.center(), size * scale);
            painter.image(
                texture.id(),
                fitted,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        Thumbnail::Loading => placeholder("…".to_owned()),
        Thumbnail::Failed => placeholder("×".to_owned()),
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

fn locale(i18n: I18n) -> &'static str {
    match i18n.language() {
        ResolvedLanguage::KoKr => "ko-KR",
        ResolvedLanguage::EnUs => "en-US",
    }
}

fn muted(text: String) -> RichText {
    RichText::new(text).color(theme::TEXT_MUTED)
}
