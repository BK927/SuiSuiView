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
mod test_app;
#[cfg(test)]
mod test_plugin_fake;
#[cfg(test)]
mod test_screen;

pub(in crate::app) use adjacent_seed::{AdjacentSeedCache, AdjacentSeedEvent, SeededPreparedPage};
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
pub(in crate::app) use sibling_books::adjacent_sibling_book_paths_ordered;
pub(in crate::app) use viewer::{
    texture_options_for_sampling, transition_screen_sign, worker_center_page_for_mode,
    CurrentViewState, PageMetrics, PageVisual, StripAnchor, StripDimScanWorker, Transition,
    ViewMode, ViewTargetSettle,
};

pub(in crate::app) use keyboard::KeyboardLayer;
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
    /// The renderer's pools still hold the textures of the book before.
    pending_gpu_book_cleanup: bool,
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
    #[cfg(feature = "perf-diagnostics")]
    open_to_first_visible_trace: Option<perf::OpenToFirstVisibleTrace>,
    #[cfg(feature = "perf-diagnostics")]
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
            pending_gpu_book_cleanup: false,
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
            #[cfg(feature = "perf-diagnostics")]
            open_to_first_visible_trace: None,
            #[cfg(feature = "perf-diagnostics")]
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
            #[cfg(feature = "perf-diagnostics")]
            {
                app.open_to_first_visible_trace = Some(perf::OpenToFirstVisibleTrace::new_at(
                    origin.perf_label(),
                    started_at,
                ));
            }
            #[cfg(not(feature = "perf-diagnostics"))]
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
        // Nothing of the outgoing book is painted from here on, but its
        // textures outlive the session in the renderer.
        self.pending_gpu_book_cleanup = true;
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
        #[cfg(feature = "perf-diagnostics")]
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

    #[cfg(feature = "perf-diagnostics")]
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
    use super::commands::AppCommand;
    use super::test_app::{maximizes, strip_test_app, temp_test_dir, StripTestBook};
    use super::ViewMode;
    use crate::core::state::FitMode;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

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
}
