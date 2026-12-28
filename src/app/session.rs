//! State whose lifetime is one open book.
//!
//! Everything in [`ReaderSession`] belongs to the book on screen: its source,
//! position, decoded pages and textures, what is known about its pages, its
//! page turns and the prompts bound to it. Installing a book builds a new
//! session and closing one replaces it with an empty session, so nothing from
//! the previous book survives a switch by accident. The few values that cross
//! on purpose are handed over in [`ReaderSession::successor`]; state that
//! outlives books (settings, renderer, worker, windows, the open pipeline,
//! sibling-turn reservations, adjacent-book seeds and worker reply
//! generations) stays on `SuiSuiViewApp`.
//!
//! "No book" is an empty session rather than `Option<ReaderSession>`: paint,
//! menus and the title run every frame with or without a book and already
//! branch on `source`, and the empty session still carries the display target
//! the next open plans its first-page seed for.

use super::animation::BookAnimationState;
use super::external_tool::ToolPages;
use super::overview::OverviewSession;
use super::{
    CurrentViewState, EdgePrompt, OpenOrigin, PageCacheKey, PageMetrics, PageTurnKind,
    PendingDeleteDialog, PendingPageTurn, QueuedPageTurns, RefreshTicket, StripAnchor,
    TextureCacheKey, TextureEntry, Transition, ViewTargetSettle,
};
use crate::core::effects::ViewEffects;
use crate::core::source::{PageId, SharedSource};
use crate::core::state::{AppSettings, FitMode};
use crate::core::worker::{NavigationDirection, PageError, PendingWorkerEvent, PreparedPage};
use egui::{Pos2, Rect, TextureHandle, Vec2};
use lru::LruCache;
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// Entry limit of the prepared-page LRU; bytes are budgeted separately.
const DECODED_PAGE_ENTRIES: usize = 64;
/// Entry limit of the texture LRU.
const TEXTURE_ENTRIES: usize = 12;

pub(in crate::app) struct ReaderSession {
    // Identity. All four are `Some` while a book is open and `None` otherwise.
    // A folder refresh swaps `source` for a rebuilt snapshot of the same book.
    pub(in crate::app) source: Option<SharedSource>,
    pub(in crate::app) book_id: Option<String>,
    pub(in crate::app) open_origin: Option<OpenOrigin>,
    pub(in crate::app) opened_path: Option<PathBuf>,

    // Position and the book's own view.
    pub(in crate::app) current_page: usize,
    pub(in crate::app) manual_zoom: f32,
    /// Which index the Smart two-page pairing grid starts on (0 or 1). A book
    /// whose cover is a single page needs 1, so its interior spreads pair up the
    /// way they were drawn. `ForceMovePages` sets it; persisted per book.
    pub(in crate::app) smart_spread_phase: u8,
    /// The phase the pages on screen were paired with, while a forced turn that
    /// changes it is still being prepared.
    pub(in crate::app) phase_on_screen: Option<u8>,
    pub(in crate::app) effects: ViewEffects,
    pub(in crate::app) pan: Vec2,
    pub(in crate::app) last_nav_direction: NavigationDirection,
    pub(in crate::app) target_long_edge: u32,
    pub(in crate::app) view_target_settle: ViewTargetSettle,
    pub(in crate::app) current_view_state: Option<CurrentViewState>,

    // Prepared pages, textures and page facts. Their keys hold `PageId`s,
    // which every source numbers from 0, so none of this may outlive the book.
    pub(in crate::app) decoded_pages: LruCache<PageCacheKey, Arc<PreparedPage>>,
    pub(in crate::app) decoded_bytes: usize,
    pub(in crate::app) page_metrics: HashMap<PageId, PageMetrics>,
    /// Bumped whenever known page dimensions change (page_metrics or
    /// strip_dim_hints writes/clears); keys the strip's median-dims cache so the
    /// per-frame median is recomputed only when it can differ.
    pub(in crate::app) strip_dims_revision: u64,
    /// `(revision, median)` memo for `strip_source_median_dims`; a Cell so the
    /// read-only accessor can refresh it without threading `&mut` through every
    /// caller. Recomputed only when `strip_dims_revision` moves.
    pub(in crate::app) strip_median_cache: Cell<Option<(u64, Option<[u32; 2]>)>>,
    /// `(revision, median_height_over_width)` memo for `strip_fallback_height`.
    /// Storing the scale-invariant aspect ratio lets column-width resizes
    /// recompute the exact median display height in O(1) without rescanning.
    pub(in crate::app) strip_aspect_ratio_cache: Cell<Option<(u64, Option<f32>)>>,
    /// Kept untranslated so the placeholder follows a UI language change.
    pub(in crate::app) page_errors: HashMap<PageCacheKey, PageError>,
    pub(in crate::app) textures: LruCache<TextureCacheKey, TextureEntry>,
    pub(in crate::app) deferred_worker_events: VecDeque<PendingWorkerEvent>,
    pub(in crate::app) debug_compare_inflight: HashSet<PageCacheKey>,

