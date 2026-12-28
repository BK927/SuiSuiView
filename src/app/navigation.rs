#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use super::perf;
use super::{
    transition_screen_sign, worker_center_page_for_mode, EdgePrompt, OpenOrigin, PageTurnKind,
    SuiSuiViewApp, Transition, ViewMode,
};
use crate::core::effects::ViewEffects;
use crate::core::state::{EdgePageAction, FitMode, PageTransitionStyle, ReadingDirection};
use crate::core::worker::{DecodeOptions, NavigationDirection};
use egui::{self, Vec2};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_QUEUED_PAGE_TURNS: usize = 1;
pub(in crate::app) const MAX_QUEUED_WORKER_VISIBLE_PAGES: usize = 25;
mod sibling_turns;

/// A zoom gesture is treated as "in motion" for this long after the last
/// interactive `manual_zoom` change. While in motion, the WGSL downscaler is
/// routed through the cheap cached hardware-mipmap path (trilinear sample);
/// once it settles, the exact quality downscale is rendered once more.
const ZOOM_SETTLE_MS: u64 = 200;

/// Interactive manual-zoom bounds. The maximum pairs with the pixel-grid
/// inspection use case (16x shows a 64px-wide detail across ~1000px); the
/// display scale cap in `scale_for` keeps DPI headroom above this.
const MIN_MANUAL_ZOOM: f32 = 0.1;
const MAX_MANUAL_ZOOM: f32 = 16.0;

/// `SUISUIVIEW_SIBLING_TURN_LOG=1` traces the sibling-book reservation
/// lifecycle (reserve / take / clear / open outcome) to stderr with
/// millisecond timestamps. Read once via `OnceLock` so the hot path pays
/// nothing when unset. Field diagnostic for intermittently swallowed
/// next/previous-book presses.
fn sibling_turn_log_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("SUISUIVIEW_SIBLING_TURN_LOG").is_some())
}

pub(in crate::app) fn sibling_turn_log(message: impl FnOnce() -> String) {
    if !sibling_turn_log_enabled() {
        return;
    }
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let elapsed = START.get_or_init(Instant::now).elapsed();
    eprintln!(
        "[sibling-turn +{:>8.1}ms] {}",
        elapsed.as_secs_f64() * 1000.0,
        message()
    );
}

impl SuiSuiViewApp {
    pub(in crate::app) fn next_page(&mut self) {
        self.turn_page(NavigationDirection::Forward);
    }

    pub(in crate::app) fn previous_page(&mut self) {
        self.turn_page(NavigationDirection::Backward);
    }

    fn turn_page(&mut self, direction: NavigationDirection) {
        if self.take_back_pending_page_turn(direction) {
            return;
        }
        if let Some(target) = self.page_turn_target(direction) {
            self.navigate_to_page_turn_target(target, direction, Self::set_page);
        } else {
            self.handle_edge_page(direction);
        }
    }

    /// Resolve `target` past any vanished folder pages, then navigate. When a
    /// missing file was skipped (or ran off the edge), the open folder snapshot
    /// is stale, so kick off an off-thread rebuild. `go` makes the move.
    fn navigate_to_page_turn_target(
        &mut self,
        target: usize,
        direction: NavigationDirection,
        go: fn(&mut Self, usize, NavigationDirection),
    ) {
        match self.skip_missing_page_target(target, direction) {
            MissingPageProbe::Found(resolved) => {
                if resolved != target {
                    self.request_folder_refresh();
                }
                go(self, resolved, direction);
            }
            MissingPageProbe::Edge => {
                self.request_folder_refresh();
                self.handle_edge_page(direction);
            }
            // The page stays; the refreshed snapshot says where pages are.
            MissingPageProbe::Unresolved => self.request_folder_refresh(),
        }
    }

    fn page_turn_target(&self, direction: NavigationDirection) -> Option<usize> {
        self.page_turn_target_from(self.session.current_page, direction)
    }

    pub(in crate::app) fn page_turn_target_from(
        &self,
        page: usize,
        direction: NavigationDirection,
    ) -> Option<usize> {
        let source = self.session.source.as_ref()?;
        let max_page = source.page_count().saturating_sub(1);
        let page = page.min(max_page);
        match direction {
            NavigationDirection::Forward if self.view_mode.is_smart() => {
                let indices = self.spread_indices_for_unordered(page);
                let last = indices.last().copied().unwrap_or(page);
                (last < max_page).then(|| last.saturating_add(1).min(max_page))
            }
            NavigationDirection::Forward => {
                plain_forward_step(page, self.view_mode.step(), max_page)
            }
            NavigationDirection::Backward if self.view_mode.is_smart() => {
                let indices = self.spread_indices_for_unordered(page);
                let first = indices.first().copied().unwrap_or(page);
                (first > 0).then(|| first.saturating_sub(1))
            }
            NavigationDirection::Backward => {
                (page > 0).then(|| page.saturating_sub(self.view_mode.step()))
            }
        }
    }

