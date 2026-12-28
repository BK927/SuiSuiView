use crate::core::formats::OPENABLE_FILE_EXTENSIONS;
use crate::core::source::BookSource;
use crate::core::state::{
    AppSettings, BookRecordInput, FastStartFailureNotice, FitMode, ReadingDirection, StateStore,
};
use crate::core::worker::{NavigationDirection, PageWorker, DEFAULT_TARGET_LONG_EDGE};
use crossbeam_channel::{unbounded, Receiver, Sender};
use debug_compare::{DebugCompareState, DebugCompareWorker};
use egui::{self, Pos2, Rect, Vec2};
use image_info::ImageInfoState;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ui::{
    BookmarkFilter, BookmarkRowsCache, BookmarkThumbnails, MissingBookmarkPages, SnapshotPageNames,
};

mod about;
mod add_plugin;
mod adjacent_seed;
mod adjustments;
mod animation;
mod background_job;
mod cache;
mod catalog;
mod commands;
mod context_menu;
mod debug_compare;
mod delete_dialog;
mod deletion;
mod edge_prompt;
mod external_open;
mod external_tool;
pub(crate) mod fast_start;
#[cfg(target_os = "windows")]
mod file_associations;
mod glow_scale;
mod gpu_paint;
mod gpu_recovery;
mod image_header;
mod image_info;
mod keyboard;
pub(crate) mod monitor_color;
mod navigation;
mod opening;
mod overview;
mod perf;
mod platform;
mod print;
mod realtime_sr;
mod refresh;
mod runtime;
mod scaler_catalog;
mod session;
mod settings;
mod settings_input;
mod settings_performance;
mod settings_plugins;
mod settings_reading;
mod settings_rendering;
mod settings_view;
mod sibling_books;
mod slideshow;
mod state_save;
mod texture_prewarm;
mod ui;
mod update_loop;
mod viewer;
#[cfg(target_os = "windows")]
pub(crate) mod win32_host;
mod window;
mod window_fit;
pub(crate) mod winit_host;
mod worker_events;
#[cfg(test)]
mod test_plugin_fake;
#[cfg(test)]
mod test_screen;

#[cfg(test)]
use crate::core::effects::{apply_effects_to_image, transformed_page_size, ViewEffects};
#[cfg(test)]
use crate::core::worker::preview_prefetch_indices;
pub(in crate::app) use adjacent_seed::{AdjacentSeedCache, AdjacentSeedEvent, SeededPreparedPage};
#[cfg(test)]
use cache::{
    automatic_total_budget_bytes_for, best_page_key_excluding_preview_fallback_in_cache,
    best_page_key_in_cache, cache_budget_bytes, final_quality_page_key_in_cache,
    lower_resolution_page_keys, page_cache_state_from_hit, prepared_target_intent_for_view,
    texture_cache_budget_bytes_for, texture_cache_budget_cap_bytes,
    touch_normal_navigation_page_keys,
};
pub(in crate::app) use cache::{
    effective_total_budget_bytes, gpu_intermediate_texture_budget_bytes,
    gpu_source_texture_budget_bytes, gpu_visual_needs_wgsl, rect_target_size,
    should_allow_cpu_display_upscale, PageCacheKey, TextureCacheKey, TextureEntry, TextureSampling,
    BYTES_PER_RGBA_PIXEL,
};
pub(in crate::app) use delete_dialog::PendingDeleteDialog;
pub(in crate::app) use edge_prompt::EdgePrompt;
pub(in crate::app) use glow_scale::{GlowScaleState, KernelChoice};
pub(crate) use opening::{start_startup_open_loader, StartupOpen};
pub(in crate::app) use opening::{LoaderEvent, OpenOrigin};

pub(crate) fn restart_current_process_into_glow(
    reopen_path: Option<&Path>,
) -> Result<(), String> {
    platform::restart_current_process_into_glow(reopen_path)
}
pub(in crate::app) use refresh::{RefreshOutcome, RefreshTicket};
#[cfg(test)]
use sibling_books::adjacent_sibling_book_paths;
pub(in crate::app) use sibling_books::adjacent_sibling_book_paths_ordered;
#[cfg(test)]
use sibling_books::sibling_book_path;
#[cfg(test)]
use viewer::{
    double_spread_indices, ordered_spread_indices, relative_difference,
    smart_spread_indices_for_metrics, transition_paint_params,
};
pub(in crate::app) use viewer::{
    texture_options_for_sampling, transition_screen_sign, worker_center_page_for_mode,
    CurrentViewState, PageMetrics, PageVisual, StripAnchor, StripDimScanWorker, Transition,
    ViewMode, ViewTargetSettle,
};

#[cfg(test)]
use crate::core::effects::ImageFilter;
#[cfg(test)]
use crate::core::effects::ViewTransform;
#[cfg(test)]
use commands::command_for_shortcut;
#[cfg(test)]
use commands::AppCommand;
pub(in crate::app) use keyboard::KeyboardLayer;
#[cfg(test)]
use platform::{
    korean_bold_font_candidates, korean_font_candidates, map_first_font, sanitize_font_name,
};
const STATE_SAVE_DEBOUNCE: Duration = Duration::from_millis(750);
pub(in crate::app) const TEXTURE_PRESENT_REPAINT_DELAY: Duration = Duration::from_millis(16);
pub(in crate::app) const SIBLING_BOOK_TURN_REPAINT_DELAY: Duration = Duration::from_millis(16);

#[derive(Debug, Clone)]
struct PendingBookmarkJump {
    book_id: String,
    path: PathBuf,
    page: usize,
    page_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowTitleSnapshot {
    title: String,
    page: usize,
    total_pages: usize,
}

impl WindowTitleSnapshot {
    fn matches(&self, title: &str, page: usize, total_pages: usize) -> bool {
        self.title == title && self.page == page && self.total_pages == total_pages
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BookmarkDeleteDialog {
    scope: BookmarkFilter,
    count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingPageTurn {
    target: usize,
    direction: NavigationDirection,
    kind: PageTurnKind,
}

/// How a page was reached, which decides what "the current page" of a Smart
/// two-page spread is (`settle_turned_spread_page`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageTurnKind {
    /// Next, previous and the other relative moves: the reader asked for a
    /// spread, not for one of its pages.
    Relative,
    /// Home, End, a page number, a bookmark or a thumbnail: that very page.
    Jump,
}

/// Page turns waiting behind the one still being decoded. `tapped`: a discrete
/// key press asked for them. The key release takes back only what a held key,
/// the wheel or a click queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct QueuedPageTurns {
    direction: NavigationDirection,
    remaining: usize,
    tapped: bool,
}

/// A sibling-book turn reserved behind the committed `pending_sibling_book_turn`
/// slot. `cancellable` records how it was asked for: auto-repeat under a held
/// key may be taken back by the key release; a discrete tap may not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct QueuedSiblingBookTurn {
    direction: isize,
    cancellable: bool,
}

pub struct SuiSuiViewApp {
    egui_ctx: egui::Context,
    store: StateStore,
    settings: AppSettings,
    settings_open: bool,
    settings_section: settings::SettingsSection,
    #[cfg(target_os = "windows")]
    file_association_selection: file_associations::FileAssociationSelection,
    #[cfg(target_os = "windows")]
    default_app_check: file_associations::DefaultAppCheck,
    #[cfg(target_os = "windows")]
    default_app_hint: file_associations::DefaultAppHint,
    pending_gpu_acceleration: Option<bool>,
    startup_reveal_pending: bool,
    // Set when the app asks to close (esc-to-quit, restart, etc). The winit
    // host reads this to exit; a ViewportCommand::Close is also sent.
    close_requested: bool,
    fast_start_failure_notice: Option<FastStartFailureNotice>,
    shortcut_capture: Option<settings_input::ShortcutCapture>,
    shortcut_conflict: Option<settings_input::ShortcutConflict>,
    shortcut_expanded_groups: HashSet<&'static str>,
    about_open: bool,
    about_section: about::AboutSection,
    image_info: ImageInfoState,
    worker: PageWorker,
    // The open pipeline outlives sessions: a request starts while the current
    // book is still shown and ends by installing the next one.
    loader_rx: Receiver<LoaderEvent>,
    loader_pending: bool,
    refresh_job: background_job::BackgroundJob<RefreshOutcome>,
    // First pages of the books beside the current one, prepared ahead so a
    // sibling turn can install without a cold decode. They serve the switch
    // itself, so they live outside the session.
    adjacent_seed_tx: Sender<AdjacentSeedEvent>,
    adjacent_seed_rx: Receiver<AdjacentSeedEvent>,
    adjacent_seed_generation: u64,
    adjacent_seed_generation_token: Arc<AtomicU64>,
    adjacent_seed_cache: Vec<AdjacentSeedCache>,
    pending_adjacent_seed_prefetch_at: Option<Instant>,
    ipc_listener: Option<crate::single_instance::IpcListener>,
    loader_generation: u64,
    /// Everything that belongs to the open book; replaced as a whole by
    /// `replace_session` when a book is installed or closed.
    session: session::ReaderSession,
    // The reader's layout choice outlives books: an open resolves it from the
    // book's record, a book without one keeps the view mode, a sibling open
    // inherits all three through `OpenViewFallback`, and they stay settable
    // while no book is open.
    view_mode: ViewMode,
    reading_direction: ReadingDirection,
    fit_mode: FitMode,
    /// When the last interactive zoom change happened, used to route WGSL
    /// downscaling through the cheap cached hardware-mipmap path while a zoom
    /// gesture is still in motion. Transient; never persisted.
    last_zoom_motion: Option<Instant>,
    /// Fractional wheel-notch carry for the CtrlWheel gesture accumulator:
    /// high-resolution wheels spread one notch over many frames, so whole
    /// gesture steps are emitted only as full notches accumulate. Transient.
    wheel_gesture_accum: f32,
    /// When the accumulator last saw input; a stale partial notch is dropped.
    wheel_gesture_last: Option<Instant>,
    adjustments: adjustments::AdjustmentWindow,
    last_viewer_size_points: Option<Vec2>,
    debug_compare: DebugCompareState,
    debug_compare_worker: Option<DebugCompareWorker>,
    /// Reply generation of the strip-prescan worker; it rises across sessions
    /// (see `replace_session`).
    strip_dim_scan_generation: u64,
    strip_dim_scan: Option<StripDimScanWorker>,
    animation_generation: u64,
    animation_worker: Option<animation::AnimationWorker>,
    /// Direction of the last strip scroll. Input continuity like the wheel
    /// accumulator: no book switch has ever reset it.
    strip_last_scroll_dir: NavigationDirection,
    bookmark_thumbnails: Option<BookmarkThumbnails>,
    /// The thumbnail overview's decode thread, started on first use. The
    /// overview's grid and thumbnails are per book, in the session.
    overview_worker: Option<overview::OverviewWorker>,
    /// A running slideshow. App state: it carries on into the next book.
    slideshow: Option<slideshow::SlideshowClock>,
    /// A text field had the keyboard when the last frame ended.
    was_typing: bool,
    /// Whether the folder dropped last is a plugin's.
    dropped_folder: background_job::BackgroundJob<(PathBuf, bool)>,
    /// The result of an "Open in external editor" still in progress.
    external_open: background_job::BackgroundJob<Result<(), String>>,
    /// The connected image tool and its run in progress.
    external_tool: external_tool::ExternalTool,
    page_tools: external_tool::PageTools,
    plugin_window: Option<add_plugin::PluginWindow>,
    /// The print dialog and job, while open; the slideshow waits for it.
    print_job: print::PrintJob,
    /// A delete of the current file still running; input waits for it.
    delete_job: Option<deletion::DeleteJob>,
    gpu_effects_available: bool,
    gpu_target_format: Option<wgpu::TextureFormat>,
    /// `None` without WGPU. Pages are drawn plainly until it is ready.
    effect_shader: Option<gpu_paint::EffectShader>,
    gpu_is_integrated: bool,
    /// Lazily compiled Glow draw-time kernel-upscale program, shared with the
    /// paint callbacks. Inert (and never compiled) unless Glow is the runtime
    /// renderer and a kernel filter is routed; latches `failed` on broken drivers.
    glow_scale: Arc<Mutex<GlowScaleState>>,
    // Sibling-book turns span the switches they cause: a turn reserved while
    // one book opens is driven after the next is installed.
    /// The one sibling-book turn that has been committed but not started yet.
    /// Unlike `queued_sibling_book_turns` a key release never takes it back --
    /// see `reserve_sibling_book_turn`.
    pending_sibling_book_turn: Option<isize>,
    queued_sibling_book_turns: VecDeque<QueuedSiblingBookTurn>,
    sibling_book_visual_pending: bool,
    sibling_book_wgpu_present_wait: Option<(u64, usize)>,
    sibling_book_visual_hold_until: Option<Instant>,
    source_task: background_job::BackgroundJob<opening::SourceTaskOutput>,
    source_task_failure_action: opening::OpenFailureAction,
    /// Why the last open failed, only while no book is open: the empty viewer
    /// shows it until the next open, as the toast is soon gone.
    open_failure: Option<String>,
    /// What to tell the reader once the book now opening is installed.
    open_notice: Option<String>,
    retry_loader: opening::LoaderJob,
    seeded_loader: opening::LoaderJob,
    /// Crosses a switch on purpose: the GPU cleanup it schedules also frees
    /// the outgoing book's large source textures in the renderer's pools.
    pending_original_inspection_cache_cleanup_at: Option<Instant>,
    pending_gpu_original_inspection_cleanup: bool,
    fullscreen: bool,
    maximized: bool,
    /// The host still hides the window and maximizes it with the reveal, so
    /// its present size is not the one the pages will be shown at.
    awaiting_maximized_reveal: bool,
    window_position_checked: bool,
    window_last_native_pixels_per_point: Option<f32>,
    window_size_save_block_until: Option<Instant>,
    view_target_update_block_until: Option<Instant>,
    window_dpi_size_guard: Option<window::WindowDpiSizeGuard>,
    window_stable_inner_size: Option<[f32; 2]>,
    window_title: Option<WindowTitleSnapshot>,
    top_bar_auto_hide_until: Option<Instant>,
    status: String,
    status_updated_at: Instant,
    toast: String,
    toast_updated_at: Instant,
    pending_state_save_at: Option<Instant>,
    state_save_failures: state_save::SaveFailures,
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    open_to_first_visible_trace: Option<perf::OpenToFirstVisibleTrace>,
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    auto_page_turn_driver: Option<perf::AutoPageTurnDriver>,
    catalog: catalog::CatalogPanel,
    bookmark_popover_open: bool,
    bookmark_popover_pos: Pos2,
    bookmark_popover_anchor: Option<Rect>,
    bookmark_filter: BookmarkFilter,
    bookmark_search: String,
    bookmark_delete_dialog: Option<BookmarkDeleteDialog>,
    bookmark_rows: BookmarkRowsCache,
    /// Bookmark paths (`known_path`) a jump found missing on disk this run, so
    /// the list can mark them without checking files itself. Never saved.
    missing_bookmark_files: HashSet<String>,
    /// Bookmarked pages a jump found missing from their book this run, so
    /// the list can mark them while another book is open. Never saved.
    missing_bookmark_pages: MissingBookmarkPages,
    /// The open book's page names, for the list's missing-page marks.
    bookmark_snapshot_pages: SnapshotPageNames,
    /// A request for the next session, consumed when that book installs.
    pending_bookmark_jump: Option<PendingBookmarkJump>,
}

fn install_ipc_wake_callback(
    listener: &crate::single_instance::IpcListener,
    egui_ctx: &egui::Context,
) {
    let egui_ctx = egui_ctx.clone();
    listener.set_wake_callback(move || egui_ctx.request_repaint());
}

impl SuiSuiViewApp {
    pub(crate) fn new(
        runtime: runtime::AppRuntime,
        store: StateStore,
        ipc_listener: Option<crate::single_instance::IpcListener>,
        startup_open_path: Option<PathBuf>,
        startup_open: Option<StartupOpen>,
    ) -> Self {
        let app_started = Instant::now();
        let egui_ctx = runtime.egui_ctx().clone();
        let startup_reveal_pending =
            runtime.startup_reveal() == runtime::StartupReveal::AfterFirstFrame;
        platform::install_app_fonts(&egui_ctx);
        ui::apply_app_theme(&egui_ctx);
        // Its Ctrl+Plus and Ctrl+Minus scale the interface; here they zoom the page.
        egui_ctx.options_mut(|options| options.zoom_with_keyboard = false);
        let startup_open_parts = startup_open.map(StartupOpen::into_parts);
        let (loader_rx, loader_generation, loader_pending, startup_open_trace) =
            match startup_open_parts {
                Some(parts) => (
                    parts.loader_rx,
                    parts.generation,
                    true,
                    Some((parts.origin, parts.started_at)),
                ),
                None => {
                    let (_loader_tx, loader_rx) = unbounded();
                    (loader_rx, 0, false, None)
                }
            };
        let (adjacent_seed_tx, adjacent_seed_rx) = unbounded();
        let settings = store.settings().clone();
        let fast_start_failure_notice = store.fast_start_failure_notice().cloned();
        let initial_window_size = store.window_placement().inner_size;
        platform::apply_window_level(&egui_ctx, settings.always_on_top);
        if let Some(listener) = ipc_listener.as_ref() {
            install_ipc_wake_callback(listener, &egui_ctx);
        }
        let mut app = Self {
            egui_ctx: egui_ctx.clone(),
            store,
            settings: settings.clone(),
            settings_open: false,
            settings_section: settings::SettingsSection::default(),
            #[cfg(target_os = "windows")]
            file_association_selection: file_associations::FileAssociationSelection::default(),
            #[cfg(target_os = "windows")]
            default_app_check: file_associations::DefaultAppCheck::default(),
            #[cfg(target_os = "windows")]
            default_app_hint: file_associations::DefaultAppHint::default(),
            pending_gpu_acceleration: None,
            startup_reveal_pending,
            close_requested: false,
            fast_start_failure_notice,
            shortcut_capture: None,
            shortcut_conflict: None,
            shortcut_expanded_groups: HashSet::new(),
            about_open: false,
            about_section: about::AboutSection::default(),
            image_info: ImageInfoState::new(),
            worker: PageWorker::new(egui_ctx.clone()),
            loader_rx,
            loader_pending,
            refresh_job: Default::default(),
            adjacent_seed_tx,
            adjacent_seed_rx,
            adjacent_seed_generation: 0,
            adjacent_seed_generation_token: Arc::new(AtomicU64::new(0)),
            adjacent_seed_cache: Vec::new(),
            pending_adjacent_seed_prefetch_at: None,
            ipc_listener,
            loader_generation,
            session: session::ReaderSession::closed(&settings, DEFAULT_TARGET_LONG_EDGE),
            view_mode: ViewMode::Single,
            reading_direction: ReadingDirection::default(),
            fit_mode: FitMode::default(),
            last_zoom_motion: None,
            wheel_gesture_accum: 0.0,
            wheel_gesture_last: None,
            adjustments: adjustments::AdjustmentWindow::default(),
            last_viewer_size_points: None,
            debug_compare: DebugCompareState::default(),
            debug_compare_worker: None,
            strip_dim_scan_generation: 0,
            strip_dim_scan: None,
            animation_generation: 0,
            animation_worker: None,
            strip_last_scroll_dir: NavigationDirection::Forward,
            bookmark_thumbnails: None,
            overview_worker: None,
            slideshow: None,
            was_typing: false,
            dropped_folder: Default::default(),
            external_open: Default::default(),
            external_tool: Default::default(),
            page_tools: external_tool::PageTools::current(),
            plugin_window: None,
            print_job: Default::default(),
            delete_job: None,
            // Both stages start on Glow; the WGPU stage patches these in
            // `begin_handoff` once its render state is available.
            gpu_effects_available: false,
            gpu_target_format: None,
            effect_shader: None,
            gpu_is_integrated: false,
            glow_scale: Arc::new(Mutex::new(GlowScaleState::new())),
            pending_sibling_book_turn: None,
            queued_sibling_book_turns: VecDeque::new(),
            sibling_book_visual_pending: false,
            sibling_book_wgpu_present_wait: None,
            sibling_book_visual_hold_until: None,
            source_task: Default::default(),
            source_task_failure_action: opening::OpenFailureAction::KeepCurrent,
            open_failure: None,
            open_notice: None,
            retry_loader: Default::default(),
            seeded_loader: Default::default(),
            pending_original_inspection_cache_cleanup_at: None,
            pending_gpu_original_inspection_cleanup: false,
            fullscreen: false,
            maximized: false,
            awaiting_maximized_reveal: false,
            window_position_checked: false,
            window_last_native_pixels_per_point: None,
            window_size_save_block_until: None,
            view_target_update_block_until: None,
            window_dpi_size_guard: None,
            window_stable_inner_size: initial_window_size,
            window_title: None,
            top_bar_auto_hide_until: None,
            status: String::new(),
            status_updated_at: Instant::now(),
            toast: String::new(),
            toast_updated_at: Instant::now(),
            pending_state_save_at: None,
            state_save_failures: state_save::SaveFailures::default(),
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            open_to_first_visible_trace: None,
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            auto_page_turn_driver: perf::AutoPageTurnDriver::from_env(),
            catalog: catalog::CatalogPanel::default(),
            bookmark_popover_open: false,
            bookmark_popover_pos: Pos2::new(900.0, 72.0),
            bookmark_popover_anchor: None,
            bookmark_filter: BookmarkFilter::default(),
            bookmark_search: String::new(),
            bookmark_delete_dialog: None,
            bookmark_rows: BookmarkRowsCache::default(),
            missing_bookmark_files: HashSet::new(),
            missing_bookmark_pages: MissingBookmarkPages::default(),
            bookmark_snapshot_pages: SnapshotPageNames::default(),
            pending_bookmark_jump: None,
        };
        if let Some((origin, started_at)) = startup_open_trace {
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            {
                app.open_to_first_visible_trace = Some(perf::OpenToFirstVisibleTrace::new_at(
                    origin.perf_label(),
                    started_at,
                ));
            }
            #[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
            let _ = (origin, started_at);
            app.set_status(app.i18n().text("status.opening"));
            egui_ctx.request_repaint();
        } else if let Some(path) = startup_open_path {
            app.open_path(path);
        }
        #[cfg(target_os = "windows")]
        app.start_default_app_hint_check();
        external_open::spawn_startup_cleanup();
        // Through the thumbnail worker, so the cleanup is ordered with its
        // thumbnail writes. Test apps skip it: their stores are not the
        // process-wide test thumbnail cache's, which belongs to the thumbnail
        // tests that hold its lock, and a marker left there would make them
        // delete those tests' files.
        #[cfg(not(test))]
        {
            let store = app.store.fork_for_background();
            app.ensure_bookmark_thumbnails().recover_pending_cleanup(store);
        }
        perf::record_app_new(app_started);
        app
    }

