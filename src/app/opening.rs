use super::{
    adjacent_seed::{prepare_seeded_first_page, SeedTargetView},
    background_job::{BackgroundJob, BackgroundJobError},
    perf,
    session::OpenedBook,
    viewer::{StripAnchor, ViewMode, SPREAD_GAP_POINTS},
    PendingBookmarkJump, SeededPreparedPage, SuiSuiViewApp,
};
use crate::core::i18n::I18n;
use crate::core::source::{
    classify_path, open_source_from_path, BookSource, SharedSource, SourceError, SourceKind,
};
use crate::core::state::{
    AppSettings, BookRecordAdoption, FitMode, PageBookmarkPathRebase, PreparedBookState,
    ReadingDirection, ReadingPosition, StateStore, WindowPlacement,
};
use crate::core::worker::{
    clamp_navigation_target_long_edge, DecodeOptions, NavigationDirection,
    DEFAULT_TARGET_LONG_EDGE, PREVIEW_TARGET_LONG_EDGE,
};
use crossbeam_channel::{unbounded, Receiver};
use egui::Vec2;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Instant;

mod seed;
mod source_task;
mod state_prepare;
pub(in crate::app) use source_task::SourceTaskOutput;

use self::state_prepare::PreparedSourceContext;
pub(in crate::app) use self::state_prepare::{prepare_source_open, PreparedSourceOpen};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum OpenOrigin {
    Folder,
    ZipCbz,
    SingleImage,
    /// A real archive-like file opened through a plugin; handled like ZIP.
    PluginFile,
    /// A remote plugin book behind a virtual path: no file to reveal,
    /// delete or list siblings of.
    PluginRemote,
}

impl OpenOrigin {
    pub(in crate::app) fn perf_label(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::ZipCbz => "zip_cbz",
            Self::SingleImage => "single_image",
            Self::PluginFile => "plugin_file",
            Self::PluginRemote => "plugin_remote",
        }
    }
}

pub(in crate::app) struct LoaderEvent {
    pub(in crate::app) generation: u64,
    pub(in crate::app) path: PathBuf,
    pub(in crate::app) origin: OpenOrigin,
    pub(in crate::app) initial_direction: NavigationDirection,
    pub(in crate::app) view_fallback: Option<OpenViewFallback>,
    pub(in crate::app) explicit_page: Option<usize>,
    pub(in crate::app) failure_action: OpenFailureAction,
    pub(in crate::app) result: Result<PreparedSourceOpen, LoaderFailure>,
    pub(in crate::app) seeded_page: Option<SeededPreparedPage>,
    pub(in crate::app) seeded_followup_page: Option<SeededPreparedPage>,
    pub(in crate::app) discovery_attempt: u8,
}

pub(in crate::app) enum LoaderFailure {
    Source(SourceError),
    /// The thread opening the book ended without a result.
    Job(BackgroundJobError),
}

impl LoaderFailure {
    fn text(&self, i18n: I18n) -> String {
        match self {
            Self::Source(error) => source_task::source_error_text(error, i18n),
            Self::Job(error) => error.to_string(),
        }
    }
}

struct PendingLoaderRequest {
    generation: u64,
    path: PathBuf,
    failure_action: OpenFailureAction,
}

enum LoaderJobOutcome {
    Event(Box<LoaderEvent>),
    Failed {
        generation: u64,
        path: PathBuf,
        failure_action: OpenFailureAction,
        error: BackgroundJobError,
    },
}

#[derive(Default)]
pub(in crate::app) struct LoaderJob {
    job: BackgroundJob<LoaderEvent>,
    pending: Option<PendingLoaderRequest>,
}

impl LoaderJob {
    pub(in crate::app) fn request(
        &mut self,
        ctx: &egui::Context,
        generation: u64,
        path: PathBuf,
        failure_action: OpenFailureAction,
        work: impl FnOnce() -> LoaderEvent + Send + 'static,
    ) {
        self.pending = Some(PendingLoaderRequest {
            generation,
            path,
            failure_action,
        });
        self.job.request(ctx, work);
    }