    /// "Force one-page move": step by exactly one page and, in Smart two-page
    /// mode, re-phase the pairing grid so the page stepped onto becomes the left
    /// page of the spread.
    ///
    /// Smart mode pairs from a fixed grid, so moving `current_page` alone left
    /// the same two pages on screen and the command read as a no-op — there was
    /// no way to re-phase a book whose single cover shifts every later spread.
    /// The other modes have no grid to fight, so they just move.
    pub(in crate::app) fn force_move_pages(&mut self, delta: isize) {
        let direction = direction_of(delta);
        if self.view_mode.is_smart() {
            // Before the phase changes: taking a turn back moves nothing.
            if self.take_back_pending_page_turn(direction) {
                return;
            }
            // The phase belongs to one turn at a time. Changed again before that
            // turn is on screen, it would pair the pages still shown anew, and
            // the queued turn would move by a whole spread.
            if self.session.pending_page_turn.is_some() || self.session.page_turn_paint_hold {
                return;
            }
            let Some(source) = self.session.source.as_ref() else {
                return;
            };
            let max_page = source.page_count().saturating_sub(1);
            match forced_smart_move(self.session.current_page, delta, max_page) {
                ForcedSmartMove::Edge(direction) => {
                    self.handle_edge_page(direction);
                    return;
                }
                ForcedSmartMove::Stay => return,
                ForcedSmartMove::Step(target) => {
                    // The pages on screen keep their pairs until the turn is
                    // made; it also saves the new phase.
                    let before = self.session.smart_spread_phase;
                    self.session.smart_spread_phase = (target % 2) as u8;
                    self.session.phase_on_screen = Some(before);
                    self.move_pages(delta);
                    if self.session.pending_page_turn.is_none() {
                        // A turn already made has cleared it; one that could
                        // not be made leaves the pairs alone.
                        self.restore_phase_on_screen();
                    }
                    return;
                }
            }
        }
        self.move_pages(delta);
    }

    pub(in crate::app) fn move_pages(&mut self, delta: isize) {
        let direction = direction_of(delta);
        let mut start = self.session.current_page;
        // A single step queues behind the turn being decoded. A longer move
        // replaces it and counts on from where it leads: queued, it would
        // lose its distance, and a held +10 key would crawl page by page.
        let go: fn(&mut Self, usize, NavigationDirection) = if delta.unsigned_abs() == 1 {
            if self.take_back_pending_page_turn(direction) {
                return;
            }
            Self::set_page
        } else {
            match self.session.pending_page_turn {
                Some(pending) if pending.direction == direction => start = pending.target,
                // A longer move the other way starts from the page on screen.
                Some(_) => self.clear_pending_page_turns(),
                None => {}
            }
            |app, target, direction| {
                app.jump_to_page_as(target, direction, PageTurnKind::Relative);
            }
        };
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        let max_page = source.page_count().saturating_sub(1);
        let target = if delta.is_negative() {
            start.saturating_sub(delta.unsigned_abs())
        } else if delta <= 1 {
            start.saturating_add(delta as usize).min(max_page)
        } else if self.spread_indices_for_unordered(start).contains(&max_page) {
            // The last page is in this spread, also as its second page.
            start
        } else {
            start
                .saturating_add(delta as usize)
                .min(self.last_page_target_from(start).unwrap_or(max_page))
        };
        if target == start && delta != 0 {
            // Not while a move to that last (or first) page is still decoding:
            // the reader has not seen it yet.
            if start == self.session.current_page {
                self.handle_edge_page(direction);
            }
            return;
        }
        self.navigate_to_page_turn_target(target, direction, go);
    }

    /// Folder pages can vanish underneath the open snapshot (external delete),
    /// including those of a single image, which opens as a book of its folder's
    /// images. For user-driven turns, slide over a few missing files in the
    /// same direction — this is the responsive half of the vanish handling:
    /// the caller (`navigate_to_page_turn_target`) also requests an off-thread
    /// snapshot refresh (`request_folder_refresh`) that converges the page list,
    /// count, and position by page identity. The checks run on the UI thread,
    /// so when the book's folder itself is gone (an unplugged drive, a lost
    /// share) or more than `MISSING_PAGE_PROBE_LIMIT` pages in a row are, the
    /// probe gives up and leaves it to the refresh. Other origins return the
    /// target unchanged (archive and plugin pages cannot individually vanish).
    fn skip_missing_page_target(
        &self,
        target: usize,
        direction: NavigationDirection,
    ) -> MissingPageProbe {
        if !super::refresh::book_tracks_folder_files(self.session.open_origin) {
            return MissingPageProbe::Found(target);
        }
        let Some(source) = self.session.source.as_ref() else {
            return MissingPageProbe::Edge;
        };
        let page_count = source.page_count();
        // `target` was already placed by the view mode's spread step; if that
        // file vanished, probe one page at a time so a 2-page step cannot jump
        // past a surviving page beside it (`target + 1` going forward,
        // `target - 1` going backward; e.g., the final page).
        skip_missing_target(
            target,
            direction,
            |i| source.page_file_path(i).is_some_and(|p| p.exists()),
            || source.source_path().is_dir(),
            |page, dir| single_page_step(page, dir, page_count),
            MISSING_PAGE_PROBE_LIMIT,
        )
    }