    fn ensure_debug_compare_worker(&mut self) -> &DebugCompareWorker {
        self.debug_compare_worker
            .get_or_insert_with(|| DebugCompareWorker::new(self.egui_ctx.clone()))
    }

    fn ensure_bookmark_thumbnails(&mut self) -> &mut BookmarkThumbnails {
        self.bookmark_thumbnails
            .get_or_insert_with(|| BookmarkThumbnails::new(self.egui_ctx.clone()))
    }

    fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
        self.status_updated_at = Instant::now();
    }

    fn notify(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.status = message.clone();
        self.status_updated_at = Instant::now();
        if self.settings.show_toasts {
            self.toast = message;
            self.toast_updated_at = Instant::now();
        }
    }

    fn notify_state_save_failed(&mut self, error: &std::io::Error) {
        let message = state_save_failure_text(self.i18n(), error);
        self.notify(message);
    }

    fn persist_reading_position(&mut self) {
        if !self.settings.auto_save_reading_position || self.session.position_unknown {
            return;
        }
        // A failure is already shown and scheduled for retry.
        let _ = self.write_current_book_record();
    }

    /// Writes the current book's record unconditionally. Automatic reading-position
    /// saves go through `persist_reading_position`, which honors the
    /// auto-save-reading-position setting; explicit actions (adding a bookmark) call
    /// this directly so the book is always persisted regardless of that setting.
    /// A failed write stays pending and is retried like a deferred save
    /// (`retry_state_save_later`, which also shows the failure).
    fn write_current_book_record(&mut self) -> std::io::Result<()> {
        let Some(source) = self.session.source.as_ref() else {
            return Ok(());
        };
        self.session.strip_position_dirty = false;
        let path = self.current_bookmark_path(source.as_ref()).to_path_buf();
        let (last_page, strip_offset_frac) = self.persisted_position(source.as_ref());
        let result = self.store.upsert_book_record(BookRecordInput {
            book_id: source.book_id(),
            title: source.title(),
            last_page,
            last_page_name: self.current_reading_position_page_name(source.as_ref(), last_page),
            total_pages: source.page_count(),
            path: &path,
            reading_direction: self.reading_direction,
            fit_mode: self.fit_mode,
            manual_zoom: self.current_bookmark_manual_zoom(),
            view_mode: Some(self.view_mode.token()),
            strip_offset_frac,
            smart_spread_phase: self.session.smart_spread_phase,
        });
        if let Err(error) = result {
            self.retry_state_save_later(&error);
            return Err(error);
        }
        // The debounce timer covers the pending book record *and* a dirty
        // `state.json` (window geometry). Writing the record here settles only the
        // first half, so blanking the timer used to drop a window move/resize made
        // in the same debounce window. Flushing settles both and clears it.
        self.flush_deferred_state_save();
        Ok(())
    }

    fn persist_reading_position_deferred(&mut self) {
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        self.session.strip_position_dirty = false;
        if !self.settings.auto_save_reading_position || self.session.position_unknown {
            return;
        }
        let path = self.current_bookmark_path(source.as_ref()).to_path_buf();
        let (last_page, strip_offset_frac) = self.persisted_position(source.as_ref());
        let changed = self.store.upsert_book_record_deferred(BookRecordInput {
            book_id: source.book_id(),
            title: source.title(),
            last_page,
            last_page_name: self.current_reading_position_page_name(source.as_ref(), last_page),
            total_pages: source.page_count(),
            path: &path,
            reading_direction: self.reading_direction,
            fit_mode: self.fit_mode,
            manual_zoom: self.current_bookmark_manual_zoom(),
            view_mode: Some(self.view_mode.token()),
            strip_offset_frac,
            smart_spread_phase: self.session.smart_spread_phase,
        });
        if changed {
            self.schedule_deferred_state_save();
        }
    }

    pub(in crate::app) fn schedule_deferred_state_save(&mut self) {
        self.pending_state_save_at = Some(Instant::now() + STATE_SAVE_DEBOUNCE);
        self.egui_ctx.request_repaint_after(STATE_SAVE_DEBOUNCE);
    }

    fn current_bookmark_path<'a>(&'a self, source: &'a dyn BookSource) -> &'a Path {
        if self.session.open_origin == Some(OpenOrigin::SingleImage) {
            return self
                .session
                .opened_path
                .as_deref()
                .unwrap_or_else(|| source.source_path());
        }
        source.source_path()
    }

    /// The path that reopens the current book (a renderer restart relaunches
    /// with it). A single image's book is opened by an image; if that file has
    /// gone since, reopen its folder at the page now shown rather than fail on
    /// the missing file. Only the relaunch changes: the record and bookmarks
    /// stay keyed by the image the book was opened from.
    fn reopen_path(&self) -> Option<PathBuf> {
        let opened = self.session.opened_path.as_deref()?;
        let current_page_file = self
            .session
            .source
            .as_ref()
            .and_then(|source| source.page_file_path(self.session.current_page));
        Some(reopen_path_for(
            self.session.open_origin,
            opened,
            current_page_file,
            Path::exists,
        ))
    }