    fn poll_detailed(&mut self) -> Option<LoaderJobOutcome> {
        match self.job.poll_detailed()? {
            Ok(event) => {
                self.pending = None;
                Some(LoaderJobOutcome::Event(Box::new(event)))
            }
            Err(error) => {
                let pending = self.pending.take()?;
                Some(LoaderJobOutcome::Failed {
                    generation: pending.generation,
                    path: pending.path,
                    failure_action: pending.failure_action,
                    error,
                })
            }
        }
    }

    pub(in crate::app) fn cancel(&mut self) {
        self.pending = None;
        self.job.cancel();
    }

    #[cfg(test)]
    pub(in crate::app) fn pending(&self) -> bool {
        self.job.pending()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum OpenFailureAction {
    KeepCurrent,
    ClearCurrent,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct OpenViewFallback {
    pub(in crate::app) reading_direction: ReadingDirection,
    pub(in crate::app) fit_mode: FitMode,
    pub(in crate::app) manual_zoom: f32,
    pub(in crate::app) view_mode: ViewMode,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ResolvedOpenView {
    reading_direction: ReadingDirection,
    fit_mode: FitMode,
    manual_zoom: f32,
    /// Smart two-page pairing grid offset (0 or 1). Books without a record start
    /// at 0, the grid every build before this one used.
    smart_spread_phase: u8,
    /// Persisted/inherited view mode, or `None` for legacy records with no
    /// token and no fallback — the caller then keeps today's session behavior.
    view_mode: Option<ViewMode>,
    /// Anchor scroll offset, meaningful only when `view_mode` is
    /// `Some(ViewMode::VerticalStrip)`.
    strip_offset_frac: Option<f32>,
}

pub(crate) struct StartupOpen {
    loader_rx: Receiver<LoaderEvent>,
    generation: u64,
    origin: OpenOrigin,
    started_at: Instant,
}

pub(in crate::app) struct StartupOpenParts {
    pub(in crate::app) loader_rx: Receiver<LoaderEvent>,
    pub(in crate::app) generation: u64,
    pub(in crate::app) origin: OpenOrigin,
    pub(in crate::app) started_at: Instant,
}

impl StartupOpen {
    pub(in crate::app) fn into_parts(self) -> StartupOpenParts {
        StartupOpenParts {
            loader_rx: self.loader_rx,
            generation: self.generation,
            origin: self.origin,
            started_at: self.started_at,
        }
    }
}

pub(crate) fn start_startup_open_loader(path: PathBuf, store: &StateStore) -> Option<StartupOpen> {
    let origin = open_origin_for_source_kind(classify_path(&path))?;
    let (event_tx, loader_rx) = unbounded();
    let generation = 1;
    let started_at = Instant::now();
    let load_path = path.clone();
    let settings = store.settings().clone();
    let target_long_edge = startup_seed_target_long_edge(store.window_placement());
    let store = store.fork_for_background();
    let decode = startup_decode_options(&settings);
    let resume_by_file_identity = settings.resume_by_file_identity;
    perf::record_startup_open_preload(origin.perf_label());
    thread::Builder::new()
        .name("suisuiview-startup-source-loader".to_owned())
        .spawn(move || {
            let event = startup_loader_event(load_path, generation, origin, |load_path| {
                let started = Instant::now();
                let source_result = open_source_from_path(load_path);
                perf::record_open_source(started, origin.perf_label(), source_result.is_ok());
                let result = match source_result {
                    Ok((source, forced_page)) => Ok(prepare_source_open(
                        &store,
                        source,
                        forced_page,
                        origin,
                        load_path,
                        resume_by_file_identity,
                    )),
                    Err(error) => Err(LoaderFailure::Source(error)),
                };
                let seeded_page = result.as_ref().ok().and_then(|prepared| {
                    let page_index = selected_open_page(
                        prepared.source.as_ref(),
                        None,
                        prepared.forced_page,
                        prepared.speculative_reading_position.as_ref(),
                        None,
                    );
                    let started = Instant::now();
                    let seeded = prepare_seeded_first_page(
                        prepared.source.as_ref(),
                        page_index,
                        target_long_edge,
                        decode,
                        false,
                        None,
                    );
                    perf::record_startup_seed_prepare(
                        started,
                        origin.perf_label(),
                        page_index,
                        target_long_edge,
                        seeded.is_some(),
                    );
                    seeded
                });
                (result, seeded_page)
            });
            let _ = event_tx.send(event);
        })
        .ok()?;

    Some(StartupOpen {
        loader_rx,
        generation,
        origin,
        started_at,
    })
}

/// Runs `open` and wraps what it found. No `BackgroundJob` exists yet at
/// startup to report a panic in a parser or decoder, and without any event the
/// window would stay on "Opening", so a panic counts as a failed open here.
fn startup_loader_event(
    path: PathBuf,
    generation: u64,
    origin: OpenOrigin,
    open: impl FnOnce(
        &Path,
    ) -> (
        Result<PreparedSourceOpen, LoaderFailure>,
        Option<SeededPreparedPage>,
    ),
) -> LoaderEvent {
    let (result, seeded_page) = catch_unwind(AssertUnwindSafe(|| open(&path)))
        .unwrap_or_else(|_| (Err(LoaderFailure::Job(BackgroundJobError::Stopped)), None));
    LoaderEvent {
        generation,
        path,
        origin,
        initial_direction: NavigationDirection::Forward,
        view_fallback: None,
        explicit_page: None,
        failure_action: OpenFailureAction::KeepCurrent,
        result,
        seeded_page,
        seeded_followup_page: None,
        discovery_attempt: 1,
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn open_path(&mut self, path: PathBuf) {
        self.clear_pending_sibling_book_turns();
        self.open_path_with_initial_direction(path, NavigationDirection::Forward);
    }

    pub(in crate::app) fn open_path_with_initial_direction(
        &mut self,
        path: PathBuf,
        initial_direction: NavigationDirection,
    ) {
        self.pending_bookmark_jump = None;
        self.clear_adjacent_seed_cache();
        self.open_path_inner(
            path,
            initial_direction,
            None,
            None,
            OpenFailureAction::KeepCurrent,
        );
    }

    pub(in crate::app) fn open_path_for_bookmark(
        &mut self,
        path: PathBuf,
        book_id: String,
        page: usize,
        page_name: Option<String>,
    ) {
        self.clear_pending_sibling_book_turns();
        self.pending_bookmark_jump = Some(PendingBookmarkJump {
            book_id,
            path: path.clone(),
            page,
            page_name,
        });
        self.clear_adjacent_seed_cache();
        self.open_path_inner(
            path,
            NavigationDirection::Forward,
            None,
            None,
            OpenFailureAction::KeepCurrent,
        );
    }

    pub(in crate::app) fn open_path_with_explicit_page(
        &mut self,
        path: PathBuf,
        initial_direction: NavigationDirection,
        explicit_page: Option<usize>,
        view_fallback: Option<OpenViewFallback>,
    ) {
        self.pending_bookmark_jump = None;
        self.clear_adjacent_seed_cache();
        self.open_path_inner(
            path,
            initial_direction,
            view_fallback,
            explicit_page,
            OpenFailureAction::KeepCurrent,
        );
    }

    pub(in crate::app) fn open_path_after_successful_delete(
        &mut self,
        path: PathBuf,
        initial_direction: NavigationDirection,
        explicit_page: Option<usize>,
        view_fallback: Option<OpenViewFallback>,
    ) {
        self.pending_bookmark_jump = None;
        self.clear_adjacent_seed_cache();
        self.open_path_inner(
            path,
            initial_direction,
            view_fallback,
            explicit_page,
            OpenFailureAction::ClearCurrent,
        );
    }

    pub(in crate::app) fn open_path_inner(
        &mut self,
        path: PathBuf,
        initial_direction: NavigationDirection,
        view_fallback: Option<OpenViewFallback>,
        explicit_page: Option<usize>,
        failure_action: OpenFailureAction,
    ) {
        let _stall_scope =
            crate::core::stall_trace::scope(crate::core::stall_trace::Stage::OpenPath);
        self.start_source_task(
            path,
            initial_direction,
            view_fallback,
            explicit_page,
            failure_action,
            None,
        );
    }

    pub(in crate::app) fn drain_loader_events(&mut self) {
        while let Ok(event) = self.loader_rx.try_recv() {
            self.handle_loader_event(event);
        }
        loop {
            let Some(outcome) = self.retry_loader.poll_detailed() else {
                break;
            };
            self.handle_loader_job_outcome(outcome);
        }
        loop {
            let Some(outcome) = self.seeded_loader.poll_detailed() else {
                break;
            };
            self.handle_loader_job_outcome(outcome);
        }
    }

    fn handle_loader_event(&mut self, event: LoaderEvent) {
        if event.generation != self.loader_generation {
            return;
        }
        self.loader_pending = false;
        match event.result {
            Ok(prepared) => {
                self.finish_prepared_source_open(
                    prepared,
                    PreparedSourceContext {
                        path: event.path,
                        origin: event.origin,
                        initial_direction: event.initial_direction,
                        view_fallback: event.view_fallback,
                        explicit_page: event.explicit_page,
                        failure_action: event.failure_action,
                        seeded_page: event.seeded_page,
                        seeded_followup_page: event.seeded_followup_page,
                        discovery_attempt: event.discovery_attempt,
                    },
                );
            }
            Err(failure) => {
                let i18n = self.i18n();
                let message = i18n.with_vars(
                    "status.open_failed",
                    &[
                        ("path", event.path.display().to_string()),
                        ("error", failure.text(i18n)),
                    ],
                );
                self.finish_book_state_open_failure(&event.path, message, event.failure_action);
            }
        }
    }

    fn handle_loader_job_outcome(&mut self, outcome: LoaderJobOutcome) {
        match outcome {
            LoaderJobOutcome::Event(event) => self.handle_loader_event(*event),
            LoaderJobOutcome::Failed {
                generation,
                path,
                failure_action,
                error,
            } => {
                if generation != self.loader_generation {
                    return;
                }
                self.loader_pending = false;
                let message = self.i18n().with_vars(
                    "status.open_failed",
                    &[
                        ("path", path.display().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                self.finish_book_state_open_failure(&path, message, failure_action);
            }
        }
    }

    pub(in crate::app) fn handle_open_failure(
        &mut self,
        message: String,
        failure_action: OpenFailureAction,
    ) {
        // The message names the file, so only the outcome is logged.
        super::navigation::sibling_turn_log(|| format!("open failure action={failure_action:?}"));
        self.open_notice = None;
        match failure_action {
            OpenFailureAction::KeepCurrent => {
                self.refresh_worker_prefetch();
                self.notify(message.clone());
            }
            OpenFailureAction::ClearCurrent => self.clear_local_book_state(message.clone()),
        }
        if self.session.source.is_none() {
            self.open_failure = Some(message);
        }
    }

    fn finish_book_state_open_failure(
        &mut self,
        path: &Path,
        message: String,
        failure_action: OpenFailureAction,
    ) {
        if self
            .pending_bookmark_jump
            .as_ref()
            .is_some_and(|pending| pending.path == path)
        {
            self.pending_bookmark_jump = None;
        }
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        {
            self.open_to_first_visible_trace = None;
        }
        self.sibling_book_visual_pending = false;
        self.clear_pending_sibling_book_turns();
        self.handle_open_failure(message, failure_action);
    }

    // established call surface; a params struct would be pure boilerplate
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn install_source(
        &mut self,
        source: SharedSource,
        forced_page: Option<usize>,
        prepared_book_state: PreparedBookState,
        origin: OpenOrigin,
        opened_path: PathBuf,
        seeded_page: Option<SeededPreparedPage>,
        initial_direction: NavigationDirection,
        view_fallback: Option<OpenViewFallback>,
        explicit_page: Option<usize>,
    ) {
        // Persist any dirty reading position (such as intra-page strip scroll)
        // for the outgoing book before view_mode/fit_mode switch to the new one.
        self.flush_deferred_state_save();
        let book_id = source.book_id().to_owned();
        let page_count = source.page_count();
        let bookmark_path =
            bookmark_path_for_open(origin, &opened_path, source.as_ref()).to_path_buf();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        perf::arm_open_to_first_visible(&mut self.open_to_first_visible_trace, &book_id);
        let reading_position = prepared_book_state.reading_position.clone();
        if prepared_book_state.adoption == BookRecordAdoption::Adopted {
            self.bookmark_rows.clear();
            self.forget_removed_bookmark_thumbnails();
        }
        if prepared_book_state.has_page_bookmarks && rebase_archive_page_bookmarks_on_open(origin) {
            match self
                .store
                .rebase_moved_archive_page_bookmarks(&book_id, &bookmark_path)
            {
                Ok(PageBookmarkPathRebase::Rebased(_)) => {
                    self.bookmark_rows.clear();
                    self.forget_removed_bookmark_thumbnails();
                }
                Ok(
                    PageBookmarkPathRebase::NotNeeded
                    | PageBookmarkPathRebase::Ambiguous
                    | PageBookmarkPathRebase::Conflict,
                ) => {}
                Err(error) => self.notify_state_save_failed(&error),
            }
        }
        // Manual page bookmarks are independent of automatic resume. Re-resolve
        // only their page indices from their remembered names after adoption
        // (and, for an archive, after a moved-path rebase). A name the opened
        // contents no longer have keeps its bookmark unchanged; the list marks
        // it missing. Skip locking on books that have no bookmarks according
        // to the fresh open transaction.
        self.missing_bookmark_pages
            .forget_found(&bookmark_path.to_string_lossy(), source.as_ref());
        if prepared_book_state.has_page_bookmarks && remap_page_bookmarks_on_open(origin) {
            match self
                .store
                .remap_page_bookmarks(&book_id, &bookmark_path, |page_name| {
                    page_index_for_name(source.as_ref(), page_name)
                }) {
                Ok(true) => {
                    self.bookmark_rows.clear();
                    self.forget_removed_bookmark_thumbnails();
                }
                Ok(false) => {}
                Err(error) => self.notify_state_save_failed(&error),
            }
        }
        let resolved_view = resolve_open_view(
            reading_position.as_ref(),
            view_fallback,
            self.settings.remember_zoom_per_book,
        );
        // Opened directly and new to the app: the view mode stays, so the
        // direction that belongs to it does too.
        let unrecorded = reading_position.is_none() && view_fallback.is_none();
        if !unrecorded {
            self.reading_direction = resolved_view.reading_direction;
        }
        match resolved_view.view_mode {
            // A persisted/inherited mode enters via the open-path helper (fit
            // forcing without the worker/persist side effects of set_view_mode).
            Some(mode) => self.enter_view_mode_on_open(mode),
            // Legacy record with no token: keep today's session-mode behavior,
            // only re-aligning its direction to the resolved one.
            None => {
                self.view_mode = self
                    .view_mode
                    .with_reading_direction(self.reading_direction);
            }
        }
        // The strip honours a persisted fit: it drives the centered column's
        // width via `strip_column_width`.
        self.fit_mode = open_fit_mode(&resolved_view, self.view_mode, unrecorded);

        let pending_page = self
            .pending_bookmark_jump
            .as_ref()
            .and_then(|pending| pending_bookmark_page(source.as_ref(), pending));
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        let forced_page = forced_page.or_else(perf::forced_start_page_index);
        let current_page = selected_open_page(
            source.as_ref(),
            explicit_page,
            forced_page,
            reading_position.as_ref(),
            pending_page,
        );
        // Seed the strip anchor so the first painted frame lands at the saved
        // scroll instead of snapping to the top of the start page. The saved
        // offset belongs to the record's own page: when a bookmark, an explicit
        // page, or a forced page overrides the resume position, it would drop the
        // reader deep inside the page they asked for, so those anchor at the top
        // exactly like `strip_jump_to_page` does for an already-open book.
        let strip_anchor = if self.view_mode == ViewMode::VerticalStrip {
            let resumed_page =
                selected_open_page(source.as_ref(), None, None, reading_position.as_ref(), None);
            let offset_frac = if current_page == resumed_page {
                resolved_view.strip_offset_frac.unwrap_or(0.0)
            } else {
                0.0
            };
            source.page_id(current_page).map(|page_id| StripAnchor {
                page_id,
                offset_frac,
            })
        } else {
            None
        };
        let clear_pending_bookmark_jump = pending_page.is_some()
            || self
                .pending_bookmark_jump
                .as_ref()
                .is_some_and(|pending| pending.path == opened_path);
        if clear_pending_bookmark_jump {
            if let Some(pending) = self.pending_bookmark_jump.take() {
                // A single image's bookmark can be stored under another path
                // than the one opened for it.
                self.missing_bookmark_pages
                    .forget_found(&pending.path.to_string_lossy(), source.as_ref());
            }
        }
        // Everything the previous book cached, prompted or had pending goes
        // with its session; the new one starts from what was resolved above.
        // A book that takes over the strip also takes over what the strip's own
        // fit displaced, or leaving the strip would keep that fit. A record
        // saved in the strip holds the strip's fit and not the displaced one,
        // so its pages go back to the default; a record without a view mode
        // still holds the fit of its pages.
        let paged_fit = if self.view_mode != ViewMode::VerticalStrip {
            None
        } else if reading_position.is_some() {
            resolved_view.view_mode.map(|_| FitMode::default())
        } else {
            self.session
                .paged_fit_mode_before_strip
                .or(unrecorded.then_some(resolved_view.fit_mode))
        };
        self.replace_session(Some(OpenedBook {
            position_unknown: prepared_book_state.record_unavailable,
            source: source.clone(),
            origin,
            opened_path,
            current_page,
            manual_zoom: resolved_view.manual_zoom,
            smart_spread_phase: resolved_view.smart_spread_phase,
            last_nav_direction: initial_direction,
            target_long_edge: seeded_page
                .as_ref()
                .map_or(PREVIEW_TARGET_LONG_EDGE, |seed| seed.key.target_long_edge),
            strip_anchor,
        }));
        self.session.paged_fit_mode_before_strip = paged_fit;
        self.sibling_book_visual_pending = true;
        self.sibling_book_wgpu_present_wait = None;
        self.sibling_book_visual_hold_until = None;
        // Only when the book opens in the strip; otherwise on entering it.
        self.kick_strip_dim_scan();
        self.insert_seeded_page_if_current(seeded_page);
        self.worker.load_book(
            source.clone(),
            self.worker_center_page(),
            self.session.last_nav_direction,
            self.session.target_long_edge,
            self.visible_page_count(),
            self.worker_options(),
        );
        self.set_status(self.i18n().with_vars(
            "status.opened",
            &[
                ("title", source.title().to_owned()),
                ("page", (self.session.current_page + 1).to_string()),
                ("count", page_count.to_string()),
            ],
        ));
        if let Some(notice) = self.open_notice.take() {
            self.notify(notice);
        }
        self.persist_reading_position();
        // No title or path: this log may be pasted into a bug report.
        super::navigation::sibling_turn_log(|| {
            format!(
                "installed book pages={} pending={:?} queued={}",
                source.page_count(),
                self.pending_sibling_book_turn,
                self.queued_sibling_book_turns.len(),
            )
        });
        if self.pending_sibling_book_turn.is_none() && self.queued_sibling_book_turns.is_empty() {
            self.request_adjacent_seed_prefetch();
        }
    }

    /// Apply a persisted/inherited view mode while opening a book. Unlike
    /// `set_view_mode`, it performs no worker or persist side effects — the open
    /// path loads the book and persists at its end. Strip fit forcing and anchor
    /// seeding happen at the call site, after the final mode is known.
    fn enter_view_mode_on_open(&mut self, mode: ViewMode) {
        self.view_mode = mode;
        if let Some(direction) = mode.reading_direction() {
            self.reading_direction = direction;
        }
    }

    pub(in crate::app) fn open_view_fallback(&self) -> OpenViewFallback {
        OpenViewFallback {
            reading_direction: self.reading_direction,
            fit_mode: self.fit_mode,
            manual_zoom: self.session.manual_zoom,
            view_mode: self.view_mode,
        }
    }

    pub(in crate::app) fn seed_target_view_for_open(
        &self,
        view_fallback: Option<OpenViewFallback>,
    ) -> Option<SeedTargetView> {
        let viewport = self.last_viewer_size_points?;
        let page_viewport = if self.view_mode.step() <= 1 {
            viewport
        } else {
            Vec2::new((viewport.x - SPREAD_GAP_POINTS).max(1.0) * 0.5, viewport.y)
        };
        let fallback = view_fallback.unwrap_or_else(|| self.open_view_fallback());
        Some(SeedTargetView {
            fit_mode: fallback.fit_mode,
            manual_zoom: fallback.manual_zoom,
            page_viewport,
            pixels_per_point: self.egui_ctx.pixels_per_point(),
        })
    }
}

pub(in crate::app) fn bookmark_path_for_open<'a>(
    origin: OpenOrigin,
    opened_path: &'a Path,
    source: &'a dyn BookSource,
) -> &'a Path {
    if origin == OpenOrigin::SingleImage {
        opened_path
    } else {
        source.source_path()
    }
}

pub(in crate::app) fn open_origin_for_source_kind(kind: SourceKind) -> Option<OpenOrigin> {
    match kind {
        SourceKind::Folder => Some(OpenOrigin::Folder),
        SourceKind::ZipCbz => Some(OpenOrigin::ZipCbz),
        SourceKind::SingleImage => Some(OpenOrigin::SingleImage),
        SourceKind::PluginFile => Some(OpenOrigin::PluginFile),
        SourceKind::PluginRemote => Some(OpenOrigin::PluginRemote),
        SourceKind::Unsupported | SourceKind::UnsupportedRar => None,
    }
}

fn rebase_archive_page_bookmarks_on_open(origin: OpenOrigin) -> bool {
    origin == OpenOrigin::ZipCbz
}

fn remap_page_bookmarks_on_open(origin: OpenOrigin) -> bool {
    matches!(origin, OpenOrigin::Folder | OpenOrigin::ZipCbz)
}

fn followup_seed_matches_installed_page(
    first_seed_index: Option<usize>,
    installed_page: usize,
) -> bool {
    first_seed_index == Some(installed_page)
}

fn startup_seed_target_long_edge(placement: &WindowPlacement) -> u32 {
    let stored_edge = placement
        .inner_size
        .map(|[width, height]| width.max(height).ceil().max(1.0) as u32)
        .unwrap_or(DEFAULT_TARGET_LONG_EDGE);
    let estimated_edge = if placement.maximized {
        stored_edge.max(2304)
    } else {
        stored_edge.max(DEFAULT_TARGET_LONG_EDGE)
    };
    let quantized = estimated_edge.div_ceil(256) * 256;
    clamp_navigation_target_long_edge(quantized)
}

fn open_seed_target_long_edge(current_target_long_edge: u32) -> u32 {
    clamp_navigation_target_long_edge(current_target_long_edge)
}

fn startup_decode_options(settings: &AppSettings) -> DecodeOptions {
    super::worker_events::decode_options_from_settings(settings, false)
}

pub(in crate::app) fn reading_position_for_open(
    store: &StateStore,
    source: &dyn BookSource,
    origin: OpenOrigin,
    opened_path: &Path,
    resume_by_file_identity: bool,
) -> Option<crate::core::state::ReadingPosition> {
    let bookmark_path = bookmark_path_for_open(origin, opened_path, source);
    store.reading_position(source.book_id(), bookmark_path, resume_by_file_identity)
}

pub(in crate::app) fn selected_open_page(
    source: &dyn BookSource,
    explicit_page: Option<usize>,
    forced_page: Option<usize>,
    reading_position: Option<&crate::core::state::ReadingPosition>,
    pending_page: Option<usize>,
) -> usize {
    let page_count = source.page_count();
    if page_count == 0 {
        return 0;
    }
    let bookmarked_page = reading_position.and_then(|position| {
        position
            .last_page_name
            .as_deref()
            .and_then(|page_name| page_index_for_name(source, page_name))
            .or(Some(position.last_page))
    });
    explicit_page
        .or(pending_page)
        .or(forced_page)
        .or(bookmarked_page)
        .unwrap_or_default()
        .min(page_count.saturating_sub(1))
}

pub(in crate::app) fn page_index_for_name(
    source: &dyn BookSource,
    page_name: &str,
) -> Option<usize> {
    (0..source.page_count()).find(|index| source.page_name(*index) == Some(page_name))
}

/// Resolve an explicit manual-bookmark jump independently from automatic
/// resume. A named bookmark goes to its own page, even in an edited archive
/// with a new content id, and nowhere when that page is gone: its stored
/// index then belongs to another page (the open thread reports the missing
/// page before installing; see `bookmark_page_missing_on_open`). A legacy
/// numeric-only bookmark is accepted only while the book id still matches.
fn pending_bookmark_page(source: &dyn BookSource, pending: &PendingBookmarkJump) -> Option<usize> {
    match pending.page_name.as_deref() {
        Some(page_name) => page_index_for_name(source, page_name),
        None => (pending.book_id == source.book_id()).then_some(pending.page),
    }
}

/// The page name of a bookmark jump to `path` whose page is not in `source`.
fn bookmark_page_missing_on_open<'a>(
    source: &dyn BookSource,
    pending: Option<&'a PendingBookmarkJump>,
    path: &Path,
) -> Option<&'a str> {
    let pending = pending.filter(|pending| pending.path == path)?;
    let page_name = pending.page_name.as_deref()?;
    page_index_for_name(source, page_name)
        .is_none()
        .then_some(page_name)
}

fn resolve_open_view(
    reading_position: Option<&ReadingPosition>,
    view_fallback: Option<OpenViewFallback>,
    remember_zoom_per_book: bool,
) -> ResolvedOpenView {
    match reading_position {
        Some(position) => ResolvedOpenView {
            reading_direction: position.reading_direction,
            // The zoom of a manual view is what the setting forgets. Restoring
            // only the mode would open the book at 100 %, whatever was set.
            fit_mode: match position.fit_mode {
                FitMode::Manual if !remember_zoom_per_book => FitMode::default(),
                fit_mode => fit_mode,
            },
            smart_spread_phase: position.smart_spread_phase.min(1),
            manual_zoom: if remember_zoom_per_book {
                position.manual_zoom.unwrap_or(1.0)
            } else {
                1.0
            },
            view_mode: position.view_mode.as_deref().and_then(ViewMode::from_token),
            strip_offset_frac: position.strip_offset_frac,
        },
        None => view_fallback.map_or_else(
            || ResolvedOpenView {
                reading_direction: ReadingDirection::default(),
                fit_mode: FitMode::default(),
                manual_zoom: 1.0,
                smart_spread_phase: 0,
                view_mode: None,
                strip_offset_frac: None,
            },
            |fallback| ResolvedOpenView {
                reading_direction: fallback.reading_direction,
                fit_mode: fallback.fit_mode,
                manual_zoom: fallback.manual_zoom,
                // A sibling book starts on the default grid: the phase describes
                // one book's own cover structure, not the series'.
                smart_spread_phase: 0,
                // A sibling book without its own record inherits the current
                // mode explicitly (matches the implicit session-field behavior).
                view_mode: Some(fallback.view_mode),
                strip_offset_frac: None,
            },
        ),
    }
}

/// The fit a book opens with in `mode`. One with neither a record nor an
/// inherited view (`unrecorded`) that opens into a running strip gets the fit
/// width every strip starts with: the default fit page would squeeze a
/// webtoon's column to a sliver.
fn open_fit_mode(view: &ResolvedOpenView, mode: ViewMode, unrecorded: bool) -> FitMode {
    if unrecorded && mode == ViewMode::VerticalStrip {
        FitMode::FitWidth
    } else {
        view.fit_mode
    }
}

#[cfg(test)]
mod tests;