    pub(in crate::app) fn handle_edge_page(&mut self, direction: NavigationDirection) {
        match self.edge_page_action_for_current_book() {
            EdgePageAction::Stop => {}
            EdgePageAction::Ask => {
                self.open_edge_prompt(direction);
            }
            EdgePageAction::Wrap => {
                self.wrap_edge_page(direction);
            }
            EdgePageAction::NextBook => {
                // The finished book stays on screen while the next one opens,
                // so the rest of a wheel flick or a held key hits this edge
                // again. Each hit used to reserve one more book, and the
                // reader ended up several books further on.
                if self.should_queue_sibling_book_turn() {
                    return;
                }
                match direction {
                    NavigationDirection::Forward => self.open_sibling_book(1),
                    NavigationDirection::Backward => self.open_sibling_book(-1),
                }
            }
        }
    }

    pub(in crate::app) fn open_edge_prompt(&mut self, direction: NavigationDirection) {
        if self.session.source.is_none() {
            return;
        }
        let pass = self.egui_ctx.cumulative_pass_nr();
        if !should_open_edge_prompt(self.session.edge_prompt, direction) {
            if let Some(prompt) = self.session.edge_prompt.as_mut() {
                prompt.turn_again(Instant::now(), pass);
            }
            return;
        }
        self.session.edge_prompt = Some(EdgePrompt::new(direction, pass));
    }

    pub(in crate::app) fn edge_page_action_for_current_book(&self) -> EdgePageAction {
        match self.session.open_origin {
            Some(OpenOrigin::ZipCbz | OpenOrigin::PluginFile | OpenOrigin::PluginRemote) => {
                self.settings.archive_edge_page_action
            }
            Some(OpenOrigin::Folder | OpenOrigin::SingleImage) => {
                self.settings.image_edge_page_action
            }
            None => self.settings.edge_page_action,
        }
    }

    /// Where "the end of the book" is: the last page, or in plain two-page
    /// mode the page that starts the last pair. Those pairs have no fixed
    /// grid (each turn moves two pages from where the reader is), so landing
    /// on the last page itself could show it alone and shift every pair on the
    /// way back by one, splitting drawn spreads.
    pub(in crate::app) fn last_page_target(&self) -> Option<usize> {
        self.last_page_target_from(self.session.current_page)
    }

    fn last_page_target_from(&self, page: usize) -> Option<usize> {
        let last = self.session.source.as_ref()?.page_count().checked_sub(1)?;
        if self.view_mode.step() != 2 || self.view_mode.is_smart() {
            return Some(last);
        }
        Some(last - last.saturating_sub(page) % 2)
    }

    pub(in crate::app) fn wrap_edge_page(&mut self, direction: NavigationDirection) {
        let target = match direction {
            NavigationDirection::Forward => 0,
            NavigationDirection::Backward => match self.last_page_target() {
                Some(target) => target,
                None => return,
            },
        };
        // Still a turn: the reader pressed next or previous.
        self.jump_to_page_as(target, direction, PageTurnKind::Relative);
    }

    pub(in crate::app) fn random_page(&mut self, direction: NavigationDirection) {
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        let page_count = source.page_count();
        if page_count <= 1 {
            return;
        }
        let offset = random_offset(page_count - 1);
        let target = match direction {
            NavigationDirection::Forward => (self.session.current_page + offset) % page_count,
            NavigationDirection::Backward => {
                (self.session.current_page + page_count - offset) % page_count
            }
        };
        self.jump_to_page(target, direction);
    }

    /// Explicit absolute page jump (`Home`, `End`, page number box, overview
    /// tile, bookmark jump, wrap/random). Preempts any in-flight or queued
    /// relative turn immediately so the chosen destination is never replaced
    /// with a `+1` step or dropped on key release, while still waiting for
    /// final-quality pixels before committing.
    pub(in crate::app) fn jump_to_page(&mut self, target: usize, direction: NavigationDirection) {
        self.jump_to_page_as(target, direction, PageTurnKind::Jump);
    }

    fn jump_to_page_as(
        &mut self,
        target: usize,
        direction: NavigationDirection,
        kind: PageTurnKind,
    ) {
        if self.view_mode == ViewMode::VerticalStrip {
            self.strip_jump_to_page(target);
            return;
        }
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        let target = target.min(source.page_count().saturating_sub(1));
        let was_pending = self.session.pending_page_turn.is_some();
        self.clear_pending_page_turns();
        self.session.edge_prompt = None;
        if target == self.session.current_page {
            if was_pending {
                self.refresh_worker_prefetch();
            }
            return;
        }
        self.apply_page_turn_target(target, direction, kind);
    }

    pub(in crate::app) fn set_page(&mut self, target: usize, direction: NavigationDirection) {
        // Strip mode has no paged commit path: explicit page selection (bookmark
        // jump, top-bar page field, wrap/random edge actions) re-anchors the strip
        // at the target's top instead of turning a spread.
        if self.view_mode == ViewMode::VerticalStrip {
            self.strip_jump_to_page(target);
            return;
        }
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        let target = target.min(source.page_count().saturating_sub(1));
        if target == self.session.current_page {
            return;
        }
        if self.session.pending_page_turn.is_some() || self.session.page_turn_paint_hold {
            self.queue_page_turn(direction);
            return;
        }
        self.session.edge_prompt = None;
        self.apply_page_turn_target(target, direction, PageTurnKind::Relative);
    }