    // Vertical strip. Inert unless `view_mode` is `VerticalStrip`.
    /// Header-derived page dimensions from the background prescan. ISOLATED: these
    /// predate EXIF orientation, so only the V2 strip layout may read this (behind
    /// `page_metrics`). Never consult it from smart-spread / page_metrics paths.
    pub(in crate::app) strip_dim_hints: HashMap<PageId, [u32; 2]>,
    /// The prescan feeding `strip_dim_hints` was started for this book; it
    /// starts the first time the book is shown in the strip.
    pub(in crate::app) strip_dim_scan_started: bool,
    /// The anchor pins the scroll position by page identity;
    /// `strip_visible_indices` is the last frame's virtualized window (the seam
    /// read by prefetch pinning and original-size probing). The overscroll pair
    /// accumulates at-edge scroll toward a page turn.
    pub(in crate::app) strip_anchor: Option<StripAnchor>,
    /// True after `strip_anchor` moved without yet folding into `StateStore`.
    /// Deferred flush, book close/switch and app exit fold it once instead of
    /// mutating the store on every scroll frame.
    pub(in crate::app) strip_position_dirty: bool,
    pub(in crate::app) strip_visible_indices: Vec<usize>,
    pub(in crate::app) strip_edge_overscroll_px: f32,
    pub(in crate::app) strip_edge_overscroll_at: Option<Instant>,
    /// Wheel/keyboard scroll distance not yet applied; drained each strip frame
    /// with an exponential ease-out so scrolling glides instead of stepping.
    pub(in crate::app) strip_scroll_pending_px: f32,
    /// Drag-release inertia distance not yet applied; drained alongside
    /// `strip_scroll_pending_px` but with the slower flick decay.
    pub(in crate::app) strip_flick_pending_px: f32,
    /// The paged fit mode the strip displaced. Entering the strip forces
    /// `FitWidth` (uniform column width is the webtoon invariant) and persists
    /// it, so without stashing the outgoing value a round trip through the strip
    /// would silently rewrite the book's saved fit. Restored on the way out.
    pub(in crate::app) paged_fit_mode_before_strip: Option<FitMode>,
    /// Lazily analysed panel-gutter ranges per page, `(start_frac, end_frac)` of
    /// the page height, feeding the keyboard panel-snap step. Filled on demand
    /// from already-decoded pixels; an empty list is a cached "analysed, none".
    /// PageId-keyed so folder refreshes stay safe.
    pub(in crate::app) strip_panel_gutters: HashMap<PageId, Arc<[(f32, f32)]>>,

    // Page turns inside the book.
    pub(in crate::app) transition: Option<Transition>,
    pub(in crate::app) pending_page_turn: Option<PendingPageTurn>,
    /// The book's record could not be read when it opened, so the automatic
    /// position is not saved over whatever is stored.
    pub(in crate::app) position_unknown: bool,
    /// How the current page was reached in Smart two-page mode. `Jump` for a
    /// freshly opened book: it opens at a remembered page, not at a spread.
    pub(in crate::app) smart_page_reached_by: PageTurnKind,
    /// The corrected texture each page on screen was last painted from. It
    /// stands in while another decode of the same page is being corrected.
    pub(in crate::app) adjusted_on_screen: HashMap<PageId, (TextureCacheKey, TextureHandle)>,
    /// Pictures a connected image tool made of this book's pages.
    pub(in crate::app) tool_pages: ToolPages,
    /// Zoom of the last settled paged paint (see `shown_zoom`).
    pub(in crate::app) painted_zoom: Option<f32>,
    /// Where the last settled paged paint put the current page or pair.
    pub(in crate::app) painted_spread: Option<Rect>,
    /// Whether that was taller than the viewer. Unlike the place it outlives a
    /// page turn, so a wheel still running does not turn the next page too.
    pub(in crate::app) spread_overflows_height: bool,
    /// Where the pages were before a zoom that is not painted yet, and the
    /// point it keeps in place (`None`: the middle of the viewer).
    pub(in crate::app) zoom_from: Option<(Rect, Option<Pos2>)>,
    pub(in crate::app) queued_page_turns: Option<QueuedPageTurns>,
    pub(in crate::app) page_turn_paint_hold: bool,
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    pub(in crate::app) page_turn_started_at: Option<(usize, Instant)>,

    // Prompts and requests bound to this book.
    pub(in crate::app) edge_prompt: Option<EdgePrompt>,
    /// A confirmation is bound to the source that produced its delete plan.
    pub(in crate::app) pending_delete_dialog: Option<PendingDeleteDialog>,
    pub(in crate::app) refresh_inflight: Option<RefreshTicket>,

