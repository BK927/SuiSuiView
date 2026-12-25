//! Book lists of plugins: browse one, filter it, page through it, and open an
//! item as a book. Every plugin call runs on a background job; this module
//! starts and polls them, `browse` draws.

mod badges;
mod browse;
#[cfg(test)]
pub(in crate::app) mod tests;
mod thumbnails;

use self::browse::{Keys, Look, Outcome};
use self::thumbnails::ThumbnailCache;
use super::background_job::BackgroundJob;
use super::keyboard::KeyboardLayer;
use super::settings_plugins::plugin_locale;
use super::ui::theme;
use super::SuiSuiViewApp;
use crate::core::i18n::I18n;
use crate::core::plugin::catalog::{
    self, CatalogDescription, CatalogItem, CatalogPage, CatalogQuery,
};
use crate::core::plugin::locator::RemoteBookLocation;
use crate::core::plugin::manifest::SourceKind;
use crate::core::plugin::runtime::{self, CatalogEntry};
use egui::RichText;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

const MAX_EMPTY_AUTO_PAGES: u32 = 3;

#[derive(Default)]
pub(in crate::app) struct CatalogPanel {
    open: bool,
    entries: Vec<CatalogEntry>,
    view: Option<CatalogView>,
    /// Plugins whose content-warning thumbnails the user chose to show in
    /// this session.
    revealed: HashSet<String>,
    thumbnails: ThumbnailCache,
    progress: HashMap<String, Progress>,
    /// The book behind the list, marked in it.
    open_book: Option<PathBuf>,
    /// The pass that opened the list.
    opened_pass: Option<u64>,
}

struct CatalogView {
    entry: CatalogEntry,
    description: Option<CatalogDescription>,
    /// What the items answer: the chosen filters and the search.
    query: CatalogQuery,
    /// What is written in the search field, searched for with Enter.
    typed: String,
    items: Vec<CatalogItem>,
    next_cursor: Option<Value>,
    error: Option<String>,
    describe: BackgroundJob<Result<CatalogDescription, String>>,
    list: BackgroundJob<Result<CatalogPage, String>>,
    /// Whether the running list job appends a page or replaces the items.
    appending: bool,
    /// The last thing that failed was asking what can be chosen.
    describe_failed: bool,
    /// Consecutive pages that added no item. Automatic loading stops after
    /// `MAX_EMPTY_AUTO_PAGES` so a filter that matches nothing cannot walk
    /// the whole board; the footer then offers a button.
    empty_pages: u32,
    /// The item the keyboard is on, drawn once a key was used.
    selection: usize,
    selection_shown: bool,
    /// Scroll the selection into view on the next frame.
    reveal_selection: bool,
}

impl CatalogView {
    fn new(entry: CatalogEntry) -> Self {
        Self {
            entry,
            description: None,
            query: CatalogQuery::default(),
            typed: String::new(),
            items: Vec::new(),
            next_cursor: None,
            error: None,
            describe: BackgroundJob::default(),
            list: BackgroundJob::default(),
            appending: false,
            describe_failed: false,
            empty_pages: 0,
            selection: 0,
            selection_shown: false,
            reveal_selection: false,
        }
    }

    fn loading(&self) -> bool {
        self.describe.pending() || self.list.pending()
    }