    fn apply_page_turn_target(
        &mut self,
        target: usize,
        direction: NavigationDirection,
        kind: PageTurnKind,
    ) {
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        let turn_started = Instant::now();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        let cache_state = self
            .page_key_at(target, self.session.target_long_edge)
            .map_or(perf::PageCacheState::Miss, |requested_key| {
                self.page_turn_cache_state(requested_key)
            });
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        perf::record_page_turn_request(cache_state, target, self.session.target_long_edge);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        if cache_state.cached() {
            self.session.page_turn_started_at = None;
            perf::record_page_turn_ready(
                turn_started,
                cache_state,
                target,
                self.session.target_long_edge,
            );
        } else {
            self.session.page_turn_started_at = Some((target, turn_started));
        }
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        self.record_cache_snapshot("page_turn");

        if !self.page_turn_target_ready(target) {
            self.defer_page_turn(target, direction, kind);
            return;
        }

        self.commit_page_turn(target, direction, kind);
    }

    fn defer_page_turn(
        &mut self,
        target: usize,
        direction: NavigationDirection,
        kind: PageTurnKind,
    ) {
        self.session.pending_page_turn = Some(super::PendingPageTurn {
            target,
            direction,
            kind,
        });
        self.session.last_nav_direction = direction;
        self.request_pending_page_turn_work();
    }

    pub(in crate::app) fn commit_pending_page_turn_if_ready(&mut self) {
        let Some(pending) = self.session.pending_page_turn else {
            return;
        };
        if !self.page_turn_target_ready(pending.target) {
            return;
        }
        self.session.pending_page_turn = None;
        self.commit_page_turn(pending.target, pending.direction, pending.kind);
        self.session.page_turn_paint_hold = true;
        self.egui_ctx
            .request_repaint_after(Duration::from_millis(16));
    }

    fn queue_page_turn(&mut self, direction: NavigationDirection) {
        self.session.edge_prompt = None;
        if self.take_back_pending_page_turn(direction) {
            return;
        }

        push_queued_page_turn(&mut self.session.queued_page_turns, direction);
        self.request_pending_page_turn_work();
        self.egui_ctx
            .request_repaint_after(Duration::from_millis(16));
    }

    /// A turn against the one still being decoded takes that one back: first
    /// the turns queued behind it, then the turn itself. Counted from where the
    /// pending turn leads, so Next then Previous ends on the page it started
    /// from. Counting from the page on screen ran the first page's edge action
    /// there (wrapping to the last image) and went one page too far elsewhere.
    /// `false` when no turn the other way is pending.
    fn take_back_pending_page_turn(&mut self, direction: NavigationDirection) -> bool {
        let Some(pending) = self
            .session
            .pending_page_turn
            .filter(|pending| pending.direction != direction)
        else {
            return false;
        };
        match self.session.queued_page_turns.as_mut() {
            Some(queued) if queued.remaining > 1 => queued.remaining -= 1,
            Some(_) => self.session.queued_page_turns = None,
            None => {
                let on_screen = self.spread_indices_for_unordered(self.session.current_page);
                let target = self
                    .page_turn_target_from(pending.target, direction)
                    .filter(|target| !on_screen.contains(target));
                self.clear_pending_page_turns();
                match target {
                    // A jump was pending: one step back from its page.
                    Some(target) => {
                        self.navigate_to_page_turn_target(target, direction, Self::set_page);
                    }
                    None => self.refresh_worker_prefetch(),
                }
            }
        }
        true
    }

    /// The current page is what Delete, the external editor, copying and the
    /// bookmark star act on. A Smart two-page turn backwards lands on the
    /// second page of its spread and a turn forwards on the first, so the same
    /// two pages used to have a different current page depending on the way
    /// taken. After a turn it is always the spread's first page; a jump keeps
    /// the page that was asked for.
    ///
    /// Also called when page sizes arrive, because the pairing needs both.
    pub(in crate::app) fn settle_turned_spread_page(&mut self) {
        if self.session.smart_page_reached_by != PageTurnKind::Relative
            || !self.view_mode.is_smart()
        {
            return;
        }
        let spread = self.spread_indices_for_unordered(self.session.current_page);
        if let Some(first) = spread.first() {
            self.session.current_page = *first;
        }
    }