    /// Page-name identity for automatic resume. Manual page bookmarks keep
    /// their own `page_name` and are remapped separately when a source opens.
    fn current_reading_position_page_name<'a>(
        &self,
        source: &'a dyn BookSource,
        page: usize,
    ) -> Option<&'a str> {
        reading_position_page_name_for_open(
            self.session.open_origin,
            self.settings.remember_archive_page_name,
            source,
            page,
        )
    }

    /// Page index and strip-anchor offset to persist for the current view. In
    /// vertical-strip mode the anchor (viewport-top) page and its offset are
    /// saved so restore rebuilds the exact scroll; paged modes — and a strip
    /// anchor whose page has vanished — fall back to the derived current page
    /// with no offset.
    fn persisted_position(&self, source: &dyn BookSource) -> (usize, Option<f32>) {
        let anchor_index = self
            .session
            .strip_anchor
            .as_ref()
            .and_then(|anchor| source.page_index_for_id(anchor.page_id));
        strip_persist_target(
            self.view_mode == ViewMode::VerticalStrip,
            self.session.strip_anchor.map(|anchor| anchor.offset_frac),
            anchor_index,
            self.session.current_page,
        )
    }

    fn current_bookmark_manual_zoom(&self) -> Option<f32> {
        (self.settings.remember_zoom_per_book && self.fit_mode == FitMode::Manual)
            .then_some(self.session.manual_zoom)
    }

    fn flush_deferred_state_save_if_due(&mut self) {
        let Some(save_at) = self.pending_state_save_at else {
            return;
        };
        if Instant::now() >= save_at {
            self.flush_deferred_state_save();
        }
    }

    fn flush_deferred_state_save(&mut self) {
        if self.session.strip_position_dirty {
            self.session.strip_position_dirty = false;
            self.persist_reading_position_deferred();
        }
        if self.pending_state_save_at.is_none() {
            return;
        }
        match self.store.flush() {
            Ok(()) => {
                self.pending_state_save_at = None;
                self.state_save_failures.record_success();
            }
            Err(error) => self.retry_state_save_later(&error),
        }
    }

    /// Keep a failed save pending and retry it later. The wait grows with each
    /// consecutive failure and the failure is shown only when it is new (see
    /// `state_save`); a new change still reschedules the save at the debounce
    /// delay (`persist_reading_position_deferred`, window placement).
    fn retry_state_save_later(&mut self, error: &std::io::Error) {
        let message = state_save_failure_text(self.i18n(), error);
        let retry = self
            .state_save_failures
            .record_failure(&message, STATE_SAVE_DEBOUNCE);
        self.pending_state_save_at = Some(Instant::now() + retry.delay);
        self.egui_ctx.request_repaint_after(retry.delay);
        if retry.notify {
            self.notify(message);
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        // A drop is not queued, so one made while a delete runs is ignored
        // like a click.
        if self.delete_in_progress() {
            return;
        }
        if let Some(Ok((path, is_plugin))) = self.dropped_folder.poll() {
            if !(is_plugin && self.open_plugin_window(ctx, &path)) {
                self.open_path(path);
            }
        }
        let dropped_files = ctx.input(|input| input.raw.dropped_files.clone());
        let Some(path) = dropped_files.into_iter().find_map(|dropped| dropped.path) else {
            return;
        };
        self.dropped_folder.cancel();
        let extension = path.extension().map(|extension| extension.to_ascii_lowercase());
        match extension.as_deref().and_then(|extension| extension.to_str()) {
            Some("json") if self.open_plugin_window(ctx, &path) => {}
            Some(extension)
                if extension == "json" || OPENABLE_FILE_EXTENSIONS.contains(&extension) =>
            {
                self.open_path(path);
            }
            // Perhaps a folder, and perhaps on a drive that has to wake up.
            _ => self.dropped_folder.request(ctx, move || {
                let is_plugin = crate::core::plugin::install::manifest_path(&path).is_some();
                (path, is_plugin)
            }),
        }
    }

    fn close_book(&mut self, status: impl Into<String>) {
        self.flush_deferred_state_save();
        let clear_started = Instant::now();
        let worker_cleared = self.worker.clear_book_blocking();
        perf::record_close_book_worker_clear(clear_started, worker_cleared);
        self.clear_local_book_state(status);
        if !worker_cleared {
            self.set_status(self.i18n().text("status.close_still_decoding"));
        }
    }

    /// Note that the known page-dimension set changed (page_metrics or
    /// strip_dim_hints); invalidates the strip's cached median dims.
    pub(in crate::app) fn note_strip_dims_changed(&mut self) {
        self.session.strip_dims_revision = self.session.strip_dims_revision.wrapping_add(1);
    }

    /// Replace the open book's session: `Some` installs a book, `None` closes
    /// it. The outgoing session drops with everything it held for its book;
    /// `ReaderSession::successor` is where the little that crosses is handed on.
    fn replace_session(&mut self, next: Option<session::OpenedBook>) {
        // Strip dimension hints come back tagged with the generation they were
        // requested under. The counter stays on the app so it keeps rising
        // across sessions and replies for the outgoing book are rejected
        // instead of landing in the new one.
        self.strip_dim_scan_generation = self.strip_dim_scan_generation.wrapping_add(1);
        if let Some(worker) = self.strip_dim_scan.as_ref() {
            worker.set_generation(self.strip_dim_scan_generation);
        }
        self.bump_animation_generation();
        // A parked image-info request would keep the outgoing book open.
        self.image_info.clear();
        self.session = self.session.successor(&self.settings, next);
    }

    fn clear_local_book_state(&mut self, status: impl Into<String>) {
        self.source_task.cancel();
        self.retry_loader.cancel();
        self.seeded_loader.cancel();
        self.loader_generation = self.loader_generation.wrapping_add(1);
        self.loader_pending = false;
        self.open_failure = None;
        self.open_notice = None;
        self.bookmark_rows.clear();
        self.pending_bookmark_jump = None;
        self.replace_session(None);
        if let Some(thumbnails) = self.bookmark_thumbnails.as_mut() {
            thumbnails.clear();
        }
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        {
            self.open_to_first_visible_trace = None;
        }
        self.clear_pending_sibling_book_turns();
        self.sibling_book_visual_pending = false;
        self.sibling_book_wgpu_present_wait = None;
        self.sibling_book_visual_hold_until = None;
        self.clear_adjacent_seed_cache();
        self.notify(status);
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
    }

    fn toggle_maximized(&mut self, ctx: &egui::Context) {
        self.maximized = !self.maximized;
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(self.maximized));
    }

    fn open_current_in_file_manager(&mut self) {
        let i18n = self.i18n();
        let Some(target) = self.current_file_manager_target() else {
            self.notify(i18n.text("status.reveal_no_file"));
            return;
        };
        let message = match platform::reveal_in_file_manager(&target) {
            Ok(()) => i18n.with_vars(
                "status.reveal_opened",
                &[("path", target.display().to_string())],
            ),
            Err(error) => i18n.with_vars("status.reveal_failed", &[("error", error)]),
        };
        self.notify(message);
    }

    fn current_file_manager_target(&self) -> Option<PathBuf> {
        let source = self.session.source.as_ref()?;
        match self.session.open_origin? {
            OpenOrigin::ZipCbz | OpenOrigin::PluginFile => Some(source.source_path().to_path_buf()),
            OpenOrigin::Folder | OpenOrigin::SingleImage => {
                source.page_file_path(self.session.current_page)
            }
            OpenOrigin::PluginRemote => None,
        }
    }

    fn copy_current_path(&mut self) {
        let i18n = self.i18n();
        let page = self.session.current_page;
        let Some(text) = self
            .session
            .source
            .as_ref()
            .and_then(|source| source.page_display_path(page))
        else {
            self.notify(i18n.text("status.copy_path_none"));
            return;
        };
        self.notify(match platform::copy_text_to_clipboard(&text) {
            Ok(()) => i18n.text("status.copy_path_done"),
            Err(error) => i18n.with_vars("status.copy_path_failed", &[("error", error)]),
        });
    }

    fn copy_current_page_image(&mut self) {
        let i18n = self.i18n();
        let Some(image) =
            self.effected_page_image(self.session.current_page, self.session.target_long_edge)
        else {
            self.notify(i18n.text("status.copy_page_not_ready"));
            return;
        };
        self.notify(match platform::copy_color_image_to_clipboard(&image) {
            Ok(()) => i18n.text("status.copy_page_done"),
            Err(error) => i18n.with_vars("status.copy_page_failed", &[("error", error)]),
        });
    }

    fn copy_current_spread_image(&mut self) {
        let i18n = self.i18n();
        let indices = self.spread_indices();
        let Some(image) = self.compose_spread_image(&indices, self.session.target_long_edge) else {
            self.notify(i18n.text("status.copy_display_not_ready"));
            return;
        };
        self.notify(match platform::copy_color_image_to_clipboard(&image) {
            Ok(()) => i18n.text("status.copy_display_done"),
            Err(error) => i18n.with_vars("status.copy_display_failed", &[("error", error)]),
        });
    }

    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    fn drive_auto_page_turn_diagnostics(&mut self, ctx: &egui::Context) {
        let Some(driver) = self.auto_page_turn_driver.as_mut() else {
            return;
        };
        match driver.update(self.session.source.is_some(), Instant::now()) {
            perf::AutoPageTurnAction::Wait(delay) => ctx.request_repaint_after(delay),
            perf::AutoPageTurnAction::Turn => {
                self.next_page();
                ctx.request_repaint();
            }
            perf::AutoPageTurnAction::Close => {
                self.auto_page_turn_driver = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

impl Drop for SuiSuiViewApp {
    fn drop(&mut self) {
        let shutdown_started = Instant::now();
        if self.adjustments.save_at.take().is_some() {
            let settings = self.with_stored_renderer(self.settings.clone());
            if let Err(error) = self.store.update_settings(settings) {
                self.notify_state_save_failed(&error);
            }
        }
        self.stop_tool_before_exit();
        let page_worker_stopped = self.worker.request_shutdown();
        let debug_compare_stopped = self
            .debug_compare_worker
            .as_mut()
            .is_none_or(DebugCompareWorker::request_shutdown);
        let thumbnails_stopped = self
            .bookmark_thumbnails
            .as_mut()
            .is_none_or(BookmarkThumbnails::request_shutdown);
        self.wait_for_delete_before_exit();
        self.flush_deferred_state_save();
        perf::record_app_shutdown(
            shutdown_started,
            self.session.source.is_some(),
            page_worker_stopped,
            debug_compare_stopped,
            thumbnails_stopped,
        );
        perf::flush();
    }
}

impl SuiSuiViewApp {
    fn drain_ipc_open_requests(&mut self, ctx: &egui::Context) {
        // A forwarded open waits in the queue while a delete runs; the delete's
        // result requests the repaint that resumes it.
        if self.delete_in_progress() {
            return;
        }
        // Consume exactly one request per frame. This preserves FIFO order and
        // prevents a later focus-only request (`None`) from erasing a file open.
        // The repaint below advances any requests still queued behind it.
        let Some(request) = self
            .ipc_listener
            .as_ref()
            .and_then(|listener| listener.try_recv().ok())
        else {
            return;
        };
        if let Some(path) = request {
            self.open_path(path);
        }
        // Restore first: Visible(true)/Focus alone do not un-minimize an iconic
        // window, so a forwarded open would land while the window stays in the
        // taskbar.
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn refresh_single_instance_listener(&mut self) {
        if !self.settings.single_instance {
            self.ipc_listener = None;
            return;
        }
        if self.ipc_listener.is_none() {
            let ipc_key = self.store.path().display().to_string();
            let claim = crate::single_instance::InstanceClaim::hold(&ipc_key);
            let listener = crate::single_instance::start_listener(&ipc_key, claim);
            install_ipc_wake_callback(&listener, &self.egui_ctx);
            self.ipc_listener = Some(listener);
        }
    }

    fn settings_is_capturing_keyboard(&self) -> bool {
        self.settings_open && self.shortcut_capture.is_some()
    }

    fn update_window_title(&mut self, ctx: &egui::Context) {
        let Some(source) = self.session.source.as_ref() else {
            if self
                .window_title
                .as_ref()
                .is_some_and(|title| title.matches("", 0, 0))
            {
                return;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Title("SuiSuiView".to_owned()));
            self.window_title = Some(WindowTitleSnapshot {
                title: String::new(),
                page: 0,
                total_pages: 0,
            });
            return;
        };

        let title = source.title();
        let page = self.session.current_page + 1;
        let total_pages = source.page_count();
        if self
            .window_title
            .as_ref()
            .is_some_and(|snapshot| snapshot.matches(title, page, total_pages))
        {
            return;
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "SuiSuiView - {} [{} / {}]",
            title, page, total_pages
        )));
        self.window_title = Some(WindowTitleSnapshot {
            title: title.to_owned(),
            page,
            total_pages,
        });
    }
}

/// Decide the persisted (page, strip offset) for a view. Vertical-strip mode
/// with a resolvable anchor persists the anchor page plus its offset so the
/// exact scroll is restored; every other case (paged modes, or a strip anchor
/// whose page vanished) persists the current page with no offset. Pure so the
/// anchor-vs-current coherence is unit-testable.
fn strip_persist_target(
    is_strip: bool,
    anchor_offset: Option<f32>,
    anchor_index: Option<usize>,
    current_page: usize,
) -> (usize, Option<f32>) {
    match (is_strip, anchor_index, anchor_offset) {
        (true, Some(index), Some(offset)) => (index, Some(offset)),
        _ => (current_page, None),
    }
}

/// The state store reports another instance holding or changing the data as
/// `WouldBlock` and an unreadable file as `InvalidData`. Its raw error texts
/// are English and may carry JSON positions, so they are not shown.
fn state_save_failure_text(i18n: crate::core::i18n::I18n, error: &std::io::Error) -> String {
    let reason = match error.kind() {
        std::io::ErrorKind::WouldBlock => i18n.text("status.state_save_error.busy"),
        std::io::ErrorKind::InvalidData => i18n.text("status.state_save_error.damaged"),
        // Windows errors such as a full disk or a denied write carry the
        // system's own message in the Windows display language; SuiSuiView's
        // own error strings are English details and stay hidden.
        _ if error.raw_os_error().is_some() => i18n.with_vars(
            "status.state_save_error.windows",
            &[("error", error.to_string())],
        ),
        _ => i18n.text("status.state_save_error.other"),
    };
    i18n.with_vars("status.state_save_failed", &[("error", reason)])
}

/// See `SuiSuiViewApp::reopen_path`. `exists` is checked only for a single
/// image's book, whose opened image can be deleted while its folder stays.
fn reopen_path_for(
    origin: Option<OpenOrigin>,
    opened: &Path,
    current_page_file: Option<PathBuf>,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    if origin == Some(OpenOrigin::SingleImage) && !exists(opened) {
        if let Some(current) = current_page_file {
            return current;
        }
    }
    opened.to_path_buf()
}

fn reading_position_page_name_for_open(
    origin: Option<OpenOrigin>,
    remember_archive_page_name: bool,
    source: &dyn BookSource,
    page: usize,
) -> Option<&str> {
    match origin {
        // A folder's content fingerprint changes whenever its page set changes.
        // Saving the name unconditionally lets automatic resume follow the same
        // file after adoption re-keys the record onto the new fingerprint.
        Some(OpenOrigin::Folder) => source.page_name(page),
        Some(OpenOrigin::ZipCbz | OpenOrigin::PluginFile | OpenOrigin::PluginRemote)
            if remember_archive_page_name =>
        {
            source.page_name(page)
        }
        Some(
            OpenOrigin::ZipCbz
            | OpenOrigin::PluginFile
            | OpenOrigin::PluginRemote
            | OpenOrigin::SingleImage,
        )
        | None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::commands::DeleteMode;
    use super::perf::PageCacheState;
    use super::{
        adjacent_sibling_book_paths, adjacent_sibling_book_paths_ordered, apply_effects_to_image,
        best_page_key_excluding_preview_fallback_in_cache, best_page_key_in_cache,
        command_for_shortcut, double_spread_indices, final_quality_page_key_in_cache,
        korean_bold_font_candidates, korean_font_candidates, lower_resolution_page_keys,
        map_first_font,
        ordered_spread_indices, page_cache_state_from_hit, platform,
        prepared_target_intent_for_view, preview_prefetch_indices, relative_difference,
        sanitize_font_name, should_allow_cpu_display_upscale, sibling_book_path,
        smart_spread_indices_for_metrics, texture_cache_budget_bytes_for,
        touch_normal_navigation_page_keys, transformed_page_size, transition_paint_params,
        transition_screen_sign, worker_center_page_for_mode, AppCommand, ImageFilter, PageCacheKey,
        PageMetrics, TextureCacheKey, TextureSampling, ViewEffects, ViewMode, ViewTransform,
    };
    use crate::core::source::PageId;
    use crate::core::state::{
        AppSettings, CacheMemoryMode, CpuScaleFilter, FitMode, KeyCode, KeyShortcut,
        PageTransitionStyle, ReadingDirection, RendererMode, AMPLE_TOTAL_BUDGET_BYTES,
        MANUAL_CACHE_MB_MAX, MANUAL_CACHE_MB_MIN, SAVER_TOTAL_BUDGET_BYTES,
        STANDARD_TOTAL_BUDGET_BYTES,
    };
    use crate::core::worker::{
        DecodeBackend, DecodeOptions, DecodeStrategy, NavigationDirection, PagePixels,
        PreparedPage, MAX_TARGET_LONG_EDGE, PREVIEW_TARGET_LONG_EDGE,
    };
    use egui::{Color32, ColorImage, Pos2, Rect, Vec2};
    use lru::LruCache;
    use std::collections::HashMap;
    use std::fs;
    use std::num::NonZeroUsize;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn strip_persist_target_uses_anchor_page_and_offset_in_strip_mode() {
        use super::strip_persist_target;

        // Strip mode with a resolvable anchor persists the anchor page + offset,
        // not the derived current (viewport-center) page.
        assert_eq!(
            strip_persist_target(true, Some(0.3), Some(5), 8),
            (5, Some(0.3))
        );
        // A vanished anchor (no index) falls back to the current page, no offset.
        assert_eq!(strip_persist_target(true, Some(0.3), None, 8), (8, None));
        // Paged modes always persist the current page with no offset.
        assert_eq!(
            strip_persist_target(false, Some(0.3), Some(5), 8),
            (8, None)
        );
        assert_eq!(strip_persist_target(false, None, None, 8), (8, None));
    }

    #[test]
    fn reopen_moves_off_a_vanished_opened_image_only() {
        use super::{reopen_path_for, OpenOrigin};

        let opened = Path::new("C:/books/folder/002.jpg");
        let shown = Some(PathBuf::from("C:/books/folder/005.jpg"));
        let gone = |_: &Path| false;
        let kept = |_: &Path| true;

        // The opened image is gone: reopen the folder at the page shown.
        assert_eq!(
            reopen_path_for(Some(OpenOrigin::SingleImage), opened, shown.clone(), gone),
            PathBuf::from("C:/books/folder/005.jpg")
        );
        // Still there: reopen exactly what was opened.
        assert_eq!(
            reopen_path_for(Some(OpenOrigin::SingleImage), opened, shown.clone(), kept),
            opened
        );
        // No page file to fall back to: keep the opened path.
        assert_eq!(
            reopen_path_for(Some(OpenOrigin::SingleImage), opened, None, gone),
            opened
        );
        // Other books reopen their own path without a file check.
        let folder = Path::new("C:/books/folder");
        assert_eq!(
            reopen_path_for(Some(OpenOrigin::Folder), folder, shown, |_| {
                panic!("only a single image's book checks its file")
            }),
            folder
        );
    }

    #[test]
    fn automatic_resume_page_name_is_always_saved_for_folders_and_setting_gated_for_archives() {
        use super::{reading_position_page_name_for_open, OpenOrigin};
        use crate::core::source::{BookSource, SourceError};

        struct NamedSource;
        impl BookSource for NamedSource {
            fn title(&self) -> &str {
                "named"
            }

            fn source_path(&self) -> &Path {
                Path::new("named")
            }

            fn book_id(&self) -> &str {
                "named"
            }

            fn page_count(&self) -> usize {
                1
            }

            fn page_name(&self, index: usize) -> Option<&str> {
                (index == 0).then_some("001.jpg")
            }

            fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
                Ok(Vec::new())
            }
        }

        let source = NamedSource;
        assert_eq!(
            reading_position_page_name_for_open(Some(OpenOrigin::Folder), false, &source, 0),
            Some("001.jpg")
        );
        assert_eq!(
            reading_position_page_name_for_open(Some(OpenOrigin::Folder), true, &source, 0),
            Some("001.jpg")
        );
        assert_eq!(
            reading_position_page_name_for_open(Some(OpenOrigin::ZipCbz), false, &source, 0),
            None
        );
        assert_eq!(
            reading_position_page_name_for_open(Some(OpenOrigin::ZipCbz), true, &source, 0),
            Some("001.jpg")
        );
        assert_eq!(
            reading_position_page_name_for_open(Some(OpenOrigin::SingleImage), true, &source, 0),
            None
        );
    }

    #[test]
    fn transition_screen_sign_follows_reading_direction() {
        assert_eq!(
            transition_screen_sign(ReadingDirection::LeftToRight, NavigationDirection::Forward),
            1.0
        );
        assert_eq!(
            transition_screen_sign(ReadingDirection::LeftToRight, NavigationDirection::Backward),
            -1.0
        );
        assert_eq!(
            transition_screen_sign(ReadingDirection::RightToLeft, NavigationDirection::Forward),
            -1.0
        );
        assert_eq!(
            transition_screen_sign(ReadingDirection::RightToLeft, NavigationDirection::Backward),
            1.0
        );
    }

    #[test]
    fn book_flip_transition_keeps_target_page_moving_in_flow_direction() {
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        let paint = transition_paint_params(PageTransitionStyle::BookFlip2d, 0.5, 1.0, viewport);

        assert!(paint.from_offset.x > 0.0);
        assert!(paint.to_offset.x < 0.0);
        assert!(paint.from_scale.x < 1.0);
        assert!(paint.to_scale.x < 1.0);
    }

    #[test]
    fn smart_spread_pairs_even_pages_without_cover_assumption() {
        let metrics: HashMap<usize, PageMetrics> = [
            (0, page_metrics(900.0, 1400.0)),
            (1, page_metrics(910.0, 1410.0)),
            (2, page_metrics(900.0, 1400.0)),
            (3, page_metrics(890.0, 1390.0)),
        ]
        .into_iter()
        .collect();
        let at = |index: usize| metrics.get(&index).copied();

        assert_eq!(smart_spread_indices_for_metrics(0, 4, 0, at), vec![0, 1]);
        assert_eq!(smart_spread_indices_for_metrics(1, 4, 0, at), vec![0, 1]);
        assert_eq!(smart_spread_indices_for_metrics(2, 4, 0, at), vec![2, 3]);
    }

    #[test]
    fn smart_spread_solos_wide_tall_and_mismatched_pages() {
        let metrics: HashMap<usize, PageMetrics> = [
            (0, page_metrics(1600.0, 1000.0)),
            (1, page_metrics(900.0, 1400.0)),
            (2, page_metrics(500.0, 1300.0)),
            (3, page_metrics(900.0, 1400.0)),
            (4, page_metrics(900.0, 1400.0)),
            (5, page_metrics(900.0, 1900.0)),
        ]
        .into_iter()
        .collect();
        let at = |index: usize| metrics.get(&index).copied();

        assert_eq!(smart_spread_indices_for_metrics(0, 6, 0, at), vec![0]);
        assert_eq!(smart_spread_indices_for_metrics(1, 6, 0, at), vec![1]);
        assert_eq!(smart_spread_indices_for_metrics(2, 6, 0, at), vec![2]);
        assert_eq!(smart_spread_indices_for_metrics(3, 6, 0, at), vec![3]);
        assert_eq!(smart_spread_indices_for_metrics(4, 6, 0, at), vec![4]);
        assert_eq!(smart_spread_indices_for_metrics(5, 6, 0, at), vec![5]);
    }

    #[test]
    fn smart_spread_falls_back_to_current_page_until_metrics_arrive() {
        let metrics: HashMap<usize, PageMetrics> =
            [(0, page_metrics(900.0, 1400.0))].into_iter().collect();
        let at = |index: usize| metrics.get(&index).copied();

        assert_eq!(smart_spread_indices_for_metrics(0, 2, 0, at), vec![0]);
        assert_eq!(smart_spread_indices_for_metrics(1, 2, 0, at), vec![1]);
    }

    #[test]
    fn smart_spread_direction_changes_display_order_only() {
        let indices = vec![0, 1];

        assert_eq!(
            ordered_spread_indices(
                indices.clone(),
                ViewMode::SmartDoubleLeftToRight,
                ReadingDirection::RightToLeft,
            ),
            vec![0, 1]
        );
        assert_eq!(
            ordered_spread_indices(
                indices,
                ViewMode::SmartDoubleRightToLeft,
                ReadingDirection::LeftToRight,
            ),
            vec![1, 0]
        );
    }

    #[test]
    fn smart_spread_worker_request_starts_from_pair_anchor() {
        assert_eq!(
            worker_center_page_for_mode(3, ViewMode::SmartDoubleLeftToRight, 0),
            2
        );
        assert_eq!(
            worker_center_page_for_mode(3, ViewMode::DoubleLeftToRight, 0),
            3
        );
        assert_eq!(
            worker_center_page_for_mode(0, ViewMode::SmartDoubleRightToLeft, 0),
            0
        );
    }

    fn page_metrics(width: f32, height: f32) -> PageMetrics {
        PageMetrics { width, height }
    }

    #[test]
    fn best_page_key_uses_preview_until_exact_target_arrives() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let preview_key = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: PREVIEW_TARGET_LONG_EDGE,
            decode: DecodeOptions::default(),
        };
        let exact_key = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: 4096,
            decode: DecodeOptions::default(),
        };

        cache.put(preview_key, dummy_page(PREVIEW_TARGET_LONG_EDGE));
        assert_eq!(best_page_key_in_cache(&cache, exact_key), Some(preview_key));

        cache.put(exact_key, dummy_page(4096));
        assert_eq!(best_page_key_in_cache(&cache, exact_key), Some(exact_key));
    }

    #[test]
    fn best_page_key_keeps_original_targets_out_of_navigation_fallback() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let requested = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: MAX_TARGET_LONG_EDGE,
            decode: DecodeOptions::default(),
        };
        let original = PageCacheKey {
            target_long_edge: MAX_TARGET_LONG_EDGE + 1,
            ..requested
        };

        cache.put(original, dummy_page(MAX_TARGET_LONG_EDGE + 1));

        assert_eq!(best_page_key_in_cache(&cache, requested), None);
        assert_eq!(best_page_key_in_cache(&cache, original), Some(original));
    }

    #[test]
    fn best_page_key_without_preview_uses_smaller_navigation_target_for_resize_recovery() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let cached = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: 1536,
            decode: DecodeOptions::default(),
        };
        let requested = PageCacheKey {
            target_long_edge: 2304,
            ..cached
        };

        cache.put(cached, dummy_page(cached.target_long_edge));

        assert_eq!(
            best_page_key_excluding_preview_fallback_in_cache(&cache, requested),
            Some(cached)
        );
    }

    #[test]
    fn best_page_key_without_preview_uses_larger_navigation_target_for_dpi_downshift() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let requested = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: 1536,
            decode: DecodeOptions::default(),
        };
        let cached = PageCacheKey {
            target_long_edge: 2304,
            ..requested
        };

        cache.put(cached, dummy_page(cached.target_long_edge));

        assert_eq!(
            best_page_key_excluding_preview_fallback_in_cache(&cache, requested),
            Some(cached)
        );
    }

    #[test]
    fn best_page_key_without_preview_does_not_promote_preview_target() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let preview = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: PREVIEW_TARGET_LONG_EDGE,
            decode: DecodeOptions::default(),
        };
        let requested = PageCacheKey {
            target_long_edge: 2048,
            ..preview
        };

        cache.put(preview, dummy_page(preview.target_long_edge));

        assert_eq!(
            best_page_key_excluding_preview_fallback_in_cache(&cache, requested),
            None
        );
    }

    #[test]
    fn best_page_key_without_preview_keeps_original_targets_out_of_navigation_fallback() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let requested = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: MAX_TARGET_LONG_EDGE,
            decode: DecodeOptions::default(),
        };
        let original = PageCacheKey {
            target_long_edge: MAX_TARGET_LONG_EDGE + 1,
            ..requested
        };

        cache.put(original, dummy_page(original.target_long_edge));

        assert_eq!(
            best_page_key_excluding_preview_fallback_in_cache(&cache, requested),
            None
        );
    }

    #[test]
    fn final_quality_page_key_rejects_previews_for_navigation_commit() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let requested = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: 2048,
            decode: DecodeOptions::default(),
        };
        let preview = PageCacheKey {
            target_long_edge: PREVIEW_TARGET_LONG_EDGE,
            ..requested
        };
        let exact_or_better = PageCacheKey {
            target_long_edge: 4096,
            ..requested
        };

        cache.put(preview, dummy_page(PREVIEW_TARGET_LONG_EDGE));
        assert_eq!(final_quality_page_key_in_cache(&cache, requested), None);

        cache.put(exact_or_better, dummy_page(4096));
        assert_eq!(
            final_quality_page_key_in_cache(&cache, requested),
            Some(exact_or_better)
        );
        assert_eq!(
            best_page_key_in_cache(&cache, requested),
            Some(exact_or_better)
        );
    }

    #[test]
    fn final_quality_page_key_rejects_original_for_navigation_commit() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let requested = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: MAX_TARGET_LONG_EDGE,
            decode: DecodeOptions::default(),
        };
        let original = PageCacheKey {
            target_long_edge: MAX_TARGET_LONG_EDGE + 1,
            ..requested
        };

        cache.put(original, dummy_page(MAX_TARGET_LONG_EDGE + 1));

        assert_eq!(final_quality_page_key_in_cache(&cache, requested), None);
        assert_eq!(
            final_quality_page_key_in_cache(&cache, original),
            Some(original)
        );
    }

    #[test]
    fn lower_resolution_page_keys_only_matches_same_page_and_decode() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let decode = DecodeOptions::default();
        let inserted = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: 4096,
            decode,
        };
        let preview = PageCacheKey {
            target_long_edge: PREVIEW_TARGET_LONG_EDGE,
            ..inserted
        };
        let other_page = PageCacheKey {
            page_id: PageId(8),
            ..preview
        };
        let other_decode = PageCacheKey {
            decode: DecodeOptions {
                apply_embedded_icc: true,
                ..decode
            },
            ..preview
        };
        let larger = PageCacheKey {
            target_long_edge: 8192,
            ..inserted
        };

        cache.put(preview, dummy_page(PREVIEW_TARGET_LONG_EDGE));
        cache.put(other_page, dummy_page(PREVIEW_TARGET_LONG_EDGE));
        cache.put(other_decode, dummy_page(PREVIEW_TARGET_LONG_EDGE));
        cache.put(larger, dummy_page(8192));

        assert_eq!(lower_resolution_page_keys(&cache, inserted), vec![preview]);
    }

    #[test]
    fn lower_resolution_page_keys_keeps_navigation_keys_for_original_insert() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let inserted = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: MAX_TARGET_LONG_EDGE + 2,
            decode: DecodeOptions::default(),
        };
        let preview = PageCacheKey {
            target_long_edge: PREVIEW_TARGET_LONG_EDGE,
            ..inserted
        };
        let navigation = PageCacheKey {
            target_long_edge: MAX_TARGET_LONG_EDGE,
            ..inserted
        };
        let smaller_original = PageCacheKey {
            target_long_edge: MAX_TARGET_LONG_EDGE + 1,
            ..inserted
        };

        cache.put(preview, dummy_page(PREVIEW_TARGET_LONG_EDGE));
        cache.put(navigation, dummy_page(MAX_TARGET_LONG_EDGE));
        cache.put(smaller_original, dummy_page(MAX_TARGET_LONG_EDGE + 1));

        assert_eq!(
            lower_resolution_page_keys(&cache, inserted),
            vec![smaller_original]
        );
    }

    #[test]
    fn original_insert_touches_visible_navigation_key_before_lru_push() {
        let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
        let decode = DecodeOptions::default();
        let navigation = PageCacheKey {
            page_id: PageId(7),
            target_long_edge: MAX_TARGET_LONG_EDGE,
            decode,
        };
        let filler_a = PageCacheKey {
            page_id: PageId(8),
            ..navigation
        };
        let filler_b = PageCacheKey {
            page_id: PageId(9),
            ..navigation
        };
        let filler_c = PageCacheKey {
            page_id: PageId(10),
            ..navigation
        };
        let original = PageCacheKey {
            target_long_edge: MAX_TARGET_LONG_EDGE + 1,
            ..navigation
        };

        cache.put(navigation, dummy_page(MAX_TARGET_LONG_EDGE));
        cache.put(filler_a, dummy_page(MAX_TARGET_LONG_EDGE));
        cache.put(filler_b, dummy_page(MAX_TARGET_LONG_EDGE));
        cache.put(filler_c, dummy_page(MAX_TARGET_LONG_EDGE));

        touch_normal_navigation_page_keys(&mut cache, &[navigation.page_id], decode);
        let evicted = cache.push(original, dummy_page(MAX_TARGET_LONG_EDGE + 1));

        assert_eq!(evicted.map(|(key, _page)| key), Some(filler_a));
        assert!(cache.peek(&navigation).is_some());
        assert!(cache.peek(&original).is_some());
    }

    #[test]
    fn page_cache_state_tracks_exact_preview_and_fallback() {
        let requested = PageCacheKey {
            page_id: PageId(3),
            target_long_edge: 2048,
            decode: DecodeOptions::default(),
        };
        let preview = PageCacheKey {
            target_long_edge: PREVIEW_TARGET_LONG_EDGE,
            ..requested
        };
        let fallback = PageCacheKey {
            target_long_edge: 4096,
            ..requested
        };

        assert_eq!(
            page_cache_state_from_hit(Some(requested), requested),
            PageCacheState::DecodedExact
        );
        assert_eq!(
            page_cache_state_from_hit(Some(preview), requested),
            PageCacheState::DecodedPreview
        );
        assert_eq!(
            page_cache_state_from_hit(Some(fallback), requested),
            PageCacheState::DecodedFallback
        );
        assert_eq!(
            page_cache_state_from_hit(None, requested),
            PageCacheState::Miss
        );
    }

    #[test]
    fn texture_cache_key_tracks_effects_without_changing_page_key() {
        let page = PageCacheKey {
            page_id: PageId(1),
            target_long_edge: 2048,
            decode: DecodeOptions::default(),
        };
        let normal = TextureCacheKey {
            picture: None,
            page,
            effects: ViewEffects::default(),
            sampling: TextureSampling::Linear,
        };
        let inverted = TextureCacheKey {
            picture: None,
            page,
            effects: ViewEffects {
                invert_colors: true,
                ..ViewEffects::default()
            },
            sampling: TextureSampling::Linear,
        };

        assert_ne!(normal, inverted);
        assert_eq!(normal.page, inverted.page);
    }

    #[test]
    fn texture_cache_key_tracks_sampling_without_changing_page_key() {
        let page = PageCacheKey {
            page_id: PageId(1),
            target_long_edge: 4096,
            decode: DecodeOptions::default(),
        };
        let linear = TextureCacheKey {
            picture: None,
            page,
            effects: ViewEffects::default(),
            sampling: TextureSampling::Linear,
        };
        let nearest = TextureCacheKey {
            picture: None,
            page,
            effects: ViewEffects::default(),
            sampling: TextureSampling::Nearest,
        };

        assert_ne!(linear, nearest);
        assert_eq!(linear.page, nearest.page);
    }

    #[test]
    fn prepared_target_intent_splits_large_fit_from_original_inspection() {
        use crate::core::worker::PreparedTargetIntent;

        assert_eq!(
            prepared_target_intent_for_view(FitMode::FitPage, 1.0, 3840),
            PreparedTargetIntent::NormalNavigation
        );
        assert_eq!(
            prepared_target_intent_for_view(FitMode::FitWidth, 1.0, 5120),
            PreparedTargetIntent::LargeFitDisplay
        );
        assert_eq!(
            prepared_target_intent_for_view(FitMode::Manual, 1.0, 3840),
            PreparedTargetIntent::OriginalInspection
        );
        assert_eq!(
            prepared_target_intent_for_view(FitMode::Original, 1.0, 3840),
            PreparedTargetIntent::OriginalInspection
        );
    }

    #[test]
    fn rotation_swaps_layout_size_for_quarter_turns() {
        assert_eq!(
            transformed_page_size(100.0, 200.0, ViewTransform::default()),
            egui::Vec2::new(100.0, 200.0)
        );
        assert_eq!(
            transformed_page_size(
                100.0,
                200.0,
                ViewTransform {
                    rotation_quadrants: 1,
                    ..ViewTransform::default()
                },
            ),
            egui::Vec2::new(200.0, 100.0)
        );
    }

    #[test]
    fn transforms_apply_rotation_flip_and_invert_in_order() {
        let image = ColorImage::new(
            [2, 1],
            vec![Color32::from_rgb(10, 20, 30), Color32::from_rgb(200, 0, 10)],
        );
        let output = apply_effects_to_image(
            &image,
            ViewEffects {
                transform: ViewTransform {
                    rotation_quadrants: 1,
                    flip_vertical: true,
                    ..ViewTransform::default()
                },
                invert_colors: true,
                ..ViewEffects::default()
            },
        );

        assert_eq!(output.size, [1, 2]);
        assert_eq!(output.pixels[0], Color32::from_rgb(55, 255, 245));
        assert_eq!(output.pixels[1], Color32::from_rgb(245, 235, 225));
    }

    #[test]
    fn shortcut_conflicts_follow_honeyview_defaults() {
        let settings = AppSettings::default();
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::F), &settings),
            Some(AppCommand::OpenFolder)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::F11), &settings),
            Some(AppCommand::ToggleFullscreen)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::alt(KeyCode::Enter), &settings),
            Some(AppCommand::ToggleFullscreen)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::N), &settings),
            Some(AppCommand::ToggleFullscreen)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::ctrl(KeyCode::F), &settings),
            Some(AppCommand::ToggleFlipVertical)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::F5), &settings),
            Some(AppCommand::OpenSettings)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::F1), &settings),
            Some(AppCommand::OpenAbout)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::ctrl(KeyCode::A), &settings),
            Some(AppCommand::ToggleAlwaysOnTop)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::B), &settings),
            Some(AppCommand::ToggleCurrentPageBookmark)
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::ctrl(KeyCode::B), &settings),
            Some(AppCommand::ToggleBookmarkPopover)
        );
    }

    #[test]
    fn shortcut_maps_view_modes_and_delete_modes() {
        let settings = AppSettings::default();
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::Z), &settings),
            Some(AppCommand::SetFitMode(FitMode::FitPage))
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::Num7), &settings),
            Some(AppCommand::SetDouble(ReadingDirection::LeftToRight))
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::Num6), &settings),
            Some(AppCommand::SetDouble(ReadingDirection::RightToLeft))
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::new(KeyCode::Delete), &settings),
            Some(AppCommand::Delete(DeleteMode::Recycle))
        );
        assert_eq!(
            command_for_shortcut(KeyShortcut::shift(KeyCode::Delete), &settings),
            Some(AppCommand::Delete(DeleteMode::Permanent))
        );
    }

    #[test]
    fn effects_filter_is_part_of_texture_key() {
        let page = PageCacheKey {
            page_id: PageId(0),
            target_long_edge: 1024,
            decode: DecodeOptions::default(),
        };
        let none = TextureCacheKey {
            picture: None,
            page,
            effects: ViewEffects::default(),
            sampling: TextureSampling::Linear,
        };
        let filtered = TextureCacheKey {
            picture: None,
            page,
            effects: ViewEffects {
                filter: ImageFilter::SmoothSharpen,
                ..ViewEffects::default()
            },
            sampling: TextureSampling::Linear,
        };

        assert_ne!(none, filtered);
    }

    #[test]
    fn texture_cache_budget_keeps_visible_and_transition_pages_bounded() {
        // A generous cap lets the content-derived goal (and its MIN floor) decide.
        let cap = 512 * 1024 * 1024;
        assert_eq!(
            texture_cache_budget_bytes_for(1024, 1, false, cap),
            64 * 1024 * 1024
        );
        assert_eq!(
            texture_cache_budget_bytes_for(4096, 1, false, cap),
            128 * 1024 * 1024
        );
        // Transition doubles the visible-page goal (1 + 1 transition + 1 = 3 pages at 64 MB each).
        assert_eq!(
            texture_cache_budget_bytes_for(4096, 1, true, cap),
            192 * 1024 * 1024
        );
        // A tight total-budget cap dominates the larger content goal.
        assert_eq!(
            texture_cache_budget_bytes_for(8192, 2, true, 80 * 1024 * 1024),
            80 * 1024 * 1024
        );
        // The MIN texture floor always wins, even below a sub-minimum cap.
        assert_eq!(
            texture_cache_budget_bytes_for(1024, 1, false, 16 * 1024 * 1024),
            64 * 1024 * 1024
        );
    }

    #[test]
    fn preview_prefetch_indices_cover_forward_window() {
        let pages = preview_prefetch_indices(0, 20, NavigationDirection::Forward, 1);

        assert_eq!(pages.first(), Some(&0));
        assert!(pages.contains(&19));
    }

    #[test]
    fn page_cache_key_tracks_decode_options() {
        let normal = PageCacheKey {
            page_id: PageId(0),
            target_long_edge: 2048,
            decode: DecodeOptions::default(),
        };
        let icc = PageCacheKey {
            decode: DecodeOptions {
                strategy: DecodeStrategy::Auto,
                apply_exif_orientation: true,
                apply_embedded_icc: true,
                ..DecodeOptions::default()
            },
            ..normal
        };

        assert_ne!(normal, icc);
    }

    #[test]
    fn manual_total_budget_is_clamped() {
        let mut settings = AppSettings {
            cache_memory_mode: CacheMemoryMode::Manual,
            manual_cache_mb: MANUAL_CACHE_MB_MIN - 1,
            ..AppSettings::default()
        };

        assert_eq!(
            super::cache::total_memory_budget_bytes(&settings),
            MANUAL_CACHE_MB_MIN as usize * 1024 * 1024
        );
        settings.manual_cache_mb = MANUAL_CACHE_MB_MAX + 1;
        assert_eq!(
            super::cache::total_memory_budget_bytes(&settings),
            MANUAL_CACHE_MB_MAX as usize * 1024 * 1024
        );
    }

    #[test]
    fn preset_total_budgets_are_fixed_regardless_of_renderer() {
        for renderer_mode in RendererMode::ALL {
            let settings = |mode| AppSettings {
                cache_memory_mode: mode,
                renderer_mode,
                ..AppSettings::default()
            };
            assert_eq!(
                super::cache::total_memory_budget_bytes(&settings(CacheMemoryMode::Saver)),
                SAVER_TOTAL_BUDGET_BYTES
            );
            assert_eq!(
                super::cache::total_memory_budget_bytes(&settings(CacheMemoryMode::Standard)),
                STANDARD_TOTAL_BUDGET_BYTES
            );
            assert_eq!(
                super::cache::total_memory_budget_bytes(&settings(CacheMemoryMode::Ample)),
                AMPLE_TOTAL_BUDGET_BYTES
            );
        }
    }

    #[test]
    fn automatic_total_budget_is_mode_aware_and_bounded() {
        // Glow: 2% of RAM, clamped to [128, 256] MB.
        assert_eq!(
            super::automatic_total_budget_bytes_for(
                RendererMode::LowMemoryGlow,
                8 * 1024 * 1024 * 1024
            ),
            (8 * 1024 * 1024 * 1024) / 50
        );
        assert_eq!(
            super::automatic_total_budget_bytes_for(
                RendererMode::LowMemoryGlow,
                2 * 1024 * 1024 * 1024
            ),
            128 * 1024 * 1024
        );
        assert_eq!(
            super::automatic_total_budget_bytes_for(
                RendererMode::LowMemoryGlow,
                64 * 1024 * 1024 * 1024
            ),
            256 * 1024 * 1024
        );
        // Wgpu: 4% of RAM, clamped to [256, 768] MB.
        assert_eq!(
            super::automatic_total_budget_bytes_for(RendererMode::Wgpu, 8 * 1024 * 1024 * 1024),
            (8 * 1024 * 1024 * 1024) / 25
        );
        assert_eq!(
            super::automatic_total_budget_bytes_for(RendererMode::Wgpu, 2 * 1024 * 1024 * 1024),
            256 * 1024 * 1024
        );
        assert_eq!(
            super::automatic_total_budget_bytes_for(RendererMode::Wgpu, 64 * 1024 * 1024 * 1024),
            768 * 1024 * 1024
        );
    }

    #[test]
    fn pool_derivations_split_total_by_renderer_mode() {
        let base = |renderer_mode| AppSettings {
            cache_memory_mode: CacheMemoryMode::Ample,
            renderer_mode,
            ..AppSettings::default()
        };
        // Ample = 768 MB total, divides by 100 cleanly at the MB scale.
        let total = AMPLE_TOTAL_BUDGET_BYTES;
        let share = |numer: usize| total / 100 * numer;

        let wgpu = base(RendererMode::Wgpu);
        assert_eq!(super::cache_budget_bytes(&wgpu), share(35));
        assert_eq!(super::texture_cache_budget_cap_bytes(&wgpu), share(25));
        assert_eq!(super::gpu_source_texture_budget_bytes(&wgpu), share(25));
        // V12: the fp16 intermediate floor (192 MB) now exceeds the 15% Ample share
        // (~115 MB), so the floor dominates the intermediate pool here rather than
        // the raw split. The three pools above still follow their shares.
        assert_eq!(
            super::gpu_intermediate_texture_budget_bytes(&wgpu),
            192 * 1024 * 1024
        );

        // Glow redistributes the unused 40% GPU share into decode + texture.
        let glow = base(RendererMode::LowMemoryGlow);
        assert_eq!(super::cache_budget_bytes(&glow), share(55));
        assert_eq!(super::texture_cache_budget_cap_bytes(&glow), share(45));
    }

    #[test]
    fn pool_derivations_respect_minimum_floors_at_smallest_budget() {
        // 64 MB total (Manual floor) is below every pool's MIN, so the floors dominate.
        let settings = AppSettings {
            cache_memory_mode: CacheMemoryMode::Manual,
            manual_cache_mb: MANUAL_CACHE_MB_MIN,
            renderer_mode: RendererMode::Wgpu,
            ..AppSettings::default()
        };
        assert_eq!(
            super::cache::total_memory_budget_bytes(&settings),
            64 * 1024 * 1024
        );
        // Decode + texture floors are both 64 MB.
        assert_eq!(super::cache_budget_bytes(&settings), 64 * 1024 * 1024);
        assert_eq!(
            super::texture_cache_budget_cap_bytes(&settings),
            64 * 1024 * 1024
        );
        // GPU floors keep the current page + SR round-trip viable. The intermediate
        // floor is 192 MB post-V12 (fp16 intermediates are 8 bytes/px, so one page's
        // full chain costs ~2x what it did at 8-bit).
        assert_eq!(
            super::gpu_source_texture_budget_bytes(&settings),
            64 * 1024 * 1024
        );
        assert_eq!(
            super::gpu_intermediate_texture_budget_bytes(&settings),
            192 * 1024 * 1024
        );
    }

    #[test]
    fn relative_difference_handles_zero_and_ratio_cases() {
        assert_eq!(relative_difference(10.0, 10.0), 0.0);
        assert_eq!(relative_difference(10.0, 5.0), 0.5);
        assert_eq!(relative_difference(0.0, 0.0), 0.0);
    }

    #[test]
    fn double_spread_indices_uses_current_page_then_next() {
        assert_eq!(double_spread_indices(0, 4), vec![0, 1]);
        assert_eq!(double_spread_indices(2, 4), vec![2, 3]);
        assert_eq!(double_spread_indices(3, 4), vec![3]);
        assert!(double_spread_indices(0, 0).is_empty());
    }

    #[test]
    fn gpu_display_upscale_disables_cpu_prepare_upscale() {
        // WGPU mode with a GPU display upscaler owns the enlargement, so the CPU
        // prepare step must not also upscale, regardless of the CPU filter.
        assert!(!should_allow_cpu_display_upscale(
            FitMode::FitPage,
            1.0,
            true,
            false,
            CpuScaleFilter::Lanczos3,
        ));
        assert!(!should_allow_cpu_display_upscale(
            FitMode::Manual,
            2.0,
            true,
            false,
            CpuScaleFilter::Lanczos3,
        ));
    }

    #[test]
    fn glow_kernel_disables_cpu_prepare_upscale() {
        // Glow with the kernel shader healthy owns the draw-time enlargement, so
        // the page stays native regardless of the (kernel) CPU filter.
        for fit_mode in [FitMode::FitPage, FitMode::FitWidth, FitMode::FitHeight] {
            assert!(!should_allow_cpu_display_upscale(
                fit_mode,
                1.0,
                false,
                true,
                CpuScaleFilter::Lanczos3,
            ));
        }
    }

    #[test]
    fn cpu_prepare_upscale_enabled_for_fit_modes_without_gpu_upscaler() {
        // Glow mode, no kernel routed (e.g. shader failed, or a non-kernel filter):
        // the user's CPU upscale filter enlarges fit-mode pages during preparation.
        for fit_mode in [FitMode::FitPage, FitMode::FitWidth, FitMode::FitHeight] {
            assert!(should_allow_cpu_display_upscale(
                fit_mode,
                1.0,
                false,
                false,
                CpuScaleFilter::Lanczos3,
            ));
        }
        // Bilinear equals the free hardware sampler, so stay native and let the
        // sampler enlarge instead of caching a large upscaled page.
        assert!(!should_allow_cpu_display_upscale(
            FitMode::FitPage,
            1.0,
            false,
            false,
            CpuScaleFilter::Bilinear,
        ));
        // Manual zoom and original size never CPU-upscale.
        assert!(!should_allow_cpu_display_upscale(
            FitMode::Manual,
            1.25,
            false,
            false,
            CpuScaleFilter::Lanczos3,
        ));
        assert!(!should_allow_cpu_display_upscale(
            FitMode::Original,
            4.0,
            false,
            false,
            CpuScaleFilter::Lanczos3,
        ));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn explorer_select_args_keep_switch_and_path_separate() {
        let path = Path::new(r"C:\Users\guest\Pictures\folder with space\image.png");
        let args = platform::windows_explorer_select_arguments(path);

        assert_eq!(args[0], std::ffi::OsString::from("/select,"));
        assert_eq!(args[1], path.as_os_str().to_os_string());
        assert!(!args[0].to_string_lossy().contains("image.png"));
    }

    #[test]
    fn sibling_books_sort_naturally_and_wrap() {
        let dir = temp_test_dir("siblings");
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::create_dir_all(dir.join("book-10")).unwrap();
        fs::write(dir.join("book-1.cbz"), b"placeholder").unwrap();

        assert_eq!(
            sibling_book_path(&dir.join("book-1.cbz"), 1),
            Some(dir.join("book-2"))
        );
        assert_eq!(
            sibling_book_path(&dir.join("book-1.cbz"), -1),
            Some(dir.join("book-10"))
        );
    }

    #[test]
    fn sibling_book_path_falls_back_to_sort_position_when_current_is_missing() {
        let dir = temp_test_dir("siblings-missing-current");
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::write(dir.join("book-1.cbz"), b"placeholder").unwrap();

        // "missing.cbz" sorts after both siblings, so it anchors past the end:
        // next wraps to the first entry, previous lands on the last.
        assert_eq!(
            sibling_book_path(&dir.join("missing.cbz"), 1),
            Some(dir.join("book-1.cbz"))
        );
        assert_eq!(
            sibling_book_path(&dir.join("missing.cbz"), -1),
            Some(dir.join("book-2"))
        );
    }

    #[test]
    fn adjacent_sibling_books_report_next_then_previous() {
        let dir = temp_test_dir("adjacent-siblings");
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::create_dir_all(dir.join("book-10")).unwrap();
        fs::write(dir.join("book-1.cbz"), b"placeholder").unwrap();

        let adjacent = adjacent_sibling_book_paths(&dir.join("book-1.cbz"));

        assert_eq!(adjacent.len(), 2);
        assert_eq!(adjacent[0], (dir.join("book-2"), 1, "next"));
        assert_eq!(adjacent[1], (dir.join("book-10"), -1, "previous"));
    }

    #[test]
    fn adjacent_sibling_books_can_prefer_previous_direction() {
        let dir = temp_test_dir("adjacent-siblings-previous");
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::create_dir_all(dir.join("book-10")).unwrap();
        fs::write(dir.join("book-1.cbz"), b"placeholder").unwrap();

        let adjacent = adjacent_sibling_book_paths_ordered(
            &dir.join("book-1.cbz"),
            NavigationDirection::Backward,
        );

        assert_eq!(adjacent.len(), 2);
        assert_eq!(adjacent[0], (dir.join("book-10"), -1, "previous"));
        assert_eq!(adjacent[1], (dir.join("book-2"), 1, "next"));
    }

    #[test]
    fn state_save_failures_show_localized_reasons_without_raw_errors() {
        use crate::core::i18n::{I18n, ResolvedLanguage};
        use std::io::{Error, ErrorKind};
        let ko = I18n::resolved(ResolvedLanguage::KoKr);
        let en = I18n::resolved(ResolvedLanguage::EnUs);
        let busy = Error::new(
            ErrorKind::WouldBlock,
            "state file is busy in another app instance",
        );
        let damaged = Error::new(
            ErrorKind::InvalidData,
            "invalid book record JSON: EOF while parsing at line 1 column 0",
        );
        let other = Error::new(ErrorKind::PermissionDenied, "access denied");
        let disk_full = Error::from_raw_os_error(112);
        let windows_text = disk_full.to_string();
        assert_eq!(
            super::state_save_failure_text(en, &disk_full),
            format!("Could not save changes: Windows reported: {windows_text}")
        );
        assert_eq!(
            super::state_save_failure_text(ko, &busy),
            "변경 사항을 저장하지 못했습니다: \
             다른 SuiSuiView 창에서 저장 데이터를 사용 중이거나 변경했습니다."
        );
        assert_eq!(
            super::state_save_failure_text(en, &damaged),
            "Could not save changes: A saved data file is damaged or unreadable."
        );
        assert_eq!(
            super::state_save_failure_text(en, &other),
            "Could not save changes: An error occurred while writing the saved data."
        );
    }

    #[test]
    fn korean_font_candidates_include_windows_default() {
        assert!(korean_font_candidates()
            .iter()
            .any(|path| path.ends_with("malgun.ttf")));
        assert_eq!(
            sanitize_font_name("C:\\Windows\\Fonts\\malgun.ttf"),
            "C--Windows-Fonts-malgun-ttf"
        );
    }

    #[test]
    fn loads_a_system_korean_font_on_windows() {
        if cfg!(target_os = "windows") {
            let Some(regular) = map_first_font(korean_font_candidates()) else {
                panic!("Windows should provide a Korean UI fallback font");
            };
            assert!(!regular.bytes.is_empty());
            let bold = map_first_font(korean_bold_font_candidates());
            assert!(bold.is_some_and(|bold| bold.name != regular.name));
        }
    }

    fn dummy_page(target_long_edge: u32) -> Arc<PreparedPage> {
        Arc::new(PreparedPage {
            pixels: PagePixels::Rgba(Arc::new(vec![255, 255, 255, 255])),
            original_width: 1,
            original_height: 1,
            display_width: 1,
            display_height: 1,
            byte_size: 4,
            target_long_edge,
            decode_backend: DecodeBackend::ImageCrate,
            notice: None,
            is_animated: false,
        })
    }

    fn temp_test_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("suisuiview-app-{name}-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct StripTestBook {
        path: PathBuf,
        id: String,
        count: usize,
    }

    impl super::BookSource for StripTestBook {
        fn title(&self) -> &str {
            &self.id
        }
        fn source_path(&self) -> &Path {
            &self.path
        }
        fn book_id(&self) -> &str {
            &self.id
        }
        fn page_count(&self) -> usize {
            self.count
        }
        fn page_name(&self, index: usize) -> Option<&str> {
            (index < self.count).then_some("page.png")
        }
        fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
            unreachable!("strip scroll tests do not decode page bytes")
        }
    }

    fn strip_test_app(
        profile_dir: &Path,
        book_id: &str,
        page_count: usize,
        auto_save: bool,
    ) -> (super::SuiSuiViewApp, egui::Context, PathBuf) {
        let ctx = egui::Context::default();
        let store = super::StateStore::open_in(profile_dir);
        let book_path = profile_dir.join(book_id);
        let mut app = super::SuiSuiViewApp::new(
            super::runtime::AppRuntime::new(
                ctx.clone(),
                super::runtime::StartupReveal::HostManaged,
            ),
            store,
            None,
            None,
            None,
        );
        app.session.source = Some(Arc::new(StripTestBook {
            path: book_path.clone(),
            id: book_id.to_owned(),
            count: page_count,
        }));
        app.session.book_id = Some(book_id.to_owned());
        app.session.opened_path = Some(book_path.clone());
        app.session.open_origin = Some(super::OpenOrigin::ZipCbz);
        app.settings.auto_save_reading_position = auto_save;
        app.view_mode = ViewMode::VerticalStrip;
        app.fit_mode = FitMode::FitWidth;
        app.last_viewer_size_points = Some(egui::vec2(1000.0, 800.0));
        (app, ctx, book_path)
    }

    #[test]
    fn strip_scroll_within_tall_page_persists_on_close_switch_and_exit() {
        let dir = temp_test_dir("strip-scroll-persist");

        // 1. Close book after scrolling 60% inside a single tall page.
        let (mut app, _ctx, book_path) = strip_test_app(&dir, "vertical-close", 1, true);
        app.session.page_metrics.insert(
            PageId(0),
            PageMetrics {
                width: 1000.0,
                height: 10000.0,
            },
        );
        app.strip_jump_to_page(0);
        app.flush_deferred_state_save();
        app.strip_scroll_by(6000.0);
        let current = app.session.strip_anchor.unwrap().offset_frac;
        assert!((current - 0.6).abs() < 0.001);
        assert!(app.session.strip_position_dirty);
        app.close_book("closed");
        drop(app);

        let saved = super::StateStore::open_in(&dir)
            .reading_position("vertical-close", &book_path, true)
            .unwrap()
            .strip_offset_frac;
        assert_eq!(saved, Some(current));

        // 2. App exit (Drop) without explicit close_book still flushes dirty scroll.
        let (mut app, _ctx, exit_path) = strip_test_app(&dir, "vertical-exit", 1, true);
        app.session.page_metrics.insert(
            PageId(0),
            PageMetrics {
                width: 1000.0,
                height: 10000.0,
            },
        );
        app.strip_jump_to_page(0);
        app.flush_deferred_state_save();
        app.strip_scroll_by(4500.0);
        let exit_offset = app.session.strip_anchor.unwrap().offset_frac;
        assert!((exit_offset - 0.45).abs() < 0.001);
        drop(app);

        let saved_exit = super::StateStore::open_in(&dir)
            .reading_position("vertical-exit", &exit_path, true)
            .unwrap()
            .strip_offset_frac;
        assert_eq!(saved_exit, Some(exit_offset));

        // 3. Switching to another book flushes outgoing book's scrolled offset.
        let (mut app, _ctx, switch_path) = strip_test_app(&dir, "vertical-switch", 1, true);
        app.session.page_metrics.insert(
            PageId(0),
            PageMetrics {
                width: 1000.0,
                height: 10000.0,
            },
        );
        app.strip_jump_to_page(0);
        app.flush_deferred_state_save();
        app.strip_scroll_by(3000.0);
        let switch_offset = app.session.strip_anchor.unwrap().offset_frac;
        let next_path = dir.join("next-book");
        let next_source: crate::core::source::SharedSource = Arc::new(StripTestBook {
            path: next_path.clone(),
            id: "next-book".to_owned(),
            count: 2,
        });
        app.install_source(
            next_source,
            None,
            crate::core::state::PreparedBookState {
                adoption: crate::core::state::BookRecordAdoption::NotNeeded,
                reading_position: None,
                has_page_bookmarks: false,
                record_unavailable: false,
            },
            super::OpenOrigin::ZipCbz,
            next_path,
            None,
            NavigationDirection::Forward,
            None,
            None,
        );
        drop(app);

        let saved_switch = super::StateStore::open_in(&dir)
            .reading_position("vertical-switch", &switch_path, true)
            .unwrap()
            .strip_offset_frac;
        assert_eq!(saved_switch, Some(switch_offset));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_scroll_within_short_multi_page_view_persists_offset() {
        let dir = temp_test_dir("strip-short-pages");
        let (mut app, _ctx, book_path) = strip_test_app(&dir, "short-pages", 5, true);
        for index in 0..5 {
            app.session.page_metrics.insert(
                PageId(index),
                PageMetrics {
                    width: 1000.0,
                    height: 300.0,
                },
            );
        }
        app.strip_jump_to_page(0);
        app.flush_deferred_state_save();
        app.strip_scroll_by(150.0);
        let anchor = app.session.strip_anchor.unwrap();
        assert_eq!(anchor.page_id, PageId(0));
        assert!((anchor.offset_frac - 0.5).abs() < 0.001);
        app.close_book("closed");
        drop(app);

        let pos = super::StateStore::open_in(&dir)
            .reading_position("short-pages", &book_path, true)
            .unwrap();
        assert_eq!(pos.last_page, 0);
        assert_eq!(pos.strip_offset_frac, Some(anchor.offset_frac));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_scroll_respects_disabled_auto_save() {
        let dir = temp_test_dir("strip-autosave-off");
        let (mut app, _ctx, book_path) = strip_test_app(&dir, "no-autosave", 1, false);
        app.session.page_metrics.insert(
            PageId(0),
            PageMetrics {
                width: 1000.0,
                height: 10000.0,
            },
        );
        app.strip_jump_to_page(0);
        app.strip_scroll_by(6000.0);
        assert!(app.pending_state_save_at.is_none());
        app.close_book("closed");
        drop(app);

        let saved = super::StateStore::open_in(&dir).reading_position("no-autosave", &book_path, true);
        assert!(saved.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn absolute_page_jump_preempts_inflight_turn_and_survives_key_release() {
        let dir = temp_test_dir("abs-jump-preempt");
        let (mut app, ctx, _) = strip_test_app(&dir, "jump-book", 100, false);
        app.view_mode = ViewMode::Single;

        // Start a relative turn to page 2 (index 1) that is still decoding.
        app.next_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));

        // Tap and release End before page 2 finishes decoding.
        for pressed in [true, false] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::Key {
                key: egui::Key::End,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Default::default(),
            });
            let _ = ctx.run(input, |ctx| app.handle_keyboard(ctx));
        }

        // End immediately preempts the pending target to 99 and survives key release.
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(99));
        assert!(app.session.queued_page_turns.is_none());

        // Delivering page 2 must NOT commit page 2 now that page 100 is requested.
        let key_page2 = app.page_key_at(1, app.session.target_long_edge).unwrap();
        app.session
            .decoded_pages
            .put(key_page2, dummy_page(app.session.target_long_edge));
        app.commit_pending_page_turn_if_ready();
        app.drive_queued_page_turn_after_paint(&ctx);
        assert_eq!(app.session.current_page, 0);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(99));

        // Delivering page 100 commits page 100 at final quality.
        let key_page100 = app.page_key_at(99, app.session.target_long_edge).unwrap();
        app.session
            .decoded_pages
            .put(key_page100, dummy_page(app.session.target_long_edge));
        app.commit_pending_page_turn_if_ready();
        assert_eq!(app.session.current_page, 99);
        assert!(app.session.pending_page_turn.is_none());
        assert!(app.session.page_turn_paint_hold);
        // Simulate painting page 100 so paint hold releases.
        app.drive_queued_page_turn_after_paint(&ctx);

        // Home while another turn is in flight preempts cleanly, and jumping
        // back to the current page cancels the in-flight turn.
        app.previous_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(98));
        app.apply_command(&ctx, AppCommand::Home);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(0));
        app.jump_to_page(99, NavigationDirection::Forward);
        assert_eq!(app.session.current_page, 99);
        assert!(app.session.pending_page_turn.is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_page_turn_still_queues_and_cancels_on_key_release() {
        let dir = temp_test_dir("rel-turn-queue");
        let (mut app, ctx, _) = strip_test_app(&dir, "rel-book", 10, false);
        app.view_mode = ViewMode::Single;

        app.next_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
        app.next_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
        assert_eq!(app.session.queued_page_turns.map(|q| q.remaining), Some(1));

        let mut release = egui::RawInput::default();
        release.events.push(egui::Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(release, |ctx| app.handle_keyboard(ctx));
        assert!(app.session.queued_page_turns.is_none());
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));

        let _ = fs::remove_dir_all(&dir);
    }

    /// The key of a quick second tap comes up long before a slow page is there.
    #[test]
    fn a_tapped_turn_outlives_its_key_release_and_a_held_one_does_not() {
        let dir = temp_test_dir("tapped-turn");
        let (mut app, ctx, _) = strip_test_app(&dir, "tap-book", 10, false);
        app.view_mode = ViewMode::Single;
        let send = |app: &mut super::SuiSuiViewApp, pressed: bool| {
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::ArrowRight,
                    physical_key: None,
                    pressed,
                    // egui sets it itself for a key that is still down.
                    repeat: false,
                    modifiers: Default::default(),
                }],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.handle_keyboard(ctx));
        };

        for pressed in [true, false, true, false] {
            send(&mut app, pressed);
        }
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
        assert_eq!(app.session.queued_page_turns.map(|q| q.remaining), Some(1));

        app.clear_pending_page_turns();
        send(&mut app, true);
        send(&mut app, true);
        assert_eq!(app.session.queued_page_turns.map(|q| q.remaining), Some(1));
        send(&mut app, false);
        assert!(app.session.queued_page_turns.is_none());
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    struct FolderFileTestBook {
        dir: PathBuf,
        id: String,
        count: usize,
    }

    impl super::BookSource for FolderFileTestBook {
        fn title(&self) -> &str {
            &self.id
        }
        fn source_path(&self) -> &Path {
            &self.dir
        }
        fn book_id(&self) -> &str {
            &self.id
        }
        fn page_count(&self) -> usize {
            self.count
        }
        fn page_name(&self, index: usize) -> Option<&str> {
            (index < self.count).then_some("page.jpg")
        }
        fn page_file_path(&self, index: usize) -> Option<PathBuf> {
            (index < self.count).then(|| self.dir.join(format!("{}.jpg", index + 1)))
        }
        fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
            unreachable!()
        }
    }

    #[test]
    fn double_mode_skips_missing_leading_page_without_skipping_surviving_pages() {
        let dir = temp_test_dir("double-missing-skip");
        let book_dir = dir.join("book");
        fs::create_dir_all(&book_dir).unwrap();
        // Pages 1, 2, 4 exist; page 3 vanished.
        for page_num in [1, 2, 4] {
            fs::write(book_dir.join(format!("{page_num}.jpg")), b"fixture").unwrap();
        }

        // LTR and RTL double modes both land on surviving page 4 (index 3)
        // rather than triggering the end-of-book edge action.
        for mode in [ViewMode::DoubleLeftToRight, ViewMode::DoubleRightToLeft] {
            for edge_action in [
                crate::core::state::EdgePageAction::Ask,
                crate::core::state::EdgePageAction::NextBook,
            ] {
                let (mut app, _ctx, _) = strip_test_app(&dir, "pair-book", 4, false);
                app.session.source = Some(Arc::new(FolderFileTestBook {
                    dir: book_dir.clone(),
                    id: "pair-book".to_owned(),
                    count: 4,
                }));
                app.session.opened_path = Some(book_dir.clone());
                app.session.open_origin = Some(super::OpenOrigin::Folder);
                app.view_mode = mode;
                app.settings.image_edge_page_action = edge_action;
                app.next_page();
                assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(3));
                assert!(app.session.edge_prompt.is_none());
            }
        }

        // Consecutive missing pages (3 and 4 gone, 5 survives) still reach page 5.
        fs::remove_file(book_dir.join("4.jpg")).unwrap();
        fs::write(book_dir.join("5.jpg"), b"fixture").unwrap();
        let (mut app, _ctx, _) = strip_test_app(&dir, "pair-run", 5, false);
        app.session.source = Some(Arc::new(FolderFileTestBook {
            dir: book_dir.clone(),
            id: "pair-run".to_owned(),
            count: 5,
        }));
        app.session.opened_path = Some(book_dir.clone());
        app.session.open_origin = Some(super::OpenOrigin::Folder);
        app.view_mode = ViewMode::DoubleLeftToRight;
        app.next_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(4));

        // Backward from page 5 (index 4) when page 3 (index 2) is gone lands on page 2 (index 1).
        app.clear_pending_page_turns();
        app.session.current_page = 4;
        app.previous_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));

        let _ = fs::remove_dir_all(&dir);
    }

    struct CountingStripBook {
        path: PathBuf,
        count: usize,
        page_id_calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl super::BookSource for CountingStripBook {
        fn title(&self) -> &str {
            "counting"
        }
        fn source_path(&self) -> &Path {
            &self.path
        }
        fn book_id(&self) -> &str {
            "counting"
        }
        fn page_count(&self) -> usize {
            self.count
        }
        fn page_name(&self, index: usize) -> Option<&str> {
            (index < self.count).then_some("page.png")
        }
        fn page_id(&self, index: usize) -> Option<PageId> {
            self.page_id_calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (index < self.count).then_some(PageId(index as u32))
        }
        fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
            unreachable!()
        }
    }

    #[test]
    fn strip_scroll_and_paint_lookup_count_is_independent_of_book_length() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let measure = |page_count: usize| -> (usize, usize, Option<super::StripAnchor>) {
            let dir = temp_test_dir(&format!("strip-o1-{page_count}"));
            let calls = Arc::new(AtomicUsize::new(0));
            let (mut app, ctx, book_path) =
                strip_test_app(&dir, &format!("book-{page_count}"), page_count, false);
            app.session.source = Some(Arc::new(CountingStripBook {
                path: book_path,
                count: page_count,
                page_id_calls: calls.clone(),
            }));
            for i in 0..page_count as u32 {
                app.session
                    .strip_dim_hints
                    .insert(PageId(i), [1000, 5000 + (i * 71) % 800]);
            }
            app.note_strip_dims_changed();
            app.strip_jump_to_page(0);
            let paint_once = |app: &mut super::SuiSuiViewApp| {
                let _ = ctx.run(egui::RawInput::default(), |ctx| {
                    let viewport =
                        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 800.0));
                    app.paint_strip(
                        ctx,
                        &ctx.layer_painter(egui::LayerId::background()),
                        viewport,
                    );
                });
            };
            // Warm the revision-keyed median caches on the first frame.
            paint_once(&mut app);

            calls.store(0, Ordering::Relaxed);
            app.strip_scroll_by(52.0);
            let scroll_calls = calls.swap(0, Ordering::Relaxed);
            paint_once(&mut app);
            let paint_calls = calls.swap(0, Ordering::Relaxed);
            let anchor = app.session.strip_anchor;
            let _ = fs::remove_dir_all(&dir);
            (scroll_calls, paint_calls, anchor)
        };

        let (scroll_1k, paint_1k, anchor_1k) = measure(1_000);
        let (scroll_10k, paint_10k, anchor_10k) = measure(10_000);
        assert_eq!(scroll_1k, scroll_10k);
        assert_eq!(paint_1k, paint_10k);
        assert_eq!(anchor_1k, anchor_10k);
        assert!(
            scroll_10k + paint_10k < 32,
            "expected O(visible) lookups, got scroll={scroll_10k} paint={paint_10k}"
        );
    }

    #[test]
    fn strip_fallback_height_matches_mixed_aspect_ratios_across_resize_and_invalidation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = temp_test_dir("strip-fallback-mixed-ratios");
        let calls = Arc::new(AtomicUsize::new(0));
        let (mut app, _ctx, book_path) = strip_test_app(&dir, "mixed-ratios", 20, false);
        let source = Arc::new(CountingStripBook {
            path: book_path,
            count: 20,
            page_id_calls: calls.clone(),
        });
        app.session.source = Some(source.clone());

        // Nothing known yet: returns viewport height without scanning pages.
        assert_eq!(
            app.strip_fallback_height(source.as_ref(), 20, 800.0, 600.0),
            600.0
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        // Mixed aspect ratios (even count = 4): 0.5, 1.0, 2.0, 5.0 -> median = 1.5.
        app.session.page_metrics.insert(
            PageId(0),
            super::PageMetrics {
                width: 1000.0,
                height: 500.0,
            },
        );
        app.session.strip_dim_hints.insert(PageId(1), [800, 800]);
        app.session.strip_dim_hints.insert(PageId(2), [600, 1200]);
        app.session.strip_dim_hints.insert(PageId(3), [400, 2000]);
        app.note_strip_dims_changed();

        let h_800 = app.strip_fallback_height(source.as_ref(), 20, 800.0, 600.0);
        assert!((h_800 - 1200.0).abs() < 1e-3, "got {h_800}");

        // Resizing the column width recomputes from the cached ratio with zero scans.
        calls.store(0, Ordering::Relaxed);
        let h_1200 = app.strip_fallback_height(source.as_ref(), 20, 1200.0, 600.0);
        assert!((h_1200 - 1800.0).abs() < 1e-3, "got {h_1200}");
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        // New dimension hint invalidates the cache (odd count = 5: 0.5, 1.0, 2.0, 5.0, 6.0 -> median = 2.0).
        app.session.strip_dim_hints.insert(PageId(4), [500, 3000]);
        app.note_strip_dims_changed();
        let h_after = app.strip_fallback_height(source.as_ref(), 20, 1000.0, 600.0);
        assert!((h_after - 2000.0).abs() < 1e-3, "got {h_after}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_scroll_bottom_clamp_preserves_last_page_alignment() {
        let dir = temp_test_dir("strip-bottom-clamp");
        let (mut app, _ctx, book_path) = strip_test_app(&dir, "mixed-bottom", 5, false);
        app.session.source = Some(Arc::new(CountingStripBook {
            path: book_path,
            count: 5,
            page_id_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }));
        // Viewport is 1000x800. Mixed heights at column=1000: 1200, 500, 300, 400, 350.
        // Last two pages total 750 < 800; last three pages total 1050 >= 800,
        // so bottom-pinned anchor must land on page 2 at (300 - (800 - 750)) / 300 = 250 / 300.
        let dims = [
            [1000, 1200],
            [1000, 500],
            [1000, 300],
            [1000, 400],
            [1000, 350],
        ];
        for (i, size) in dims.into_iter().enumerate() {
            app.session.strip_dim_hints.insert(PageId(i as u32), size);
        }
        app.note_strip_dims_changed();
        app.strip_jump_to_page(0);

        app.strip_scroll_by(5000.0);
        let anchor = app.session.strip_anchor.expect("anchor after bottom clamp");
        assert_eq!(anchor.page_id, PageId(2));
        let expected_offset = 250.0 / 300.0;
        assert!(
            (anchor.offset_frac - expected_offset).abs() < 1e-5,
            "got {}, expected {expected_offset}",
            anchor.offset_frac
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn write_synthetic_cbz(path: &Path, page_names: &[&str]) {
        use image::{codecs::png::PngEncoder, ColorType, ImageEncoder};
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let file = fs::File::create(path).expect("create synthetic cbz");
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for (index, name) in page_names.iter().enumerate() {
            let width = 16 + index as u32 * 4;
            let pixels = vec![120u8; width as usize * 16 * 3];
            let mut bytes = Vec::new();
            PngEncoder::new(&mut bytes)
                .write_image(&pixels, width, 16, ColorType::Rgb8.into())
                .expect("encode synthetic png");
            zip.start_file(*name, options).expect("zip start_file");
            zip.write_all(&bytes).expect("zip write");
        }
        zip.finish().expect("zip finish");
    }

    #[test]
    fn delete_archive_releases_open_handles_without_leaving_ghost_entry() {
        let dir = temp_test_dir("delete-archive-handles");
        let books_dir = dir.join("books");
        fs::create_dir_all(&books_dir).expect("create books_dir");
        let book1 = books_dir.join("book-1.cbz");
        let book2 = books_dir.join("book-2.cbz");
        write_synthetic_cbz(&book1, &["001.png"]);
        write_synthetic_cbz(&book2, &["001.png"]);

        let ctx = egui::Context::default();
        let store = super::StateStore::open_in(&dir);
        let mut app = super::SuiSuiViewApp::new(
            super::runtime::AppRuntime::new(
                ctx.clone(),
                super::runtime::StartupReveal::HostManaged,
            ),
            store,
            None,
            None,
            None,
        );
        let source: crate::core::source::SharedSource =
            Arc::new(crate::core::source::ZipCbzSource::open(&book1).expect("open book1"));
        let source_weak = Arc::downgrade(&source);
        let book_id = source.book_id().to_owned();
        app.session.book_id = Some(book_id.clone());
        app.session.open_origin = Some(super::OpenOrigin::ZipCbz);
        app.session.opened_path = Some(book1.clone());
        app.session.source = Some(source);

        // Cache book1's archive handle in the bookmark thumbnail worker too.
        let mut thumbs = super::ui::BookmarkThumbnails::new(ctx.clone());
        let book1_str = book1.to_string_lossy().to_string();
        let _ = thumbs.thumbnail(
            None,
            &book_id,
            Some(&book1_str),
            0,
            Some("001.png"),
            crate::core::worker::DecodeOptions::default(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut thumb_ready = false;
        while std::time::Instant::now() < deadline {
            thumbs.drain(&ctx);
            if matches!(
                thumbs.thumbnail(
                    None,
                    &book_id,
                    Some(&book1_str),
                    0,
                    Some("001.png"),
                    crate::core::worker::DecodeOptions::default(),
                ),
                super::ui::BookmarkThumbnailState::Ready { .. }
            ) {
                thumb_ready = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(thumb_ready, "bookmark thumbnail should load and cache source");
        app.bookmark_thumbnails = Some(thumbs);

        // On Windows, verify open OS handles currently block exclusive access
        // (the same lock that breaks Recycle Bin moves and folder cleanup).
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let exclusive_before = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&book1);
            assert!(
                exclusive_before.is_err(),
                "book1 should have open archive handles before delete"
            );
        }

        // Releasing handles before delete must immediately drop both session
        // and bookmark-thumbnail handles so exclusive OS access succeeds.
        app.release_handles_for_delete(&book1, super::OpenOrigin::ZipCbz);
        assert!(
            source_weak.upgrade().is_none(),
            "open archive SharedSource handle must be dropped before delete runs"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let exclusive_after = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&book1);
            assert!(
                exclusive_after.is_ok(),
                "after releasing handles, exclusive access to book1 must succeed: {exclusive_after:?}"
            );
        }

        // Reinstall book1 and run the full end-to-end delete path as well.
        let source2: crate::core::source::SharedSource =
            Arc::new(crate::core::source::ZipCbzSource::open(&book1).expect("reopen book1"));
        let source2_weak = Arc::downgrade(&source2);
        app.session.source = Some(source2);
        app.settings.confirm_delete = false;
        let plan = app
            .current_delete_after_plan()
            .expect("delete plan for open cbz");
        app.execute_delete_plan(super::commands::DeleteMode::Permanent, plan);
        let delete_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.delete_in_progress() && std::time::Instant::now() < delete_deadline {
            app.poll_delete_job();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.delete_in_progress(), "delete job should finish");
        assert!(
            source2_weak.upgrade().is_none(),
            "execute_delete_plan must drop open archive SharedSource handle"
        );
        assert!(!book1.exists(), "deleted archive must be gone");

        // Removing book2 and the parent directory must succeed immediately.
        fs::remove_file(&book2).expect("remove book2");
        let remove_dir_res = fs::remove_dir(&books_dir);
        assert!(
            remove_dir_res.is_ok(),
            "parent directory removal must succeed immediately once archive handles are released: {remove_dir_res:?}"
        );
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A folder book of synthetic pages whose reads wait until `open` is set
    /// (up to a few seconds), so a test can hold background workers busy.
    /// Prefix reads return a tiny PNG; whole-page reads fail, so a thumbnail
    /// worker never writes to the shared disk cache.
    struct GatedFolderBook {
        dir: PathBuf,
        names: Vec<String>,
        open: Arc<std::sync::atomic::AtomicBool>,
        reads: Arc<std::sync::atomic::AtomicUsize>,
        prefix_reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl GatedFolderBook {
        fn new(dir: &Path, pages: usize, open: bool) -> Arc<Self> {
            Arc::new(Self {
                dir: dir.to_path_buf(),
                names: (0..pages).map(|page| format!("{page:03}.png")).collect(),
                open: Arc::new(std::sync::atomic::AtomicBool::new(open)),
                reads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                prefix_reads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            })
        }

        fn wait_open(&self) {
            use std::sync::atomic::Ordering;
            self.reads.fetch_add(1, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !self.open.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        /// Page reads of any kind, counted when they start.
        fn reads(&self) -> usize {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// Header reads, which only the strip prescan makes here.
        fn prefix_reads(&self) -> usize {
            self.prefix_reads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl super::BookSource for GatedFolderBook {
        fn title(&self) -> &str {
            "gated"
        }
        fn source_path(&self) -> &Path {
            &self.dir
        }
        fn book_id(&self) -> &str {
            "gated-folder"
        }
        fn page_count(&self) -> usize {
            self.names.len()
        }
        fn page_name(&self, index: usize) -> Option<&str> {
            self.names.get(index).map(String::as_str)
        }
        fn page_file_path(&self, index: usize) -> Option<PathBuf> {
            Some(self.dir.join(self.names.get(index)?))
        }
        fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
            self.wait_open();
            Err(crate::core::source::SourceError::Unsupported(
                "synthetic".to_owned(),
            ))
        }
        fn read_page_prefix(
            &self,
            _index: usize,
            _max_bytes: usize,
        ) -> Result<Vec<u8>, crate::core::source::SourceError> {
            self.prefix_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.wait_open();
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(2, 3)
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            Ok(png.into_inner())
        }
        fn reads_page_prefix_cheaply(&self) -> bool {
            true
        }
    }

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if condition() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        condition()
    }

    #[test]
    fn delete_handle_release_waits_for_busy_workers_together_and_briefly() {
        use std::time::{Duration, Instant};

        let dir = temp_test_dir("delete-release-bounded");
        let (mut app, ctx, _) = strip_test_app(&dir, "release-bounded", 4, false);
        let book = GatedFolderBook::new(&dir, 4, false);
        app.session.source = Some(book.clone());
        app.session.open_origin = Some(super::OpenOrigin::Folder);
        // Two workers busy on the book: the strip prescan and the bookmark
        // thumbnail worker each wait inside a page read.
        app.kick_strip_dim_scan();
        assert!(wait_until(|| book.reads() >= 1));
        let mut thumbnails = super::ui::BookmarkThumbnails::new(ctx.clone());
        thumbnails.prewarm(
            Some(book.clone()),
            "gated-folder",
            None,
            0,
            Some("000.png"),
            crate::core::worker::DecodeOptions::default(),
        );
        assert!(wait_until(|| book.reads() >= 2));
        app.bookmark_thumbnails = Some(thumbnails);

        let started = Instant::now();
        let pending =
            app.release_handles_for_delete(&dir.join("000.png"), super::OpenOrigin::Folder);
        let waited = started.elapsed();

        // Each worker used to get its own 200 ms in turn.
        assert!(waited < Duration::from_millis(300), "UI waited {waited:?}");
        assert_eq!(
            pending.outstanding(),
            2,
            "busy workers are left to the delete thread"
        );
        book.open.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_page_delete_restarts_the_strip_prescan() {
        let dir = temp_test_dir("delete-failure-prescan");
        let (mut app, _ctx, _) = strip_test_app(&dir, "failure-prescan", 4, false);
        let book = GatedFolderBook::new(&dir, 4, true);
        app.session.source = Some(book.clone());
        app.session.open_origin = Some(super::OpenOrigin::Folder);
        app.session.current_page = 1;
        app.kick_strip_dim_scan();
        assert!(wait_until(|| book.prefix_reads() == 4));

        // The page file was never written, so the delete fails and the book
        // stays open.
        let plan = app.current_delete_after_plan().expect("delete plan");
        assert!(!plan.target.exists());
        app.execute_delete_plan(DeleteMode::Permanent, plan);
        assert!(wait_until(|| {
            app.poll_delete_job();
            !app.delete_in_progress()
        }));
        assert!(app.session.source.is_some());

        assert!(
            wait_until(|| book.prefix_reads() == 8),
            "the strip must prescan the book again, read {} page headers",
            book.prefix_reads()
        );
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_arrows_ignore_clicks_while_delete_is_in_progress() {
        let dir = temp_test_dir("delete-guards-page-arrows");
        let (mut app, ctx, book_path) = strip_test_app(&dir, "arrow-guard", 5, false);
        app.view_mode = ViewMode::Single;
        app.settings.show_page_arrows = true;
        app.session.current_page = 1;
        app.set_pending_delete_job_for_test(book_path);

        // Click the right page arrow while the delete is running.
        click_viewer(&mut app, &ctx, NEXT_ARROW, 0.0, false);

        assert_eq!(app.session.current_page, 1);
        assert!(app.session.pending_page_turn.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    const VIEWER: egui::Rect =
        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1000.0, 800.0));
    /// The centre of the right page arrow in `VIEWER`.
    const NEXT_ARROW: egui::Pos2 = egui::pos2(958.0, 400.0);

    /// One pass over the viewer and the edge prompt, in `update_frame`'s order,
    /// optionally under a modal layer like the delete dialog's.
    fn viewer_pass(
        app: &mut super::SuiSuiViewApp,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        time: f64,
        covered: bool,
    ) -> Vec<egui::ViewportCommand> {
        let input = egui::RawInput {
            screen_rect: Some(VIEWER),
            time: Some(time),
            events,
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| app.show_viewer(ui, ctx));
            app.show_edge_prompt(ctx);
            if covered {
                egui::Area::new(egui::Id::new("test-modal"))
                    .fixed_pos(VIEWER.min)
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.allocate_exact_size(VIEWER.size(), egui::Sense::click());
                    });
            }
        });
        output
            .viewport_output
            .into_values()
            .flat_map(|viewport| viewport.commands)
            .collect()
    }

    /// Move to `pos`, press and release, 50 ms apart from `time` on.
    fn click_viewer(
        app: &mut super::SuiSuiViewApp,
        ctx: &egui::Context,
        pos: egui::Pos2,
        time: f64,
        covered: bool,
    ) -> Vec<egui::ViewportCommand> {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // egui routes a press by the widgets of the pass before it.
        let mut commands = viewer_pass(
            app,
            ctx,
            vec![egui::Event::PointerMoved(pos)],
            time,
            covered,
        );
        commands.extend(viewer_pass(
            app,
            ctx,
            vec![button(true)],
            time + 0.05,
            covered,
        ));
        commands.extend(viewer_pass(
            app,
            ctx,
            vec![button(false)],
            time + 0.10,
            covered,
        ));
        commands
    }

    fn maximizes(commands: &[egui::ViewportCommand]) -> bool {
        commands
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::Maximized(_)))
    }

    #[test]
    fn page_arrow_clicks_only_turn_pages() {
        let dir = temp_test_dir("page-arrow-clicks");
        let (mut app, ctx, _) = strip_test_app(&dir, "arrow-book", 9, false);
        app.view_mode = ViewMode::Single;

        // Two quick clicks are two turns, not the double-click command.
        let mut commands = click_viewer(&mut app, &ctx, NEXT_ARROW, 1.0, false);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
        commands.extend(click_viewer(&mut app, &ctx, NEXT_ARROW, 1.15, false));
        assert_eq!(app.session.queued_page_turns.map(|q| q.remaining), Some(1));
        assert!(!maximizes(&commands), "{commands:?}");

        // Beside the arrow the double click still runs its command.
        app.clear_pending_page_turns();
        let middle = VIEWER.center();
        let mut commands = click_viewer(&mut app, &ctx, middle, 5.0, false);
        commands.extend(click_viewer(&mut app, &ctx, middle, 5.15, false));
        assert!(maximizes(&commands), "{commands:?}");
        assert!(app.session.pending_page_turn.is_none());

        // A dialog above the arrow takes the click.
        for time in [9.0, 10.0] {
            click_viewer(&mut app, &ctx, NEXT_ARROW, time, true);
        }
        assert!(app.session.pending_page_turn.is_none());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_edge_prompt_survives_the_click_that_opens_it() {
        let dir = temp_test_dir("edge-prompt-click");
        let (mut app, ctx, _) = strip_test_app(&dir, "prompt-book", 3, false);
        app.view_mode = ViewMode::Single;
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Ask;
        app.session.current_page = 2;

        click_viewer(&mut app, &ctx, NEXT_ARROW, 1.0, false);
        assert!(app.session.edge_prompt.is_some(), "closed by its own click");
        // Asking again keeps it, a click beside it closes it.
        click_viewer(&mut app, &ctx, NEXT_ARROW, 2.0, false);
        assert!(app.session.edge_prompt.is_some());
        click_viewer(&mut app, &ctx, egui::pos2(500.0, 100.0), 3.0, false);
        assert!(app.session.edge_prompt.is_none());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_turn_back_undoes_the_turn_still_being_decoded() {
        let dir = temp_test_dir("turn-back-pending");
        let (mut app, _ctx, _) = strip_test_app(&dir, "undo-book", 100, false);
        app.view_mode = ViewMode::Single;
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;

        for page in [0, 50] {
            app.session.current_page = page;
            app.next_page();
            assert_eq!(
                app.session.pending_page_turn.map(|p| p.target),
                Some(page + 1)
            );
            app.previous_page();
            // Not the last page (the first page's edge action), nor page 49.
            assert!(app.session.pending_page_turn.is_none(), "from page {page}");
            assert!(app.session.queued_page_turns.is_none(), "from page {page}");
            assert_eq!(app.session.current_page, page);
        }

        // Against a jump it is one step back from the jump's page.
        app.jump_to_page(99, NavigationDirection::Forward);
        app.previous_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(98));
        // Without a pending turn the edge action still runs.
        app.clear_pending_page_turns();
        app.session.current_page = 0;
        app.previous_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(99));
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ten_page_step_counts_from_the_page_still_being_decoded() {
        let dir = temp_test_dir("long-step-pending");
        let (mut app, _ctx, _) = strip_test_app(&dir, "step-book", 35, false);
        app.view_mode = ViewMode::Single;
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;
        let mut targets = Vec::new();
        for _ in 0..5 {
            app.move_pages(10);
            targets.push(app.session.pending_page_turn.map(|p| p.target));
        }
        // It stops at the last page: wrapping needs that page on screen first.
        assert_eq!(targets, [Some(10), Some(20), Some(30), Some(34), Some(34)]);
        assert!(app.session.queued_page_turns.is_none());

        // The other way starts from the page on screen, as before.
        app.session.pending_page_turn = None;
        app.session.current_page = 20;
        app.move_pages(10);
        app.move_pages(-10);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(10));
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_end_of_a_two_page_book_keeps_the_pairs() {
        let dir = temp_test_dir("double-end");
        let (mut app, ctx, _) = strip_test_app(&dir, "double-book", 10, false);
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;
        for (mode, current, expected) in [
            (ViewMode::DoubleLeftToRight, 0, 8),
            (ViewMode::DoubleLeftToRight, 4, 8),
            // Pairs shifted by hand stay shifted.
            (ViewMode::DoubleRightToLeft, 3, 9),
            (ViewMode::Single, 0, 9),
        ] {
            app.view_mode = mode;
            app.clear_pending_page_turns();
            app.session.current_page = current;
            app.apply_command(&ctx, AppCommand::End);
            assert_eq!(
                app.session.pending_page_turn.map(|p| p.target),
                Some(expected),
                "{mode:?} from {current}"
            );
        }
        // Going back over the first pair wraps to the last pair.
        app.view_mode = ViewMode::DoubleLeftToRight;
        app.clear_pending_page_turns();
        app.session.current_page = 0;
        app.previous_page();
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(8));
        // Ten pages on stops at the last pair too, and from there it is a turn
        // past the end, which wraps here.
        for (current, expected) in [(4, 8), (3, 9), (8, 0)] {
            app.clear_pending_page_turns();
            app.session.current_page = current;
            app.move_pages(10);
            assert_eq!(
                app.session.pending_page_turn.map(|p| p.target),
                Some(expected),
                "ten pages from {current}"
            );
        }

        // A Smart pair at the end counts as the end as well.
        app.view_mode = ViewMode::SmartDoubleLeftToRight;
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Ask;
        app.clear_pending_page_turns();
        app.session.current_page = 8;
        for page in [8, 9] {
            let key = app.page_key_at(page, app.session.target_long_edge).unwrap();
            app.session.page_metrics.insert(
                key.page_id,
                PageMetrics {
                    width: 700.0,
                    height: 1000.0,
                },
            );
            app.session
                .decoded_pages
                .put(key, dummy_page(app.session.target_long_edge));
        }
        app.move_pages(10);
        assert!(app.session.edge_prompt.is_some());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_first_zoom_step_starts_from_the_size_on_screen() {
        let dir = temp_test_dir("zoom-from-fit");
        let (mut app, ctx, _) = strip_test_app(&dir, "zoom-book", 3, false);
        app.view_mode = ViewMode::Single;
        app.fit_mode = FitMode::FitPage;
        // A page fitted at 36 %, after an older manual zoom of 200 %.
        app.session.painted_zoom = Some(0.36);
        app.session.manual_zoom = 2.0;
        assert_eq!(app.shown_zoom(), Some(0.36));
        app.apply_command(&ctx, AppCommand::Zoom(0.9));
        assert_eq!(app.fit_mode, FitMode::Manual);
        assert!((app.session.manual_zoom - 0.324).abs() < 1e-4);
        // From then on it is an ordinary manual zoom.
        app.apply_command(&ctx, AppCommand::ZoomFine(0.01));
        assert!((app.session.manual_zoom - 0.334).abs() < 1e-4);

        // Fitted below the smallest manual zoom: zooming out must not enlarge.
        app.fit_mode = FitMode::FitPage;
        app.session.painted_zoom = Some(0.05);
        app.apply_command(&ctx, AppCommand::Zoom(0.9));
        assert!((app.session.manual_zoom - 0.05).abs() < 1e-4);

        // The strip starts from its column, also from the top bar's buttons.
        app.view_mode = ViewMode::VerticalStrip;
        app.fit_mode = FitMode::FitWidth;
        app.session.page_metrics.insert(
            PageId(0),
            PageMetrics {
                width: 2000.0,
                height: 9000.0,
            },
        );
        app.note_strip_dims_changed();
        let shown = app.shown_zoom().expect("strip zoom");
        assert!((shown - 0.5).abs() < 1e-3, "{shown}");
        app.adjust_zoom(0.9);
        assert!((app.session.manual_zoom - 0.45).abs() < 1e-3);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pinch_zooms_toward_the_pointer_and_a_key_toward_the_middle() {
        let dir = temp_test_dir("zoom-anchor");
        let (mut app, ctx, _) = strip_test_app(&dir, "anchor-book", 3, false);
        app.view_mode = ViewMode::Single;
        app.fit_mode = FitMode::Manual;
        let detail_at = |app: &super::SuiSuiViewApp, pos: Pos2| {
            let spread = app.session.painted_spread.expect("a painted page");
            (pos - spread.min) / spread.size()
        };
        let corner = egui::pos2(300.0, 100.0);
        let moved = egui::Event::PointerMoved(corner);
        viewer_pass(&mut app, &ctx, vec![moved], 1.0, false);
        let before = detail_at(&app, corner);
        // Two steps in one pass still start from the page on screen.
        viewer_pass(&mut app, &ctx, vec![egui::Event::Zoom(1.21)], 1.1, false);
        assert!((app.session.manual_zoom - 1.21).abs() < 1e-3);
        assert!(app.session.pan != Vec2::ZERO);
        let after = detail_at(&app, corner);
        assert!((after - before).length() < 1e-3, "{before:?} {after:?}");

        let middle = VIEWER.center();
        let before = detail_at(&app, middle);
        app.apply_command(&ctx, AppCommand::Zoom(1.1));
        viewer_pass(&mut app, &ctx, vec![], 1.2, false);
        let after = detail_at(&app, middle);
        assert!((after - before).length() < 1e-3, "{before:?} {after:?}");
        assert!(app.session.zoom_from.is_none());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Between the turn and the next settled paint the page has no place yet.
    #[test]
    fn a_wheel_still_running_after_a_turn_does_not_turn_the_next_page() {
        let dir = temp_test_dir("wheel-after-turn");
        let (mut app, ctx, _) = strip_test_app(&dir, "wheel-book", 5, false);
        app.view_mode = ViewMode::Single;
        app.fit_mode = FitMode::Manual;
        app.session.manual_zoom = 3.0;
        app.settings.wheel_mode = crate::core::state::WheelMode::ScrollWhenZoomed;
        let over_page = egui::Event::PointerMoved(VIEWER.center());
        viewer_pass(&mut app, &ctx, vec![over_page], 1.0, false);
        assert!(app.session.spread_overflows_height);
        // What a page turn leaves behind.
        app.session.painted_spread = None;
        let notch = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -1.0),
            modifiers: egui::Modifiers::NONE,
        };
        viewer_pass(&mut app, &ctx, vec![notch], 1.1, false);
        assert!(app.session.pending_page_turn.is_none());
        assert_eq!(app.session.current_page, 0);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rotated_page_is_laid_out_and_decoded_as_it_lies() {
        let dir = temp_test_dir("rotated-layout");
        let (mut app, ctx, _) = strip_test_app(&dir, "rotated-book", 1, false);
        let source = app.session.source.clone().unwrap();
        let size = |width, height| PageMetrics { width, height };
        app.session
            .page_metrics
            .insert(PageId(0), size(1000.0, 1500.0));
        app.note_strip_dims_changed();
        let height = |app: &super::SuiSuiViewApp| {
            app.strip_fallback_height(source.as_ref(), 1, 1000.0, 800.0)
        };
        assert!((height(&app) - 1500.0).abs() < 0.1);
        app.apply_command(&ctx, AppCommand::RotateClockwise);
        assert!((height(&app) - 666.7).abs() < 0.1);
        app.apply_command(&ctx, AppCommand::RotateClockwise);
        assert!((height(&app) - 1500.0).abs() < 0.1);

        // In fit width it is the file's height that spans the window.
        app.session
            .page_metrics
            .insert(PageId(0), size(6000.0, 4000.0));
        app.note_strip_dims_changed();
        app.session.strip_visible_indices = vec![0];
        let window = egui::vec2(2560.0, 1440.0);
        for mode in [ViewMode::Single, ViewMode::VerticalStrip] {
            app.view_mode = mode;
            assert_eq!(app.target_long_edge_for(window, 1.0), 2560, "{mode:?}");
            app.apply_command(&ctx, AppCommand::RotateClockwise);
            assert_eq!(app.target_long_edge_for(window, 1.0), 3840, "{mode:?}");
            app.apply_command(&ctx, AppCommand::RotateCounterClockwise);
        }
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_page_key_at_the_end_of_the_strip_asks_at_once() {
        let dir = temp_test_dir("strip-edge-key");
        let (mut app, ctx, _) = strip_test_app(&dir, "edge-key-book", 2, false);
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Ask;
        app.settings.strip_panel_snap = false;
        for page in 0..2 {
            app.session.page_metrics.insert(
                PageId(page),
                PageMetrics {
                    width: 1000.0,
                    height: 4000.0,
                },
            );
        }
        app.note_strip_dims_changed();
        app.strip_jump_to_page(0);
        let asks = |app: &super::SuiSuiViewApp| app.session.edge_prompt.map(|p| p.direction);

        app.apply_command(&ctx, AppCommand::NextPage);
        assert_eq!(asks(&app), None);
        assert!(app.session.strip_scroll_pending_px > 0.0);
        app.session.strip_scroll_pending_px = 0.0;
        app.strip_scroll_by(20_000.0);
        assert_eq!(asks(&app), None, "reaching the end is not going past it");
        app.apply_command(&ctx, AppCommand::NextPage);
        assert_eq!(asks(&app), Some(NavigationDirection::Forward));

        // Pushing on keeps the prompt, leaving the end takes it down.
        app.strip_scroll_by(50.0);
        assert_eq!(asks(&app), Some(NavigationDirection::Forward));
        app.strip_scroll_by(-100.0);
        assert_eq!(asks(&app), None);
        app.strip_scroll_by(20_000.0);
        app.open_edge_prompt(NavigationDirection::Forward);
        app.strip_jump_to_page(0);
        assert_eq!(asks(&app), None);

        app.apply_command(&ctx, AppCommand::PreviousPage);
        assert_eq!(asks(&app), Some(NavigationDirection::Backward));
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_strip_slideshow_shows_all_of_a_tall_page() {
        let dir = temp_test_dir("strip-slideshow");
        let (mut app, ctx, _) = strip_test_app(&dir, "strip-show", 2, false);
        app.settings.strip_panel_snap = false;
        for page in 0..2 {
            app.session.page_metrics.insert(
                PageId(page),
                PageMetrics {
                    width: 1000.0,
                    height: 4000.0,
                },
            );
        }
        app.strip_jump_to_page(0);
        assert!(!app.strip_at_book_end());
        app.toggle_slideshow();
        let mut steps = 0;
        while !app.strip_at_book_end() {
            app.advance_slideshow(&ctx);
            let step = app.session.strip_scroll_pending_px;
            assert!(step > 0.0 && step <= 800.0, "{step}");
            app.session.strip_scroll_pending_px = 0.0;
            app.strip_scroll_by(step);
            steps += 1;
            assert!(steps < 50);
        }
        // Two pages of five screens each, with a little overlap.
        assert!(steps >= 10, "{steps}");
        assert!(app.slideshow_running());
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;
        app.advance_slideshow(&ctx);
        assert!(!app.slideshow_running());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_slideshow_message_names_the_keys_bound_now() {
        use crate::core::state::{CommandId, Language};

        let dir = temp_test_dir("slideshow-keys");
        let (mut app, _ctx, _) = strip_test_app(&dir, "slideshow-keys", 2, false);
        app.settings.language = Language::EnUs;
        for binding in &mut app.settings.key_bindings {
            if binding.command == CommandId::ToggleSlideshow {
                binding.shortcut = KeyShortcut::new(KeyCode::F3);
            }
        }
        app.toggle_slideshow();
        assert!(app.toast.ends_with("To stop: F3 / Esc"), "{}", app.toast);

        app.toggle_slideshow();
        app.settings.key_bindings.clear();
        app.toggle_slideshow();
        assert!(!app.toast.contains("To stop"), "{}", app.toast);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_oversized_decode_stands_in_until_the_normal_one_arrives() {
        let dir = temp_test_dir("oversized-stand-in");
        let (mut app, ctx, _) = strip_test_app(&dir, "tall-book", 2, false);
        app.view_mode = ViewMode::Single;
        app.fit_mode = FitMode::FitPage;
        app.session.target_long_edge = 2048;
        let normal = app.page_key_at(0, 2048).unwrap();
        let oversized = PageCacheKey {
            target_long_edge: MAX_TARGET_LONG_EDGE + 2000,
            ..normal
        };
        app.session
            .decoded_pages
            .put(oversized, dummy_page(oversized.target_long_edge));

        // Painted, but not a finished page turn.
        assert_eq!(app.oversized_page_key(normal), Some(oversized));
        assert!(app.final_quality_page_key(normal).is_none());
        app.schedule_original_inspection_cache_cleanup(&ctx);
        std::thread::sleep(std::time::Duration::from_millis(40));
        app.drain_pending_original_inspection_cache_cleanup(&ctx);
        assert!(app.session.decoded_pages.peek(&oversized).is_some());

        app.session.decoded_pages.put(normal, dummy_page(2048));
        app.drain_pending_original_inspection_cache_cleanup(&ctx);
        assert!(app.session.decoded_pages.peek(&oversized).is_none());
        assert!(!app.original_inspection_cache_cleanup_pending());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_smart_spread_has_one_current_page_whichever_way_it_is_reached() {
        let dir = temp_test_dir("smart-current-page");
        let (mut app, _ctx, _) = strip_test_app(&dir, "smart-book", 10, false);
        app.view_mode = ViewMode::SmartDoubleLeftToRight;
        let metrics = PageMetrics {
            width: 700.0,
            height: 1000.0,
        };
        for index in 0..10 {
            let key = app
                .page_key_at(index, app.session.target_long_edge)
                .unwrap();
            app.session.page_metrics.insert(key.page_id, metrics);
            app.session
                .decoded_pages
                .put(key, dummy_page(app.session.target_long_edge));
        }

        app.next_page();
        app.next_page();
        assert_eq!(app.session.current_page, 4);
        app.next_page();
        app.previous_page();
        assert_eq!(app.spread_indices(), vec![4, 5]);
        assert_eq!(app.session.current_page, 4, "reached backwards");
        // Wrapping is a turn as well.
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;
        app.session.current_page = 0;
        app.previous_page();
        assert_eq!(app.session.current_page, 8);

        // A jump keeps the page that was asked for, also when sizes arrive.
        app.jump_to_page(5, NavigationDirection::Backward);
        app.settle_turned_spread_page();
        assert_eq!(app.session.current_page, 5);
        app.previous_page();
        assert_eq!(app.session.current_page, 2);

        // The neighbour's size is not known yet: settle once it is.
        app.jump_to_page(6, NavigationDirection::Forward);
        app.session.page_metrics.remove(&PageId(4));
        app.previous_page();
        assert_eq!(app.session.current_page, 5);
        app.session.page_metrics.insert(PageId(4), metrics);
        app.settle_turned_spread_page();
        assert_eq!(app.session.current_page, 4);

        // One page back from there re-pairs the grid, so it shows on screen.
        app.force_move_pages(-1);
        assert_eq!(app.spread_indices(), vec![3, 4]);
        assert_eq!(app.session.current_page, 3);

        // While the next page is still decoding, the pages on screen must not
        // pair up differently on their own.
        let target = app.session.target_long_edge;
        for index in [4, 5] {
            let key = app.page_key_at(index, target).unwrap();
            app.session.decoded_pages.pop(&key);
        }
        app.force_move_pages(1);
        assert!(app.session.pending_page_turn.is_some());
        assert_eq!(app.spread_indices(), vec![3, 4]);
        // Nor when the key is pressed again, or the turn is given up.
        app.force_move_pages(1);
        assert_eq!(app.spread_indices(), vec![3, 4]);
        assert!(app.session.queued_page_turns.is_none());
        app.clear_pending_page_turns();
        assert_eq!(app.session.smart_spread_phase, 1);
        assert_eq!(app.spread_indices(), vec![3, 4]);
        app.force_move_pages(1);
        // Taken back, everything is as it was.
        app.force_move_pages(-1);
        assert!(app.session.pending_page_turn.is_none());
        assert_eq!(app.spread_indices(), vec![3, 4]);
        app.force_move_pages(1);
        for index in [4, 5] {
            let key = app.page_key_at(index, target).unwrap();
            app.session.decoded_pages.put(key, dummy_page(target));
        }
        app.commit_pending_page_turn_if_ready();
        assert_eq!(app.spread_indices(), vec![4, 5]);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Turned to as soon as its first page was there, a pair used to show that
    /// page alone and then move it aside for the second one.
    #[test]
    fn a_smart_turn_waits_until_the_size_of_both_pages_is_known() {
        let dir = temp_test_dir("smart-pair-wait");
        let (mut app, _ctx, _) = strip_test_app(&dir, "pair-book", 10, false);
        app.view_mode = ViewMode::SmartDoubleLeftToRight;
        let target = app.session.target_long_edge;
        let arrive = |app: &mut super::SuiSuiViewApp, index: usize| {
            let key = app.page_key_at(index, target).unwrap();
            app.session.page_metrics.insert(
                key.page_id,
                PageMetrics {
                    width: 700.0,
                    height: 1000.0,
                },
            );
            app.session.decoded_pages.put(key, dummy_page(target));
        };
        for index in [0, 1, 4] {
            arrive(&mut app, index);
        }
        app.jump_to_page(4, NavigationDirection::Forward);
        assert!(app.session.pending_page_turn.is_some());
        assert_eq!(app.session.current_page, 0);
        arrive(&mut app, 5);
        app.commit_pending_page_turn_if_ready();
        assert_eq!(app.session.current_page, 4);
        assert_eq!(app.spread_indices(), vec![4, 5]);

        // A second page that cannot be decoded must not hold the turn up.
        arrive(&mut app, 6);
        app.jump_to_page(6, NavigationDirection::Forward);
        assert!(app.session.pending_page_turn.is_some());
        let broken = app.page_key_at(7, target).unwrap();
        app.session.page_errors.insert(
            broken,
            crate::core::worker::PageError::Detail("broken".to_owned()),
        );
        app.commit_pending_page_turn_if_ready();
        assert_eq!(app.session.current_page, 6);
        assert_eq!(app.spread_indices(), vec![6]);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// With fit width a tall page needs a larger decode than the page before
    /// it. The turn waiting behind that page must not be lost to it.
    #[test]
    fn a_queued_turn_survives_a_page_that_changes_the_decode_size() {
        let dir = temp_test_dir("queued-new-size");
        let (mut app, ctx, _) = strip_test_app(&dir, "mixed-book", 10, false);
        app.view_mode = ViewMode::Single;
        for (page, height) in [(0, 1000.0), (1, 4000.0)] {
            app.session.page_metrics.insert(
                PageId(page),
                PageMetrics {
                    width: 1000.0,
                    height,
                },
            );
        }
        viewer_pass(&mut app, &ctx, Vec::new(), 1.0, false);
        let size = app.session.target_long_edge;
        app.next_page();
        app.next_page();
        let key = app.page_key_at(1, size).unwrap();
        app.session.decoded_pages.put(key, dummy_page(size));
        app.commit_pending_page_turn_if_ready();
        assert_eq!(app.session.current_page, 1);

        viewer_pass(&mut app, &ctx, Vec::new(), 1.1, false);
        assert_ne!(app.session.target_long_edge, size);
        app.drive_queued_page_turn_after_paint(&ctx);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(2));
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn leaving_the_strip_for_two_pages_ends_its_scroll() {
        let dir = temp_test_dir("strip-to-double");
        let (mut app, ctx, _) = strip_test_app(&dir, "glide-book", 10, false);
        app.session.strip_scroll_pending_px = 300.0;
        app.session.strip_flick_pending_px = 50.0;
        let two_pages = AppCommand::SetDouble(ReadingDirection::LeftToRight);
        app.apply_command(&ctx, two_pages);
        assert_eq!(app.view_mode, ViewMode::DoubleLeftToRight);
        // A slideshow waits for as long as any of it is left.
        assert_eq!(app.session.strip_scroll_pending_px, 0.0);
        assert_eq!(app.session.strip_flick_pending_px, 0.0);

        // Asked for again, it leaves the turn being decoded alone.
        app.next_page();
        app.apply_command(&ctx, two_pages);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(2));
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_decode_size_follows_the_shifted_smart_pairs() {
        let dir = temp_test_dir("smart-decode-size");
        // With a lone cover the pairs are 1-2, 3-4 and so on. The size of a
        // page is known up to `known`.
        for (page_count, known, current, expected) in [
            // The partner's size is still missing: count on a pair.
            (10, 4, 3, 2),
            // The last page of the last pair, as End leaves it.
            (5, 5, 4, 2),
            (10, 1, 0, 1),
        ] {
            let book = format!("shifted-{page_count}-{current}");
            let (mut app, _ctx, _) = strip_test_app(&dir, &book, page_count, false);
            app.view_mode = ViewMode::SmartDoubleLeftToRight;
            app.session.smart_spread_phase = 1;
            app.session.current_page = current;
            for index in 0..known {
                app.session.page_metrics.insert(
                    PageId(index),
                    PageMetrics {
                        width: 700.0,
                        height: 1000.0,
                    },
                );
            }
            assert_eq!(app.page_viewport_count_for_target(), expected, "{book}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_last_page_opens_one_next_book_however_often_it_is_hit() {
        let dir = temp_test_dir("edge-next-book");
        let (mut app, _ctx, _) = strip_test_app(&dir, "edge-book", 3, false);
        app.view_mode = ViewMode::Single;
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::NextBook;
        app.session.current_page = 2;
        // The next book is loading; the finished one is still on screen.
        app.loader_pending = true;
        for _ in 0..5 {
            app.next_page();
        }
        assert!(!app.sibling_book_turn_reserved());
        // An explicit next-book command is still reserved.
        app.open_sibling_book(1);
        assert!(app.sibling_book_turn_reserved());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "release-only synthetic perf probe; run explicitly with --release -- --ignored --nocapture"]
    fn strip_scroll_10k_pages_perf_probe() {
        use std::hint::black_box;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = temp_test_dir("strip-perf-probe");
        let calls = Arc::new(AtomicUsize::new(0));
        let (mut app, ctx, book_path) = strip_test_app(&dir, "perf-10k", 10_000, false);
        app.session.source = Some(Arc::new(CountingStripBook {
            path: book_path,
            count: 10_000,
            page_id_calls: calls.clone(),
        }));
        for i in 0..10_000u32 {
            app.session
                .strip_dim_hints
                .insert(PageId(i), [1000, 5000 + (i * 71) % 800]);
        }
        app.note_strip_dims_changed();
        app.strip_jump_to_page(0);
        let paint_once = |app: &mut super::SuiSuiViewApp| {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                let viewport =
                    egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 800.0));
                app.paint_strip(
                    ctx,
                    &ctx.layer_painter(egui::LayerId::background()),
                    viewport,
                );
            });
        };
        paint_once(&mut app);

        // Single steady scroll + paint call count.
        calls.store(0, Ordering::Relaxed);
        app.strip_scroll_by(52.0);
        let scroll_calls = calls.swap(0, Ordering::Relaxed);
        paint_once(&mut app);
        let paint_calls = calls.swap(0, Ordering::Relaxed);

        // Timed 200 steady scroll steps (52px each) in release build.
        let steps = 200usize;
        let mut samples_us = Vec::with_capacity(steps);
        for _ in 0..steps {
            let t0 = std::time::Instant::now();
            app.strip_scroll_by(black_box(52.0));
            samples_us.push(t0.elapsed().as_nanos() as f64 / 1000.0);
        }
        samples_us.sort_by(|a, b| a.total_cmp(b));
        let median_us = samples_us[samples_us.len() / 2];
        let p95_us = samples_us[(samples_us.len() * 95 / 100).min(samples_us.len() - 1)];
        let total_ms: f64 = samples_us.iter().sum::<f64>() / 1000.0;
        let total_calls = calls.swap(0, Ordering::Relaxed);

        // Timed 50 scroll+paint frames (52px each) in release build.
        let frame_steps = 50usize;
        let mut frame_us = Vec::with_capacity(frame_steps);
        for _ in 0..frame_steps {
            let t0 = std::time::Instant::now();
            app.strip_scroll_by(black_box(52.0));
            paint_once(&mut app);
            frame_us.push(t0.elapsed().as_nanos() as f64 / 1000.0);
        }
        frame_us.sort_by(|a, b| a.total_cmp(b));
        let frame_median_us = frame_us[frame_us.len() / 2];
        let frame_p95_us = frame_us[(frame_us.len() * 95 / 100).min(frame_us.len() - 1)];
        let frame_total_ms: f64 = frame_us.iter().sum::<f64>() / 1000.0;
        let frame_calls = calls.load(Ordering::Relaxed);
        println!(
            "strip_scroll_10k_probe scroll_calls={scroll_calls} paint_calls={paint_calls} steps={steps} total_ms={total_ms:.3} median_us={median_us:.2} p95_us={p95_us:.2} timed_scroll_calls={total_calls} frame_steps={frame_steps} frame_total_ms={frame_total_ms:.3} frame_median_us={frame_median_us:.2} frame_p95_us={frame_p95_us:.2} frame_calls={frame_calls}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn escape_leaves_fullscreen_before_it_quits() {
        let dir = temp_test_dir("escape-fullscreen");
        let (mut app, ctx, _) = strip_test_app(&dir, "escape-book", 3, false);
        app.settings.top_bar_pinned = true;
        assert!(app.top_bar_takes_space());
        app.apply_command(&ctx, AppCommand::ToggleFullscreen);
        // The pinned bar gives its place to the picture.
        assert!(app.fullscreen && !app.top_bar_takes_space());
        app.apply_command(&ctx, AppCommand::QuitFromEsc);
        assert!(!app.fullscreen && !app.close_requested);
        assert!(app.top_bar_takes_space());
        app.apply_command(&ctx, AppCommand::QuitFromEsc);
        assert!(app.close_requested);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The empty window may be saying why the last file could not be opened.
    #[test]
    fn close_without_a_book_leaves_the_empty_window_alone() {
        let dir = temp_test_dir("close-nothing");
        let (mut app, ctx, _) = strip_test_app(&dir, "closed-book", 3, false);
        app.toggle_slideshow();
        app.apply_command(&ctx, AppCommand::CloseBook);
        assert!(app.session.source.is_none() && app.slideshow_running());
        app.open_failure = Some("damaged".to_owned());
        app.toast.clear();
        app.apply_command(&ctx, AppCommand::CloseBook);
        assert_eq!(app.open_failure.as_deref(), Some("damaged"));
        assert!(app.toast.is_empty());

        // A slideshow that lost its book does not talk over the reason either.
        app.toast = "deleted".to_owned();
        app.drive_slideshow(&ctx);
        assert!(!app.slideshow_running());
        assert_eq!(app.toast, "deleted");
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The window that was maximized before is restored by leaving fullscreen,
    /// not by shrinking the fullscreen window.
    #[test]
    fn maximize_or_restore_leaves_fullscreen() {
        let dir = temp_test_dir("maximize-fullscreen");
        let (mut app, ctx, _) = strip_test_app(&dir, "restore-book", 3, false);
        app.fullscreen = true;
        app.maximized = true;
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            app.apply_command(ctx, AppCommand::ToggleMaximized)
        });
        let commands: Vec<_> = output
            .viewport_output
            .into_values()
            .flat_map(|viewport| viewport.commands)
            .collect();
        assert!(
            commands.contains(&egui::ViewportCommand::Fullscreen(false)),
            "{commands:?}"
        );
        assert!(!maximizes(&commands), "{commands:?}");
        assert!(!app.fullscreen && app.maximized);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Tab leads to the toolbar, but must not leave the book without its keys.
    #[test]
    fn a_shortcut_takes_the_keyboard_back_from_the_toolbar() {
        let dir = temp_test_dir("tab-focus");
        let mut screen = super::test_screen::Screen::new(&dir);
        let book = dir.join("tab-book");
        screen.app.session.source = Some(Arc::new(StripTestBook {
            path: book.clone(),
            id: "tab-book".to_owned(),
            count: 10,
        }));
        screen.app.session.book_id = Some("tab-book".to_owned());
        screen.app.session.opened_path = Some(book);
        screen.app.session.open_origin = Some(super::OpenOrigin::ZipCbz);
        screen.app.view_mode = ViewMode::Single;
        screen.settle();
        let focused = |screen: &super::test_screen::Screen| {
            screen.app.egui_ctx.memory(|memory| memory.focused())
        };

        // In fullscreen there is no bar, and Tab used to stop at the page.
        for fullscreen in [false, true] {
            screen.app.fullscreen = fullscreen;
            screen.app.clear_pending_page_turns();
            screen.press(egui::Key::Tab);
            screen.press(egui::Key::PageDown);
            assert_eq!(
                screen.app.session.pending_page_turn.map(|p| p.target),
                Some(1),
                "fullscreen: {fullscreen}"
            );
        }

        // The multiply key of the number pad sends its text alone.
        screen.app.fullscreen = false;
        screen.app.fit_mode = FitMode::FitPage;
        screen.press(egui::Key::Tab);
        screen.write("*");
        assert_eq!(screen.app.fit_mode, FitMode::Original);
        assert!(focused(&screen).is_none());

        // Arrow keys belong to a slider in the window beside the page.
        screen.app.adjustments.open = true;
        screen.settle();
        for _ in 0..40 {
            screen.press(egui::Key::Tab);
            let layer = focused(&screen)
                .and_then(|id| screen.app.egui_ctx.read_response(id))
                .map(|response| response.layer_id.order);
            if layer == Some(egui::Order::Middle) {
                break;
            }
        }
        let in_window = focused(&screen);
        assert!(in_window.is_some());
        screen.press(egui::Key::ArrowRight);
        assert!(screen.app.session.pending_page_turn.is_none());
        screen.app.adjustments.open = false;
        if let Some(id) = in_window {
            screen
                .app
                .egui_ctx
                .memory_mut(|memory| memory.surrender_focus(id));
        }

        // Space presses the button that has the focus.
        screen.app.clear_pending_page_turns();
        screen.press(egui::Key::Tab);
        assert!(focused(&screen).is_some());
        screen.press(egui::Key::Space);
        assert!(screen.app.session.pending_page_turn.is_none());
        screen.press(egui::Key::Escape);
        assert!(focused(&screen).is_none() && !screen.app.close_requested);

        // A digit typed as a page number is not the two-page shortcut.
        screen.click("1 / 10");
        let page_number = focused(&screen);
        assert!(page_number.is_some());
        screen.press(egui::Key::Num7);
        assert_eq!(focused(&screen), page_number);
        assert_eq!(screen.app.view_mode, ViewMode::Single);
        drop(screen);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_on_at_the_end_never_leaves_a_book_that_asks() {
        let dir = temp_test_dir("edge-once-more");
        let (mut app, ctx, _) = strip_test_app(&dir, "end-book", 3, false);
        app.view_mode = ViewMode::Single;
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Ask;
        app.session.current_page = 2;
        app.next_page();
        assert!(app.session.edge_prompt.is_some());
        // However late the next turn comes.
        for _ in 0..2 {
            std::thread::sleep(std::time::Duration::from_millis(450));
            app.next_page();
            assert!(app.session.edge_prompt.is_some() && !app.loader_pending);
        }
        app.apply_command(&ctx, AppCommand::NextBook);
        assert!(app.loader_pending, "the next file is being opened");
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_wheel_turns_pages_over_the_seek_bar_too() {
        let dir = temp_test_dir("seek-bar-wheel");
        let (mut app, ctx, _) = strip_test_app(&dir, "wheel-book", 9, false);
        app.view_mode = ViewMode::Single;
        let on_the_bar = egui::pos2(500.0, VIEWER.bottom() - 30.0);
        for (covered, start, expected) in [(false, 1.0, Some(1)), (true, 5.0, None)] {
            app.clear_pending_page_turns();
            let moved = egui::Event::PointerMoved(on_the_bar);
            viewer_pass(&mut app, &ctx, vec![moved], start, covered);
            for step in 1..4 {
                let time = start + 0.2 * f64::from(step);
                viewer_pass(&mut app, &ctx, vec![], time, covered);
            }
            let notch_down = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -1.0),
                modifiers: egui::Modifiers::NONE,
            };
            viewer_pass(&mut app, &ctx, vec![notch_down], start + 1.0, covered);
            assert_eq!(
                app.session.pending_page_turn.map(|p| p.target),
                expected,
                "covered: {covered}"
            );
        }
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_click_on_the_seek_bar_jumps_there_and_a_single_image_has_none() {
        let dir = temp_test_dir("seek-bar");
        let (mut app, ctx, _) = strip_test_app(&dir, "seek-book", 101, false);
        app.view_mode = ViewMode::Single;
        let viewer = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0));
        let mut time = 0.0;
        let mut frame = |app: &mut super::SuiSuiViewApp, events: Vec<egui::Event>| {
            time += 0.2;
            let input = egui::RawInput {
                screen_rect: Some(viewer),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.show_page_seek_bar(ctx, viewer));
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let click = |app: &mut super::SuiSuiViewApp,
                     frame: &mut dyn FnMut(&mut super::SuiSuiViewApp, Vec<egui::Event>),
                     x: f32| {
            let pos = egui::pos2(x, 700.0 - 12.0 - 20.0);
            frame(app, vec![egui::Event::PointerMoved(pos)]);
            frame(app, vec![]);
            frame(app, vec![button(pos, true)]);
            frame(app, vec![button(pos, false)]);
            frame(app, vec![]);
        };
        // The track runs from 32 to 884 points here.
        click(&mut app, &mut frame, 32.0 + 852.0 * 0.5);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(50));
        app.clear_pending_page_turns();
        // A right-to-left spread reads from the right end.
        app.view_mode = ViewMode::DoubleRightToLeft;
        click(&mut app, &mut frame, 32.0 + 852.0 * 0.1);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(90));
        app.clear_pending_page_turns();

        app.session.open_origin = Some(super::OpenOrigin::SingleImage);
        click(&mut app, &mut frame, 500.0);
        assert!(app.session.pending_page_turn.is_none());
        assert_eq!(app.seekable_pages(&ctx), None);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The panel used to grow past its frame, which moved the close button off
    /// the right edge.
    #[test]
    fn the_bookmark_panel_keeps_its_width_in_both_languages() {
        let dir = temp_test_dir("bookmark-panel-width");
        let (mut app, ctx, _) = strip_test_app(&dir, "panel-book", 3, false);
        super::ui::theme::apply_app_theme(&ctx);
        for language in [
            crate::core::state::Language::KoKr,
            crate::core::state::Language::EnUs,
        ] {
            app.settings.language = language;
            app.bookmark_popover_open = true;
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 700.0),
                    )),
                    ..Default::default()
                };
                let _ = ctx.run(input, |ctx| app.show_bookmark_popover(ctx));
            }
            let width = ctx
                .memory(|memory| memory.area_rect(egui::Id::new("bookmark_popover")))
                .expect("panel shown")
                .width();
            assert!((429.0..432.0).contains(&width), "{language:?}: {width}");
        }
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }
}