    fn start_describe(&mut self, ctx: &egui::Context) {
        self.error = None;
        self.describe_failed = false;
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
            self.selection = 0;
        }
        let plugin_id = self.entry.plugin_id.clone();
        let catalog_id = self.entry.catalog_id.clone();
        let query = self.query.clone();
        self.list.request(ctx, move || {
            let host = enabled_host(&plugin_id)?;
            catalog::list(&host, &catalog_id, &query, cursor.as_ref())
                .map_err(|error| error.to_string())
        });
    }

    /// Lists what the search field asks for, if that is something else.
    fn start_search(&mut self, ctx: &egui::Context) {
        let wanted = self.typed.trim();
        if wanted == self.query.search && self.error.is_none() {
            return;
        }
        self.query.search = wanted.to_owned();
        self.start_list(ctx, false);
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.describe.poll() {
            match result.and_then(|result| result) {
                Ok(description) => {
                    self.query.filters = kept_filters(&description, &self.query.filters);
                    if description.search.is_none() {
                        self.query.search.clear();
                        self.typed.clear();
                    }
                    self.description = Some(description);
                    self.start_list(ctx, false);
                }
                Err(error) => {
                    self.error = Some(error);
                    self.describe_failed = true;
                }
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
        if self.description.is_none() || self.describe_failed {
            self.start_describe(ctx);
        } else {
            let append = self.appending && self.next_cursor.is_some();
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

/// How far a book of the list was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Progress {
    /// Counted from 1.
    page: usize,
    total: usize,
}

impl Progress {
    fn new(last_page: usize, total: usize) -> Option<Self> {
        (total > 0).then(|| Self {
            page: (last_page + 1).min(total),
            total,
        })
    }

    /// The position of a two-page view is the first page of the last spread.
    fn finished(self) -> bool {
        self.page >= self.total || (self.total > 3 && self.page + 1 >= self.total)
    }

    fn fraction(self) -> f32 {
        if self.finished() {
            1.0
        } else {
            self.page as f32 / self.total as f32
        }
    }

    fn text_key(self) -> &'static str {
        if self.finished() {
            "catalog.finished"
        } else {
            "catalog.reading"
        }
    }
}

/// The search field keeps the keyboard while the list is open; every other
/// focus is taken away, so Enter means the chosen book.
pub(in crate::app) fn search_field_id() -> egui::Id {
    egui::Id::new("catalog_search")
}

/// Books looked at for reading positions when the list opens.
const PROGRESS_BOOKS: usize = 300;

impl SuiSuiViewApp {
    pub(in crate::app) fn open_catalog(&mut self, ctx: &egui::Context) {
        self.open_catalog_entry(ctx, None);
    }

    /// Opens the book lists of the enabled plugins, at `wanted` if given. A
    /// list that was open before comes back as it was left.
    pub(in crate::app) fn open_catalog_entry(
        &mut self,
        ctx: &egui::Context,
        wanted: Option<CatalogEntry>,
    ) {
        self.close_overview();
        if self.bookmark_popover_open {
            self.close_bookmark_popover();
        }
        self.session.edge_prompt = None;
        self.catalog.progress = self.catalog_progress();
        self.catalog.open_book = self
            .session
            .source
            .as_ref()
            .map(|source| source.source_path().to_path_buf());
        self.catalog.open(ctx, self.plugin_catalogs(), wanted);
        self.catalog.opened_pass = Some(ctx.cumulative_pass_nr());
        ctx.request_repaint();
    }

    /// For what shows the book: a page or another book was asked for.
    pub(in crate::app) fn leave_catalog(&mut self) {
        if self.catalog.open {
            self.close_catalog();
        }
    }

    /// Whether a book list or the overview is drawn in place of the viewer.
    pub(in crate::app) fn viewer_is_replaced(&self) -> bool {
        self.catalog.open || self.session.overview.is_open()
    }

    pub(in crate::app) fn close_catalog(&mut self) {
        self.catalog.close();
        self.egui_ctx.request_repaint();
    }

    pub(in crate::app) fn plugin_catalogs(&self) -> Vec<CatalogEntry> {
        runtime::current()
            .map(|runtime| runtime.catalogs())
            .unwrap_or_default()
    }

    /// The list the open book belongs to, to go back to it.
    pub(in crate::app) fn catalog_of_current_book(&self) -> Option<CatalogEntry> {
        let source = self.session.source.as_ref()?;
        let book = RemoteBookLocation::parse(source.source_path())?;
        let mut entries = self.plugin_catalogs();
        entries
            .retain(|entry| entry.plugin_id == book.plugin_id && entry.source_id == book.source_id);
        let last = self.catalog.view.as_ref().map(|view| &view.entry);
        let index = entries.iter().position(|entry| last == Some(entry));
        (!entries.is_empty()).then(|| entries.swap_remove(index.unwrap_or(0)))
    }

    pub(in crate::app) fn catalog_open(&self) -> bool {
        self.catalog.open
    }

    /// Reading positions by the path a list item opens. Read once when the
    /// list opens, because the list draws every frame.
    fn catalog_progress(&self) -> HashMap<String, Progress> {
        let mut progress = HashMap::new();
        for record in self.store.recent_books(PROGRESS_BOOKS) {
            for path in &record.known_paths {
                let last_page = record
                    .path_positions
                    .get(path)
                    .map_or(record.last_page, |position| position.last_page);
                if let Some(read) = Progress::new(last_page, record.total_pages) {
                    progress.insert(path.clone(), read);
                }
            }
        }
        progress
    }

    /// Draws the list in place of the viewer.
    pub(in crate::app) fn show_catalog(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let look = Look {
            i18n: self.i18n(),
            decode: self.decode_options(),
            as_list: self.settings.catalog_as_list,
        };
        // The keys of the pass that opened it were meant for the viewer, and
        // those pressed in the search field for the text.
        let just_opened = self.catalog.opened_pass == Some(ctx.cumulative_pass_nr());
        let typing = ctx.memory(|memory| memory.has_focus(search_field_id()));
        // An open menu has its own arrows and Enter.
        let list_keys =
            self.keyboard_layer() == KeyboardLayer::Catalog && !egui::Popup::is_any_open(ctx);
        // The settings can be open over the list.
        let entries = self.plugin_catalogs();
        if entries != self.catalog.entries {
            self.catalog.open(ctx, entries, None);
        }
        let keys = if list_keys && !just_opened && !typing {
            Keys::read(ctx)
        } else {
            Keys::default()
        };
        match self.catalog.show(ui, ctx, look, keys) {
            None => {}
            Some(Outcome::Close) => self.close_catalog(),
            Some(Outcome::ShowAsList(as_list)) => {
                let mut settings = self.settings.clone();
                settings.catalog_as_list = as_list;
                self.apply_settings(ctx, settings);
            }
            Some(Outcome::Open(path)) => {
                self.close_catalog();
                self.open_path(path);
            }
        }
    }
}

impl CatalogPanel {
    /// Shows `wanted`, else the list that was open before, else the first one.
    /// Only that plugin is asked.
    fn open(
        &mut self,
        ctx: &egui::Context,
        entries: Vec<CatalogEntry>,
        wanted: Option<CatalogEntry>,
    ) {
        self.open = true;
        self.entries = entries;
        let shown = self.view.as_ref().map(|view| &view.entry);
        let kept = shown.filter(|entry| self.entries.contains(entry));
        let next = wanted
            .as_ref()
            .or(kept)
            .or_else(|| self.entries.first())
            .cloned();
        match next {
            Some(next) if shown != Some(&next) => select_catalog(self, ctx, next),
            Some(_) => {}
            None => {
                self.view = None;
                self.thumbnails.invalidate_pending();
            }
        }
    }

    /// Keeps the list and about one screen of its pictures for the way back.
    fn close(&mut self) {
        self.open = false;
        self.thumbnails.invalidate_pending();
        self.thumbnails.trim();
    }
}

fn select_catalog(panel: &mut CatalogPanel, ctx: &egui::Context, entry: CatalogEntry) {
    panel.thumbnails.invalidate_pending();
    let mut view = CatalogView::new(entry);
    view.start_describe(ctx);
    panel.view = Some(view);
}

/// What a list is called wherever it can be opened.
pub(in crate::app) fn entry_label(entry: &CatalogEntry, i18n: I18n) -> String {
    let locale = plugin_locale(i18n);
    let plugin = entry.plugin_name.resolve(locale);
    let title = entry.title.resolve(locale);
    if title == plugin {
        title.to_owned()
    } else {
        format!("{plugin} · {title}")
    }
}

fn muted(text: String) -> RichText {
    RichText::new(text).color(theme::TEXT_MUTED)
}