    pub(in crate::app) fn drive_queued_page_turn_after_paint(&mut self, ctx: &egui::Context) {
        self.session.page_turn_paint_hold = false;
        if self.session.pending_page_turn.is_some() {
            return;
        }
        let Some(mut queued) = self.session.queued_page_turns.take() else {
            return;
        };
        if queued.remaining == 0 {
            return;
        }
        let direction = queued.direction;
        queued.remaining -= 1;

        if let Some(target) = self.page_turn_target(direction) {
            if queued.remaining > 0 {
                self.session.queued_page_turns = Some(queued);
            }
            self.set_page(target, direction);
            if self.session.queued_page_turns.is_some() || self.session.pending_page_turn.is_some()
            {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        } else {
            self.handle_edge_page(direction);
        }
    }

    pub(in crate::app) fn clear_pending_page_turns(&mut self) {
        self.session.pending_page_turn = None;
        self.session.queued_page_turns = None;
        self.session.page_turn_paint_hold = false;
        self.restore_phase_on_screen();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        {
            self.session.page_turn_started_at = None;
        }
    }

    /// A forced turn that is not made takes its new pairing with it.
    fn restore_phase_on_screen(&mut self) {
        if let Some(phase) = self.session.phase_on_screen.take() {
            self.session.smart_spread_phase = phase;
        }
    }

    /// The release of a page-turn key drops the turn its auto-repeat queued, so
    /// letting go ends the run. A turn the reader tapped for stays: the release
    /// of that very tap used to swallow it.
    pub(in crate::app) fn clear_queued_page_turns(&mut self) {
        if self
            .session
            .queued_page_turns
            .is_some_and(|queued| !queued.tapped)
        {
            self.session.queued_page_turns = None;
        }
    }

    /// Re-send only when opening/reservation state changes. Preserve any visible
    /// page turn already waiting for its decode while updating prefetch policy.
    pub(in crate::app) fn refresh_worker_prefetch(&self) {
        if self.session.pending_page_turn.is_some() {
            self.request_pending_page_turn_work();
        } else if self.session.source.is_some() {
            self.worker.set_page(
                self.worker_center_page(),
                self.session.last_nav_direction,
                self.session.target_long_edge,
                self.visible_page_count(),
                self.worker_options(),
            );
        }
    }

    fn request_pending_page_turn_work(&self) {
        let Some(pending) = self.session.pending_page_turn else {
            return;
        };
        self.worker.set_page(
            worker_center_page_for_mode(
                pending.target,
                self.view_mode,
                self.session.smart_spread_phase,
            ),
            pending.direction,
            self.session.target_long_edge,
            self.queued_worker_visible_page_count(),
            self.worker_options(),
        );
    }

    fn queued_worker_visible_page_count(&self) -> usize {
        self.visible_page_count()
            .saturating_add(
                self.session
                    .queued_page_turns
                    .map(|queued| queued.remaining)
                    .unwrap_or(0),
            )
            .clamp(1, MAX_QUEUED_WORKER_VISIBLE_PAGES)
    }

    /// The pages a turn to `target` waits for. A Smart spread counts as one page
    /// until both sizes of its pair are known, so there it is the whole pair,
    /// which is also what the worker is asked for.
    pub(in crate::app) fn page_turn_indices(&self, target: usize) -> Vec<usize> {
        let phase = self.session.smart_spread_phase;
        // A page before the pairing grid starts has no partner.
        if !self.view_mode.is_smart() || target < usize::from(phase.min(1)) {
            return self.spread_indices_for(target);
        }
        let page_count = self
            .session
            .source
            .as_ref()
            .map_or(0, |source| source.page_count());
        let anchor = worker_center_page_for_mode(target, self.view_mode, phase);
        (anchor..page_count.min(anchor + 2)).collect()
    }

    /// Whether the size of a page is known, or never will be.
    fn page_size_settled(&self, index: usize) -> bool {
        self.page_metrics_at(index).is_some()
            || self
                .page_key_at(index, self.session.target_long_edge)
                .is_some_and(|key| {
                    self.session.page_errors.contains_key(&key)
                        || self.final_quality_page_key(key).is_some()
                })
    }

    fn page_turn_target_ready(&self, target: usize) -> bool {
        // Made earlier, the turn would show a page of a Smart pair alone and
        // then move it aside for the other one.
        if !self
            .page_turn_indices(target)
            .into_iter()
            .all(|index| self.page_size_settled(index))
        {
            return false;
        }
        let indices = self.spread_indices_for(target);
        if indices.is_empty() {
            return false;
        }
        indices.iter().all(|index| {
            let Some(key) = self.page_key_at(*index, self.session.target_long_edge) else {
                return false;
            };
            // With corrections on, the decoded page alone is not what will be
            // shown: turning to it early flashed the loading placeholder.
            self.session.page_errors.contains_key(&key)
                || self
                    .final_quality_page_key(key)
                    .is_some_and(|page| self.page_adjustment_settled(page))
        })
    }

    fn commit_page_turn(
        &mut self,
        target: usize,
        direction: NavigationDirection,
        kind: PageTurnKind,
    ) {
        let previous_indices = self.spread_indices_for(self.session.current_page);
        self.session.phase_on_screen = None;
        self.session.current_page = target;
        // Only a turn made in Smart mode: switching to it later keeps the page.
        self.session.smart_page_reached_by = if self.view_mode.is_smart() {
            kind
        } else {
            PageTurnKind::Jump
        };
        self.session.last_nav_direction = direction;
        self.session.pan = Vec2::ZERO;
        // A zoom from now on must not scale from the outgoing page's place.
        self.session.painted_spread = None;
        self.session.zoom_from = None;

        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        if self
            .session
            .page_turn_started_at
            .as_ref()
            .is_some_and(|(page, _started)| *page == target)
        {
            let (_page, started) = self
                .session
                .page_turn_started_at
                .take()
                .expect("checked pending page turn");
            perf::record_page_turn_ready(
                started,
                perf::PageCacheState::Miss,
                target,
                self.session.target_long_edge,
            );
        }

        self.settle_turned_spread_page();

        let transition_style = self.active_page_transition_style();
        if transition_style != PageTransitionStyle::None {
            self.session.transition = Some(Transition {
                from_indices: previous_indices,
                target_long_edge: self.session.target_long_edge,
                started_at: Instant::now(),
                screen_sign: transition_screen_sign(self.reading_direction, direction),
                style: transition_style,
            });
        } else {
            self.session.transition = None;
        }

        self.worker.set_page(
            self.worker_center_page(),
            direction,
            self.session.target_long_edge,
            self.queued_worker_visible_page_count(),
            self.worker_options(),
        );
        self.persist_reading_position_deferred();
    }

    pub(in crate::app) fn active_page_transition_style(&self) -> PageTransitionStyle {
        self.settings.effective_page_transition_style()
    }

    /// Record that `manual_zoom` was just changed by an interactive gesture.
    /// Every user-driven zoom funnels through [`adjust_zoom`] or
    /// [`adjust_zoom_by_delta`], so calling this from both covers keyboard,
    /// wheel/pinch, top-bar buttons, and the context menu. Programmatic resets
    /// (fit-mode changes, book-open restore) deliberately do not call it.
    pub(in crate::app) fn note_zoom_motion(&mut self) {
        self.last_zoom_motion = Some(Instant::now());
    }

    /// Whether a zoom gesture is still in motion (the last interactive change was
    /// within [`ZOOM_SETTLE_MS`]). While true, the render side substitutes the
    /// cached hardware-mipmap downscale for the per-frame quality downscale.
    pub(in crate::app) fn zoom_in_motion(&self) -> bool {
        zoom_motion_active(self.last_zoom_motion, Instant::now())
    }

    /// Remaining time in the current settle window, or `None` once it has
    /// elapsed. The update loop schedules a repaint after this so the quality
    /// re-render fires automatically when the gesture stops without more input.
    pub(in crate::app) fn zoom_settle_repaint_delay(&self) -> Option<Duration> {
        zoom_settle_remaining(self.last_zoom_motion, Instant::now())
    }

    pub(in crate::app) fn adjust_zoom(&mut self, factor: f32) {
        self.note_zoom_motion();
        let previous_decode = self.decode_options();
        let previous_intent = self.current_prepared_target_intent();
        self.clear_pending_page_turns();
        self.keep_place_while_zooming();
        self.begin_manual_zoom();
        self.session.manual_zoom =
            zoom_within_limits(self.session.manual_zoom, self.session.manual_zoom * factor);
        self.schedule_high_target_cleanup_if_leaving_target_intent(previous_intent);
        self.request_page_if_decode_or_target_intent_changed(previous_decode, previous_intent);
        // Wheel and pinch zoom arrive several times per frame; debounce the write.
        self.persist_reading_position_deferred();
    }

    /// Have the next paint, which knows the new size, move the pages so that
    /// the middle of the viewer keeps showing the same detail; the wheel puts
    /// the pointer in its place. Further steps before that paint still start
    /// from what is on screen. The strip holds its place by page instead.
    fn keep_place_while_zooming(&mut self) {
        if self.view_mode == ViewMode::VerticalStrip || self.session.zoom_from.is_some() {
            return;
        }
        self.session.zoom_from = self.session.painted_spread.map(|spread| (spread, None));
    }

    /// Leave a fit mode at the size on screen, so the first zoom step goes
    /// from what the reader sees. It used to start from 100 % (or an older
    /// zoom), and zooming out of a page fitted at 36 % enlarged it to 90 %.
    fn begin_manual_zoom(&mut self) {
        if self.fit_mode == FitMode::Manual {
            return;
        }
        if let Some(zoom) = self.shown_zoom() {
            self.session.manual_zoom = zoom;
        }
        self.fit_mode = FitMode::Manual;
    }

    /// The zoom on screen in any fit mode, where 1.0 is one image pixel per
    /// screen pixel. `None` until a page has been painted.
    pub(in crate::app) fn shown_zoom(&self) -> Option<f32> {
        if self.fit_mode == FitMode::Manual {
            Some(self.session.manual_zoom)
        } else if self.view_mode == ViewMode::VerticalStrip {
            self.strip_shown_zoom()
        } else {
            self.session.painted_zoom
        }
    }

    pub(in crate::app) fn adjust_zoom_by_delta(&mut self, delta: f32) {
        self.note_zoom_motion();
        let previous_decode = self.decode_options();
        let previous_intent = self.current_prepared_target_intent();
        self.clear_pending_page_turns();
        self.keep_place_while_zooming();
        self.begin_manual_zoom();
        self.session.manual_zoom =
            zoom_within_limits(self.session.manual_zoom, self.session.manual_zoom + delta);
        self.schedule_high_target_cleanup_if_leaving_target_intent(previous_intent);
        self.request_page_if_decode_or_target_intent_changed(previous_decode, previous_intent);
        self.persist_reading_position_deferred();
    }

    pub(in crate::app) fn set_fit_mode(&mut self, mode: FitMode) {
        // In the strip the fit mode drives the centered column's width (see
        // `strip_column_width`); entering the strip sets FitWidth through this
        // same path as the webtoon-canon default.
        let previous_decode = self.decode_options();
        let previous_intent = self.current_prepared_target_intent();
        self.clear_pending_page_turns();
        self.fit_mode = mode;
        if mode == FitMode::Original {
            self.session.manual_zoom = 1.0;
        }
        self.schedule_high_target_cleanup_if_leaving_target_intent(previous_intent);
        self.request_page_if_decode_or_target_intent_changed(previous_decode, previous_intent);
        self.persist_reading_position();
    }

    /// Put back the paged fit mode the strip displaced on entry. Every path that
    /// leaves `ViewMode::VerticalStrip` must call this, or the strip's forced
    /// `FitWidth` leaks into the paged view and is persisted to the book record.
    /// A no-op when the strip was never entered from a paged view.
    pub(in crate::app) fn restore_paged_fit_after_strip(&mut self) {
        if let Some(mode) = self.session.paged_fit_mode_before_strip.take() {
            self.set_fit_mode(mode);
        }
    }

    fn request_page_if_decode_or_target_intent_changed(
        &mut self,
        previous_decode: DecodeOptions,
        previous_intent: crate::core::worker::PreparedTargetIntent,
    ) {
        if self.session.source.is_some()
            && (previous_decode != self.decode_options()
                || previous_intent != self.current_prepared_target_intent())
        {
            self.worker.set_page(
                self.worker_center_page(),
                self.session.last_nav_direction,
                self.session.target_long_edge,
                self.visible_page_count(),
                self.worker_options(),
            );
        }
    }

    pub(in crate::app) fn set_double_mode(&mut self, direction: ReadingDirection) {
        let mode = match direction {
            ReadingDirection::LeftToRight => ViewMode::DoubleLeftToRight,
            ReadingDirection::RightToLeft => ViewMode::DoubleRightToLeft,
        };
        // `set_view_mode` would ignore it too, but the waiting turn would be
        // gone by then.
        if self.view_mode == mode {
            return;
        }
        self.clear_pending_page_turns();
        self.set_view_mode(mode);
    }

    pub(in crate::app) fn toggle_double_mode(&mut self) {
        self.clear_pending_page_turns();
        let mode = toggled_double_mode(self.view_mode, self.reading_direction);
        // Use the same transition path as an explicit view-mode selection so the
        // per-book mode is saved immediately for automatic resume.
        self.set_view_mode(mode);
    }

    pub(in crate::app) fn update_effects(&mut self, update: impl FnOnce(&mut ViewEffects)) {
        let previous_pixels = self.session.effects.for_render();
        let was_sideways = self.pages_lie_sideways();
        update(&mut self.session.effects);
        self.session.effects.tone.normalize();
        if was_sideways != self.pages_lie_sideways() {
            // The strip lays such pages out with their sides swapped.
            self.note_strip_dims_changed();
        }
        // Turning a page is not saved. A save would only put this window's
        // corrections over those another window chose meanwhile.
        if self.session.effects.saved() != self.settings.view_adjustments {
            self.schedule_adjustment_save();
        }
        if previous_pixels != self.session.effects.for_render() {
            self.request_original_texture_only_decode_if_needed();
        }
        self.set_status(self.effect_status());
    }

    fn effect_status(&self) -> String {
        let i18n = self.i18n();
        let mut parts = vec![self.session.effects.filter.label_i18n(i18n)];
        if self.session.effects.gamma {
            parts.push(i18n.text("status.effect.gamma"));
        }
        if self.session.effects.invert_colors {
            parts.push(i18n.text("status.effect.inverted"));
        }

        let transform = self.session.effects.transform;
        if transform.rotation_quadrants != 0 {
            parts.push(i18n.with_vars(
                "status.effect.rotation",
                &[(
                    "degrees",
                    (u16::from(transform.rotation_quadrants % 4) * 90).to_string(),
                )],
            ));
        }
        if transform.flip_horizontal {
            parts.push(i18n.text("status.effect.flip_h"));
        }
        if transform.flip_vertical {
            parts.push(i18n.text("status.effect.flip_v"));
        }
        parts.join(", ")
    }
}

/// Forward page-turn target for the non-smart view modes: the next anchor, or
/// `None` when the current spread already ends the book so the caller runs the
/// first/last-page edge action.
///
/// The whole spread decides, not just its anchor. Clamping the step to
/// `max_page` used to spend a turn re-showing the last page alone whenever the
/// final spread was full — anchor 8 of a 10-page book stepped to 9, which was
/// already on screen — so `next file` needed two presses and the Ask prompt was
/// preceded by a duplicate page. A lone trailing page in an odd-count book still
/// steps normally, because its anchor sits a full step short of the end.
/// Pure for testing.
fn plain_forward_step(page: usize, step: usize, max_page: usize) -> Option<usize> {
    let next = page.saturating_add(step);
    (next <= max_page).then_some(next)
}

/// Where a Smart-mode "force one-page move" by `delta` from `current` goes in
/// a book whose last page index is `max_page`. Stepping past either end runs
/// that end's edge action, as a plain page turn does (the backward end used
/// to do nothing at all). Pure for testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForcedSmartMove {
    Edge(NavigationDirection),
    Step(usize),
    Stay,
}