    /// The thumbnail overview of this book: its grid state and thumbnails.
    pub(in crate::app) overview: OverviewSession,
    /// On-demand decoded frame caches and clocks for animated pages in this book.
    pub(in crate::app) animations: BookAnimationState,
}

impl ReaderSession {
    /// The session while no book is open. `target_long_edge` is the display
    /// target the next open plans its first-page seed decode for.
    pub(in crate::app) fn closed(settings: &AppSettings, target_long_edge: u32) -> Self {
        Self {
            source: None,
            book_id: None,
            open_origin: None,
            opened_path: None,
            current_page: 0,
            manual_zoom: 1.0,
            smart_spread_phase: 0,
            phase_on_screen: None,
            effects: settings.view_adjustments.effects(Default::default()),
            pan: Vec2::ZERO,
            last_nav_direction: NavigationDirection::Forward,
            target_long_edge,
            view_target_settle: ViewTargetSettle::default(),
            current_view_state: None,
            decoded_pages: LruCache::new(NonZeroUsize::new(DECODED_PAGE_ENTRIES).unwrap()),
            decoded_bytes: 0,
            page_metrics: HashMap::new(),
            strip_dims_revision: 0,
            strip_median_cache: Cell::new(None),
            strip_aspect_ratio_cache: Cell::new(None),
            page_errors: HashMap::new(),
            textures: LruCache::new(NonZeroUsize::new(TEXTURE_ENTRIES).unwrap()),
            deferred_worker_events: VecDeque::new(),
            debug_compare_inflight: HashSet::new(),
            strip_dim_hints: HashMap::new(),
            strip_dim_scan_started: false,
            strip_anchor: None,
            strip_position_dirty: false,
            strip_visible_indices: Vec::new(),
            strip_edge_overscroll_px: 0.0,
            strip_edge_overscroll_at: None,
            strip_scroll_pending_px: 0.0,
            strip_flick_pending_px: 0.0,
            paged_fit_mode_before_strip: None,
            strip_panel_gutters: HashMap::new(),
            transition: None,
            pending_page_turn: None,
            position_unknown: false,
            smart_page_reached_by: PageTurnKind::Jump,
            adjusted_on_screen: HashMap::new(),
            tool_pages: ToolPages::default(),
            painted_zoom: None,
            painted_spread: None,
            spread_overflows_height: false,
            zoom_from: None,
            queued_page_turns: None,
            page_turn_paint_hold: false,
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            page_turn_started_at: None,
            edge_prompt: None,
            pending_delete_dialog: None,
            refresh_inflight: None,
            overview: OverviewSession::default(),
            animations: BookAnimationState::default(),
        }
    }

    /// The session that replaces this one: `Some` when a book is installed,
    /// `None` when the current one closes. Everything starts fresh except what
    /// is handed over here.
    pub(in crate::app) fn successor(
        &mut self,
        settings: &AppSettings,
        next: Option<OpenedBook>,
    ) -> Self {
        let Some(book) = next else {
            // The next open plans its first-page seed decode at the last
            // display target (`start_source_task`), so a close keeps it.
            return Self::closed(settings, self.target_long_edge);
        };
        Self {
            book_id: Some(book.source.book_id().to_owned()),
            source: Some(book.source),
            open_origin: Some(book.origin),
            opened_path: Some(book.opened_path),
            current_page: book.current_page,
            manual_zoom: book.manual_zoom,
            smart_spread_phase: book.smart_spread_phase,
            last_nav_direction: book.last_nav_direction,
            strip_anchor: book.strip_anchor,
            position_unknown: book.position_unknown,
            // In strip mode the worker's visible-page hint is this window's
            // length (`visible_page_count`). The new book's first strip frame
            // lays out its own window; until then the outgoing one stands in,
            // as it always has, so a strip-to-strip switch loads the new book
            // with the same hint.
            strip_visible_indices: std::mem::take(&mut self.strip_visible_indices),
            ..Self::closed(settings, book.target_long_edge)
        }
    }
}

/// A book being installed, as `install_source` resolved it.
pub(in crate::app) struct OpenedBook {
    pub(in crate::app) source: SharedSource,
    pub(in crate::app) origin: OpenOrigin,
    pub(in crate::app) opened_path: PathBuf,
    pub(in crate::app) current_page: usize,
    pub(in crate::app) manual_zoom: f32,
    pub(in crate::app) smart_spread_phase: u8,
    pub(in crate::app) last_nav_direction: NavigationDirection,
    /// The seeded first page's target, or the preview target without a seed.
    pub(in crate::app) target_long_edge: u32,
    pub(in crate::app) strip_anchor: Option<StripAnchor>,
    /// See `ReaderSession::position_unknown`.
    pub(in crate::app) position_unknown: bool,
}

#[cfg(test)]
mod tests;