fn forced_smart_move(current: usize, delta: isize, max_page: usize) -> ForcedSmartMove {
    let target = if delta.is_negative() {
        current.saturating_sub(delta.unsigned_abs())
    } else {
        current.saturating_add(delta as usize)
    };
    if target > max_page {
        ForcedSmartMove::Edge(NavigationDirection::Forward)
    } else if target != current {
        ForcedSmartMove::Step(target)
    } else if delta < 0 {
        ForcedSmartMove::Edge(NavigationDirection::Backward)
    } else {
        ForcedSmartMove::Stay
    }
}

/// `wanted`, held to the zoom range. A fit mode can start outside it (a huge
/// page in a small window); a step from there must not jump to the limit in
/// the other direction.
fn zoom_within_limits(from: f32, wanted: f32) -> f32 {
    wanted.clamp(MIN_MANUAL_ZOOM.min(from), MAX_MANUAL_ZOOM.max(from))
}

fn direction_of(delta: isize) -> NavigationDirection {
    if delta < 0 {
        NavigationDirection::Backward
    } else {
        NavigationDirection::Forward
    }
}

fn toggled_double_mode(current: ViewMode, reading_direction: ReadingDirection) -> ViewMode {
    match current {
        // From strip, toggling leaves into the double mode for the current
        // reading direction (same as toggling up from Single).
        ViewMode::Single | ViewMode::VerticalStrip => match reading_direction {
            ReadingDirection::LeftToRight => ViewMode::DoubleLeftToRight,
            ReadingDirection::RightToLeft => ViewMode::DoubleRightToLeft,
        },
        ViewMode::DoubleLeftToRight
        | ViewMode::DoubleRightToLeft
        | ViewMode::SmartDoubleLeftToRight
        | ViewMode::SmartDoubleRightToLeft => ViewMode::Single,
    }
}

/// Whether a zoom gesture recorded at `last` is still in motion at `now`
/// (within the [`ZOOM_SETTLE_MS`] window). `None` (no motion recorded) is not
/// in motion. Pure for testing.
fn zoom_motion_active(last: Option<Instant>, now: Instant) -> bool {
    zoom_settle_remaining(last, now).is_some()
}

/// Time left in the settle window for a motion recorded at `last`, or `None`
/// once the window has elapsed (or nothing was recorded).
fn zoom_settle_remaining(last: Option<Instant>, now: Instant) -> Option<Duration> {
    let settle = Duration::from_millis(ZOOM_SETTLE_MS);
    let elapsed = now.saturating_duration_since(last?);
    (elapsed < settle).then(|| settle - elapsed)
}

fn random_offset(max: usize) -> usize {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as usize)
        .unwrap_or(1);
    nanos % max + 1
}

fn should_open_edge_prompt(current: Option<EdgePrompt>, direction: NavigationDirection) -> bool {
    !current.is_some_and(|prompt| prompt.direction == direction)
}

fn push_queued_page_turn(
    queue: &mut Option<super::QueuedPageTurns>,
    direction: NavigationDirection,
) {
    match queue.as_mut() {
        Some(queued) if queued.direction == direction => {
            queued.remaining = queued
                .remaining
                .saturating_add(1)
                .min(MAX_QUEUED_PAGE_TURNS);
        }
        Some(queued) if queued.remaining > 1 => {
            queued.remaining -= 1;
        }
        Some(_) => {
            *queue = None;
        }
        None => {
            *queue = Some(super::QueuedPageTurns {
                direction,
                remaining: 1,
                tapped: false,
            });
        }
    }
}

/// Single-page index step used while probing past vanished folder files so
/// multi-page view modes do not leap over a surviving page in the same spread.
fn single_page_step(
    page: usize,
    direction: NavigationDirection,
    page_count: usize,
) -> Option<usize> {
    match direction {
        NavigationDirection::Forward => {
            let next = page.saturating_add(1);
            (next < page_count).then_some(next)
        }
        NavigationDirection::Backward => page.checked_sub(1),
    }
}

/// Pages past a vanished one that a page turn checks on the UI thread; a
/// longer run of missing files is left to the off-thread snapshot refresh.
const MISSING_PAGE_PROBE_LIMIT: usize = 4;

/// Where a page turn lands when its target's file may be gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MissingPageProbe {
    /// The first page from the target on whose file is there.
    Found(usize),
    /// Every page from the target to the book's edge is gone.
    Edge,
    /// The probe gave up: the folder is gone, or the bound was reached.
    Unresolved,
}

/// Walks `step` from `start` in `direction` until `exists(candidate)` holds.
/// When `start` is missing, `folder_exists` is asked once first, and at most
/// `max_steps` further candidates are checked.
fn skip_missing_target(
    start: usize,
    direction: NavigationDirection,
    exists: impl Fn(usize) -> bool,
    folder_exists: impl FnOnce() -> bool,
    step: impl Fn(usize, NavigationDirection) -> Option<usize>,
    max_steps: usize,
) -> MissingPageProbe {
    if exists(start) {
        return MissingPageProbe::Found(start);
    }
    if !folder_exists() {
        return MissingPageProbe::Unresolved;
    }
    let mut current = start;
    for _ in 0..max_steps {
        let Some(next) = step(current, direction) else {
            return MissingPageProbe::Edge;
        };
        if exists(next) {
            return MissingPageProbe::Found(next);
        }
        current = next;
    }
    MissingPageProbe::Unresolved
}

#[cfg(test)]
mod tests;
