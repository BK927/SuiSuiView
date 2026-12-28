//! On-demand playback for animated pages (GIF, Animated WebP, APNG).
//!
//! Static books never spawn the decode thread. When a visible `PreparedPage`
//! carries `is_animated == true`, this module decodes its frames on a
//! background worker, caches a bounded number of active animations on
//! [`super::session::ReaderSession`], advances frames only while the page is
//! visible and playback is active, and updates a single `TextureHandle`
//! in-place per animated page so GPU texture caches never churn.

mod worker;

use super::viewer::{PageRenderInfo, PageVisual, TRANSITION_MS};
use super::{PageCacheKey, SuiSuiViewApp};
use crate::core::effects::{transformed_page_size, ViewEffects};
use crate::core::source::PageId;
use crate::core::worker::{
    color_image_within_texture_limit, AnimatedFrame, AnimationLoopCount, DecodeOptions,
    DecodedAnimation, PagePixels, PreparedPage,
};
use egui::{self, ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use worker::{AnimationEvent, LoadTicket, StreamMetadata};

pub(in crate::app) use worker::AnimationWorker;

const MAX_ACTIVE_ANIMATIONS: usize = 4;
const MAX_BOOK_ANIMATION_BYTES: usize = 96 * 1024 * 1024;
/// Minimum target-edge increase (px) before re-decoding an already-ready
/// animation at higher resolution, avoiding churn during window resize drags.
const RELOAD_LONG_EDGE_HYSTERESIS: u32 = 128;
/// Decoded frames the worker keeps ahead of the frame on screen for a stream.
const STREAM_FRAMES_AHEAD: usize = 3;
/// Maximum lateness absorbed by the previous frame deadline. Normal repaint
/// jitter is well below this on common displays; longer gaps (pause, hidden
/// window, stall, or a late stream frame) resynchronise from `now` instead of
/// catching up.
const FRAME_RESYNC_THRESHOLD: Duration = Duration::from_millis(50);
const ALL_FRAMES_ALLOWANCE_MIN_BYTES: usize = 256 * 1024 * 1024;
const ALL_FRAMES_ALLOWANCE_MAX_BYTES: usize = 1024 * 1024 * 1024;

/// Memory allowance for keeping every decoded frame of one animation resident:
/// 1/32 of system RAM, clamped to 256 MiB..1 GiB.
fn all_frames_allowance_for(total_memory_bytes: usize) -> usize {
    (total_memory_bytes / 32).clamp(
        ALL_FRAMES_ALLOWANCE_MIN_BYTES,
        ALL_FRAMES_ALLOWANCE_MAX_BYTES,
    )
}

fn animation_all_frames_allowance_bytes() -> usize {
    all_frames_allowance_for(crate::app::cache::system_total_memory_bytes())
}

fn next_frame_deadline(previous_deadline: Instant, delay: Duration, now: Instant) -> Instant {
    if now.saturating_duration_since(previous_deadline) > FRAME_RESYNC_THRESHOLD {
        now + delay
    } else {
        previous_deadline + delay
    }
}

pub(in crate::app) struct BookAnimationState {
    pub(in crate::app) playing: bool,
    was_ticking: bool,
    last_render_effects: Option<(ViewEffects, usize)>,
    entries: HashMap<PageId, PageAnimationEntry>,
    all_frames_allowance_bytes: usize,
    stream_playback_sent: Option<bool>,
    /// One flag per page with decodes asked for since it came on screen;
    /// raised when it leaves, so the worker skips them.
    load_cancels: HashMap<PageId, Arc<AtomicBool>>,
}

impl Default for BookAnimationState {
    fn default() -> Self {
        Self {
            playing: true,
            was_ticking: false,
            last_render_effects: None,
            entries: HashMap::new(),
            all_frames_allowance_bytes: animation_all_frames_allowance_bytes(),
            stream_playback_sent: None,
            load_cancels: HashMap::new(),
        }
    }
}

impl BookAnimationState {
    pub(in crate::app) fn clear_entries(&mut self) {
        self.entries.clear();
        self.was_ticking = false;
        self.last_render_effects = None;
        self.stream_playback_sent = None;
        for cancel in self.load_cancels.drain() {
            cancel.1.store(true, Ordering::Release);
        }
    }

    /// True while a page has an animation loading or ready, so static
    /// original-inspection texture shortcuts never freeze playback on frame 0.
    pub(in crate::app) fn is_tracked(&self, page_id: PageId) -> bool {
        matches!(
            self.entries.get(&page_id),
            Some(
                PageAnimationEntry::Loading(_)
                    | PageAnimationEntry::Ready(_)
                    | PageAnimationEntry::Streaming(_)
            )
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AnimationDecodeKey {
    target_long_edge: u32,
    apply_exif_orientation: bool,
    apply_embedded_icc: bool,
}

impl AnimationDecodeKey {
    fn for_page(requested_long_edge: u32, page: &PreparedPage, options: DecodeOptions) -> Self {
        let natural_long_edge = page.original_width.max(page.original_height).max(1) as u32;
        Self {
            target_long_edge: requested_long_edge.min(natural_long_edge).max(256),
            apply_exif_orientation: options.apply_exif_orientation,
            apply_embedded_icc: options.apply_embedded_icc,
        }
    }

    fn needs_reload(self, needed: Self) -> bool {
        self.apply_exif_orientation != needed.apply_exif_orientation
            || self.apply_embedded_icc != needed.apply_embedded_icc
            || needed.target_long_edge
                > self
                    .target_long_edge
                    .saturating_add(RELOAD_LONG_EDGE_HYSTERESIS)
    }

    /// Whether frames decoded for `self` would replace `current` with a
    /// smaller decode under the same metadata settings: a superseded request,
    /// never an improvement.
    fn is_superseded_by(self, current: Self) -> bool {
        self.apply_exif_orientation == current.apply_exif_orientation
            && self.apply_embedded_icc == current.apply_embedded_icc
            && self.target_long_edge < current.target_long_edge
    }
}

/// The requested decode still worth waiting for once the worker has answered
/// the request for `answered`. The worker answers requests in order, so a
/// pending key that `answered` does not cover belongs to a later request that
/// is still in flight.
fn pending_after_answer(
    pending: Option<AnimationDecodeKey>,
    answered: AnimationDecodeKey,
) -> Option<AnimationDecodeKey> {
    pending.filter(|pending| answered.needs_reload(*pending))
}

enum PageAnimationEntry {
    Loading(AnimationDecodeKey),
    NotAnimated,
    Ready(ActiveAnimation),
    Streaming(StreamingAnimation),
}

struct ActiveAnimation {
    data: Arc<DecodedAnimation>,
    decode_key: AnimationDecodeKey,
    pending_reload: Option<AnimationDecodeKey>,
    /// The last upgrade that failed to decode; not requested again.
    failed_reload: Option<AnimationDecodeKey>,
    frame_index: usize,
    completed_loops: u32,
    finished: bool,
    next_frame_at: Instant,
    texture: Option<TextureHandle>,
    uploaded_state: Option<(usize, ViewEffects, usize)>,
    pending_render: Option<(usize, ViewEffects, usize)>,
    last_used_pass: u64,
}

impl ActiveAnimation {
    fn new(
        data: Arc<DecodedAnimation>,
        decode_key: AnimationDecodeKey,
        now: Instant,
        pass: u64,
    ) -> Self {
        let delay = data
            .frames
            .first()
            .map_or(Duration::from_millis(100), |frame| frame.delay);
        Self {
            data,
            decode_key,
            pending_reload: None,
            failed_reload: None,
            frame_index: 0,
            completed_loops: 0,
            finished: false,
            next_frame_at: now + delay,
            texture: None,
            uploaded_state: None,
            pending_render: None,
            last_used_pass: pass,
        }
    }

    fn upgraded(self, data: Arc<DecodedAnimation>, decode_key: AnimationDecodeKey) -> Self {
        let frame_index = self.frame_index.min(data.frames.len().saturating_sub(1));
        Self {
            data,
            decode_key,
            pending_reload: pending_after_answer(self.pending_reload, decode_key),
            failed_reload: None,
            frame_index,
            completed_loops: self.completed_loops,
            finished: self.finished,
            next_frame_at: self.next_frame_at,
            texture: self.texture,
            uploaded_state: None,
            pending_render: None,
            last_used_pass: self.last_used_pass,
        }
    }

    /// Whether to decode again for `needed`: a clearly larger size or other
    /// metadata settings, not covered by a request already in flight (the
    /// same hysteresis, so wheel zoom does not queue a decode per step), and
    /// not covered by an upgrade that already failed (which would fail again
    /// on every pass).
    fn wants_reload(&self, needed: AnimationDecodeKey) -> bool {
        self.decode_key.needs_reload(needed)
            && self
                .pending_reload
                .is_none_or(|pending| pending.needs_reload(needed))
            && self
                .failed_reload
                .is_none_or(|failed| failed.needs_reload(needed))
    }

    fn reload_failed(&mut self, decode_key: AnimationDecodeKey) {
        self.pending_reload = pending_after_answer(self.pending_reload, decode_key);
        self.failed_reload = Some(decode_key);
    }

    /// The current frame counted over all loops, like a stream's sequence.
    fn position(&self) -> usize {
        (self.completed_loops as usize)
            .saturating_mul(self.data.frames.len())
            .saturating_add(self.frame_index)
    }

    /// Show the frame another decode of this animation was paused on.
    fn resume_from(&mut self, position: usize, finished: bool) {
        let frames = self.data.frames.len().max(1);
        self.frame_index = position % frames;
        self.completed_loops = u32::try_from(position / frames).unwrap_or(u32::MAX);
        self.finished = finished;
    }

    fn current_delay(&self) -> Duration {
        self.data
            .frames
            .get(self.frame_index)
            .map_or(Duration::from_millis(100), |frame| frame.delay)
    }

    /// Advance this animation clock to `now`. Returns the wait duration until
    /// the next frame change, or `None` if a finite loop has finished.
    fn tick(&mut self, now: Instant) -> Option<Duration> {
        if self.finished || self.data.frames.len() < 2 {
            return None;
        }
        if now >= self.next_frame_at {
            let previous_deadline = self.next_frame_at;
            let next = self.frame_index + 1;
            if next < self.data.frames.len() {
                self.frame_index = next;
            } else {
                self.completed_loops = self.completed_loops.saturating_add(1);
                match self.data.loop_count {
                    AnimationLoopCount::Infinite => {
                        self.frame_index = 0;
                    }
                    AnimationLoopCount::Finite(max_loops) => {
                        if self.completed_loops >= max_loops {
                            self.finished = true;
                            return None;
                        }
                        self.frame_index = 0;
                    }
                }
            }
            self.next_frame_at = next_frame_deadline(previous_deadline, self.current_delay(), now);
        }
        Some(
            self.next_frame_at
                .saturating_duration_since(now)
                .max(Duration::from_millis(4)),
        )
    }
}

struct StreamingAnimation {
    stream_id: u64,
    decode_key: AnimationDecodeKey,
    pending_reload: Option<AnimationDecodeKey>,
    /// The last upgrade that failed to decode; not requested again.
    failed_reload: Option<AnimationDecodeKey>,
    metadata: StreamMetadata,
    queue: VecDeque<(usize, AnimatedFrame)>,
    current: Option<(usize, AnimatedFrame)>,
    ended: bool,
    finished: bool,
    next_frame_at: Instant,
    texture: Option<TextureHandle>,
    uploaded_state: Option<(usize, ViewEffects, usize)>,
    pending_render: Option<(usize, ViewEffects, usize)>,
    current_credited: bool,
    last_used_pass: u64,
}

impl StreamingAnimation {
    fn new(
        stream_id: u64,
        decode_key: AnimationDecodeKey,
        metadata: StreamMetadata,
        now: Instant,
        pass: u64,
        texture: Option<TextureHandle>,
        last_used_pass: u64,
    ) -> Self {
        debug_assert!(matches!(
            metadata.loop_count,
            AnimationLoopCount::Infinite | AnimationLoopCount::Finite(1..)
        ));
        Self {
            stream_id,
            decode_key,
            pending_reload: None,
            failed_reload: None,
            queue: VecDeque::with_capacity(
                metadata.declared_frame_count.clamp(2, STREAM_FRAMES_AHEAD),
            ),
            metadata,
            current: None,
            ended: false,
            finished: false,
            next_frame_at: now,
            texture,
            uploaded_state: None,
            pending_render: None,
            current_credited: false,
            last_used_pass: last_used_pass.max(pass),
        }
    }

    /// See [`ActiveAnimation::wants_reload`].
    fn wants_reload(&self, needed: AnimationDecodeKey) -> bool {
        self.decode_key.needs_reload(needed)
            && self
                .pending_reload
                .is_none_or(|pending| pending.needs_reload(needed))
            && self
                .failed_reload
                .is_none_or(|failed| failed.needs_reload(needed))
    }

    fn reload_failed(&mut self, decode_key: AnimationDecodeKey) {
        self.pending_reload = pending_after_answer(self.pending_reload, decode_key);
        self.failed_reload = Some(decode_key);
    }

    fn current_delay(&self) -> Duration {
        self.current
            .as_ref()
            .map_or(Duration::from_millis(100), |(_, frame)| frame.delay)
    }

    fn show_frame(&mut self, sequence: usize, frame: AnimatedFrame, now: Instant) {
        debug_assert_eq!(frame.width, self.metadata.frame_width);
        debug_assert_eq!(frame.height, self.metadata.frame_height);
        let previous_deadline = if self.current.is_some() {
            self.next_frame_at
        } else {
            now
        };
        self.next_frame_at = next_frame_deadline(previous_deadline, frame.delay, now);
        self.current = Some((sequence, frame));
        self.current_credited = false;
    }

    fn next_wait(&self, now: Instant) -> Duration {
        self.next_frame_at
            .saturating_duration_since(now)
            .max(Duration::from_millis(4))
    }

    /// Advance this stream's playback clock to `now`. Returns the wait until
    /// the next frame change, or `None` when waiting for the worker to deliver
    /// the next frame or after a finite loop has finished.
    fn tick(&mut self, now: Instant) -> Option<Duration> {
        if self.finished {
            return None;
        }
        if self.current.is_none() {
            let Some((sequence, frame)) = self.queue.pop_front() else {
                if self.ended {
                    // The stream ended before its first frame (a replay whose
                    // restart failed, or a broken first frame): finished, so
                    // a replay can ask again.
                    self.finished = true;
                }
                return None;
            };
            self.show_frame(sequence, frame, now);
            return Some(self.next_wait(now));
        }
        if now >= self.next_frame_at {
            if !self.current_credited {
                // The current frame is still rendering or being uploaded:
                // keep it on screen and let its completion wake the UI.
                return None;
            }
            if let Some((sequence, frame)) = self.queue.pop_front() {
                self.show_frame(sequence, frame, now);
                return Some(self.next_wait(now));
            }
            if self.ended {
                self.finished = true;
                return None;
            }
            // The next frame has not arrived yet: keep the current one on
            // screen and let the frame event wake the UI.
            return None;
        }
        Some(self.next_wait(now))
    }

    fn restart_for_replay(&mut self, now: Instant) {
        self.queue.clear();
        self.current = None;
        self.ended = false;
        self.finished = false;
        self.current_credited = false;
        self.pending_render = None;
        self.uploaded_state = None;
        self.next_frame_at = now;
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn bump_animation_generation(&mut self) {
        self.animation_generation = self.animation_generation.wrapping_add(1);
        if let Some(worker) = self.animation_worker.as_ref() {
            worker.set_generation(self.animation_generation);
            let _ = worker.drop_stale_streams();
        }
    }

    pub(in crate::app) fn cancel_animation_worker_blocking(&mut self) {
        self.animation_generation = self.animation_generation.wrapping_add(1);
        if let Some(worker) = self.animation_worker.as_ref() {
            worker.cancel_blocking(self.animation_generation);
        }
    }

    pub(in crate::app) fn toggle_animation_playback(&mut self) {
        self.session.animations.playing = !self.session.animations.playing;
        let i18n = self.i18n();
        if self.session.animations.playing {
            let now = Instant::now();
            let mut restarts = Vec::new();
            for entry in self.session.animations.entries.values_mut() {
                match entry {
                    PageAnimationEntry::Ready(anim) => {
                        if anim.finished {
                            anim.frame_index = 0;
                            anim.completed_loops = 0;
                            anim.finished = false;
                        }
                        anim.next_frame_at = now + anim.current_delay();
                    }
                    PageAnimationEntry::Streaming(anim) => {
                        if anim.finished {
                            anim.restart_for_replay(now);
                            restarts.push(anim.stream_id);
                        } else {
                            anim.next_frame_at = now + anim.current_delay();
                        }
                    }
                    _ => {}
                }
            }
            for stream_id in restarts {
                self.restart_stream_animation(stream_id);
            }
            self.notify(i18n.text("status.animation_playing"));
        } else {
            self.notify(i18n.text("status.animation_paused"));
        }
        self.egui_ctx.request_repaint();
    }

    fn restart_stream_animation(&mut self, stream_id: u64) {
        let generation = self.animation_generation;
        let sent = match self.animation_worker.as_ref() {
            Some(worker) => worker.restart_stream(generation, stream_id),
            None => true,
        };
        if !sent {
            self.discard_stopped_animation_worker();
        }
    }

    pub(in crate::app) fn has_visible_animated_page(&self) -> bool {
        let Some(source) = self.session.source.as_ref() else {
            return false;
        };
        for index in self.visible_page_indices() {
            let Some(page_id) = source.page_id(index) else {
                continue;
            };
            if matches!(
                self.session.animations.entries.get(&page_id),
                Some(
                    PageAnimationEntry::Ready(_)
                        | PageAnimationEntry::Streaming(_)
                        | PageAnimationEntry::Loading(_)
                )
            ) {
                return true;
            }
            if let Some(key) = self.page_key_at(index, self.session.target_long_edge) {
                if let Some(best_key) = self.best_page_key(key) {
                    if self
                        .session
                        .decoded_pages
                        .peek(&best_key)
                        .is_some_and(|page| page.is_animated)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn animations_can_tick(&self, ctx: &egui::Context) -> bool {
        self.session.animations.playing
            && !self.session.overview.is_open()
            && !self.catalog_open()
            && !self.delete_in_progress()
            && self.session.pending_delete_dialog.is_none()
            && !self.settings_open
            && !self.about_open
            && ctx.input(|input| input.focused)
    }

    fn sync_stream_playback(&mut self, active: bool) {
        if self.session.animations.stream_playback_sent == Some(active) {
            return;
        }
        let sent = match self.animation_worker.as_ref() {
            Some(worker) => worker.set_stream_playback(active),
            None => return,
        };
        if sent {
            self.session.animations.stream_playback_sent = Some(active);
        } else {
            self.discard_stopped_animation_worker();
        }
    }

    fn animation_visible_page_ids(&self) -> Vec<PageId> {
        self.session
            .source
            .as_ref()
            .map(|source| {
                self.visible_page_indices()
                    .into_iter()
                    .filter_map(|index| source.page_id(index))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether the page at `index` is on screen, the only place an animation
    /// decode starts. The outgoing leg of a page-turn transition also paints
    /// pages already off screen, whose streams `drive_animations` released
    /// this pass: asking for them again would send a load and leave a Loading
    /// entry behind on every turn. Called only when a decode would start.
    fn animation_page_on_screen(&self, index: usize) -> bool {
        self.visible_page_indices().contains(&index)
    }

    /// Pages the outgoing leg of an unfinished page-turn transition still
    /// paints, and the time until it settles. `None` once the transition has
    /// run its course, even before `show_viewer` drops it.
    fn transition_animation_page_ids(&self) -> Option<(Vec<PageId>, Duration)> {
        let transition = self.session.transition.as_ref()?;
        let elapsed_ms = transition.started_at.elapsed().as_secs_f32() * 1000.0;
        if elapsed_ms >= TRANSITION_MS {
            return None;
        }
        let source = self.session.source.as_ref()?;
        let ids = transition
            .from_indices
            .iter()
            .filter_map(|&index| source.page_id(index))
            .collect();
        Some((
            ids,
            Duration::from_secs_f32((TRANSITION_MS - elapsed_ms) / 1000.0),
        ))
    }

    /// Keep the decoded animations of pages off screen within the book
    /// budget. Runs every pass, so turning to another page releases a large
    /// animation at once. Pages still painted by the outgoing leg of a
    /// page-turn transition count as on screen until it settles; a repaint is
    /// scheduled for then so the release does not wait for unrelated input.
    fn release_offscreen_animations(&mut self, ctx: &egui::Context, visible_ids: &[PageId]) {
        let transition_ids = match self.transition_animation_page_ids() {
            Some((ids, remaining)) => {
                let entries = &self.session.animations.entries;
                if ids.iter().any(|page_id| {
                    !visible_ids.contains(page_id)
                        && matches!(entries.get(page_id), Some(PageAnimationEntry::Ready(_)))
                }) {
                    ctx.request_repaint_after(remaining);
                }
                ids
            }
            None => Vec::new(),
        };
        self.prune_animation_cache(visible_ids, &transition_ids);
    }

    pub(in crate::app) fn drive_animations(&mut self, ctx: &egui::Context) {
        let can_tick = self.animations_can_tick(ctx);
        self.drain_animation_events(ctx, can_tick);
        if self.session.animations.entries.is_empty() {
            self.session.animations.was_ticking = false;
            return;
        }
        let visible_ids = self.animation_visible_page_ids();
        self.cancel_offscreen_loads(&visible_ids);
        self.drop_invisible_streams(&visible_ids);
        self.release_offscreen_animations(ctx, &visible_ids);
        self.sync_stream_playback(can_tick);

        let now = Instant::now();
        let resumed = can_tick && !self.session.animations.was_ticking;
        self.session.animations.was_ticking = can_tick;
        if !can_tick {
            return;
        }

        let mut min_wait: Option<Duration> = None;
        for page_id in visible_ids {
            let Some(entry) = self.session.animations.entries.get_mut(&page_id) else {
                continue;
            };
            let wait = match entry {
                PageAnimationEntry::Ready(anim) => {
                    if resumed && !anim.finished {
                        anim.next_frame_at = now + anim.current_delay();
                    }
                    anim.tick(now)
                }
                PageAnimationEntry::Streaming(anim) => {
                    if resumed && !anim.finished {
                        anim.next_frame_at = now + anim.current_delay();
                    }
                    anim.tick(now)
                }
                _ => None,
            };
            if let Some(wait) = wait {
                min_wait = Some(min_wait.map_or(wait, |prev| prev.min(wait)));
            }
        }
        if let Some(wait) = min_wait {
            ctx.request_repaint_after(wait);
        }
    }

    fn ensure_animation_worker(&mut self) -> Option<&AnimationWorker> {
        if self.animation_worker.is_none() {
            let ctx = self.egui_ctx.clone();
            let active = self.animations_can_tick(&ctx);
            let allowance = self.session.animations.all_frames_allowance_bytes;
            if let Some(worker) =
                AnimationWorker::try_new(ctx, self.animation_generation, allowance)
            {
                if worker.set_stream_playback(active) {
                    self.session.animations.stream_playback_sent = Some(active);
                }
                self.animation_worker = Some(worker);
            }
        }
        self.animation_worker.as_ref()
    }

    /// A send fails only when the worker thread has ended; drop it so the next
    /// request starts a fresh one instead of failing for the whole session,
    /// and ask again for whatever the stopped thread left unanswered.
    fn discard_stopped_animation_worker(&mut self) {
        self.animation_worker = None;
        self.session.animations.stream_playback_sent = None;
        let entries = &mut self.session.animations.entries;
        entries.retain(|_, entry| {
            !matches!(
                entry,
                PageAnimationEntry::Loading(_) | PageAnimationEntry::Streaming(_)
            )
        });
        for entry in entries.values_mut() {
            if let PageAnimationEntry::Ready(anim) = entry {
                anim.pending_reload = None;
                anim.pending_render = None;
            }
        }
    }

    fn drain_animation_events(&mut self, ctx: &egui::Context, can_tick: bool) {
        let (events, active_effects_revision): (Vec<AnimationEvent>, u64) =
            match self.animation_worker.as_ref() {
                Some(worker) => {
                    let mut collected = Vec::new();
                    while let Ok(event) = worker.rx.try_recv() {
                        collected.push(event);
                    }
                    (collected, worker.current_effects_revision())
                }
                None => return,
            };
        if events.is_empty() {
            return;
        }
        let now = Instant::now();
        let pass = ctx.cumulative_pass_nr();
        let current_effects = self.display_effects();
        let current_max_side = ctx.input(|input| input.max_texture_side);
        let mut added_ready = false;
        let mut uploaded_frame = false;
        let mut render_failed = false;
        let mut received_stream_frame = false;
        let mut credits = Vec::new();
        for event in events {
            match event {
                AnimationEvent::Loaded {
                    generation,
                    page_id,
                    decode_key,
                    decoded,
                } => {
                    if generation != self.animation_generation {
                        continue;
                    }
                    match decoded {
                        Some(data) => {
                            // A superseded smaller decode never replaces frames
                            // already decoded larger. (A stream cannot be kept
                            // that way: the worker dropped it for these frames.)
                            if let Some(PageAnimationEntry::Ready(existing)) =
                                self.session.animations.entries.get_mut(&page_id)
                            {
                                if decode_key.is_superseded_by(existing.decode_key) {
                                    existing.pending_reload =
                                        pending_after_answer(existing.pending_reload, decode_key);
                                    continue;
                                }
                            }
                            let previous = self.session.animations.entries.remove(&page_id);
                            let entry = match previous {
                                Some(PageAnimationEntry::Ready(existing)) => {
                                    PageAnimationEntry::Ready(existing.upgraded(data, decode_key))
                                }
                                Some(PageAnimationEntry::Streaming(existing)) => {
                                    let mut anim =
                                        ActiveAnimation::new(data, decode_key, now, pass);
                                    if let Some((sequence, _)) = existing
                                        .current
                                        .as_ref()
                                        .filter(|_| !can_tick || existing.finished)
                                    {
                                        anim.resume_from(*sequence, existing.finished);
                                    }
                                    anim.texture = existing.texture;
                                    anim.last_used_pass = existing.last_used_pass;
                                    anim.pending_reload =
                                        pending_after_answer(existing.pending_reload, decode_key);
                                    PageAnimationEntry::Ready(anim)
                                }
                                previous => {
                                    let mut anim =
                                        ActiveAnimation::new(data, decode_key, now, pass);
                                    if let Some(PageAnimationEntry::Loading(requested)) = previous {
                                        anim.pending_reload =
                                            pending_after_answer(Some(requested), decode_key);
                                    }
                                    PageAnimationEntry::Ready(anim)
                                }
                            };
                            self.session.animations.entries.insert(page_id, entry);
                            added_ready = true;
                        }
                        None => match self.session.animations.entries.get_mut(&page_id) {
                            Some(PageAnimationEntry::Ready(existing)) => {
                                existing.reload_failed(decode_key);
                            }
                            Some(PageAnimationEntry::Streaming(existing)) => {
                                existing.reload_failed(decode_key);
                            }
                            // Only the request this answers marks the page.
                            // An upgrade that fails after its page was pruned
                            // off screen (no entry), or an older request
                            // answered after a newer Loading, must not stop
                            // the page from playing on its next visit.
                            Some(PageAnimationEntry::Loading(requested))
                                if *requested == decode_key =>
                            {
                                self.session
                                    .animations
                                    .entries
                                    .insert(page_id, PageAnimationEntry::NotAnimated);
                            }
                            _ => {}
                        },
                    }
                }
                AnimationEvent::StreamLoaded {
                    generation,
                    page_id,
                    decode_key,
                    stream_id,
                    metadata,
                    resumed,
                } => {
                    if generation != self.animation_generation {
                        continue;
                    }
                    if !self.animation_visible_page_ids().contains(&page_id) {
                        // The page left the screen while its stream opened:
                        // release the stream and forget the request it
                        // answered, so a later visit asks again. A newer
                        // request still in flight stays.
                        if let Some(worker) = self.animation_worker.as_ref() {
                            let _ = worker.drop_stream(generation, page_id, stream_id);
                        }
                        let entries = &mut self.session.animations.entries;
                        let answered_loading = matches!(
                            entries.get(&page_id),
                            Some(PageAnimationEntry::Loading(requested)) if *requested == decode_key
                        );
                        if answered_loading {
                            entries.remove(&page_id);
                        } else {
                            match entries.get_mut(&page_id) {
                                Some(PageAnimationEntry::Ready(existing)) => {
                                    existing.pending_reload =
                                        pending_after_answer(existing.pending_reload, decode_key);
                                }
                                Some(PageAnimationEntry::Streaming(existing)) => {
                                    existing.pending_reload =
                                        pending_after_answer(existing.pending_reload, decode_key);
                                }
                                _ => {}
                            }
                        }
                        continue;
                    }
                    // A superseded smaller stream never replaces frames already
                    // decoded larger. (A playing stream cannot be kept that
                    // way: the worker replaced it with this one.)
                    if let Some(PageAnimationEntry::Ready(existing)) =
                        self.session.animations.entries.get_mut(&page_id)
                    {
                        if decode_key.is_superseded_by(existing.decode_key) {
                            existing.pending_reload =
                                pending_after_answer(existing.pending_reload, decode_key);
                            if let Some(worker) = self.animation_worker.as_ref() {
                                let _ = worker.drop_stream(generation, page_id, stream_id);
                            }
                            continue;
                        }
                    }
                    let previous = self.session.animations.entries.remove(&page_id);
                    let (texture, last_used_pass, pending_reload, finished) = match previous {
                        Some(PageAnimationEntry::Ready(existing)) => (
                            existing.texture,
                            existing.last_used_pass,
                            existing.pending_reload,
                            existing.finished,
                        ),
                        Some(PageAnimationEntry::Streaming(existing)) => (
                            existing.texture,
                            existing.last_used_pass,
                            existing.pending_reload,
                            existing.finished,
                        ),
                        Some(PageAnimationEntry::Loading(requested)) => {
                            (None, pass, Some(requested), false)
                        }
                        _ => (None, pass, None, false),
                    };
                    let mut anim = StreamingAnimation::new(
                        stream_id,
                        decode_key,
                        metadata,
                        now,
                        pass,
                        texture,
                        last_used_pass,
                    );
                    anim.pending_reload = pending_after_answer(pending_reload, decode_key);
                    // An animation that played to its end stays there.
                    anim.finished = resumed && finished;
                    self.session
                        .animations
                        .entries
                        .insert(page_id, PageAnimationEntry::Streaming(anim));
                }
                AnimationEvent::StreamFrame {
                    generation,
                    page_id,
                    stream_id,
                    sequence,
                    frame,
                } => {
                    if generation != self.animation_generation {
                        continue;
                    }
                    let Some(PageAnimationEntry::Streaming(anim)) =
                        self.session.animations.entries.get_mut(&page_id)
                    else {
                        continue;
                    };
                    if anim.stream_id != stream_id {
                        continue;
                    }
                    anim.queue.push_back((sequence, frame));
                    if anim.current.is_none() && (!can_tick || anim.finished) {
                        // No clock runs to pick it up: this is the frame a
                        // paused or finished animation was showing.
                        if let Some((sequence, frame)) = anim.queue.pop_front() {
                            anim.show_frame(sequence, frame, now);
                        }
                    }
                    received_stream_frame = true;
                }
                AnimationEvent::StreamEnded {
                    generation,
                    page_id,
                    stream_id,
                } => {
                    if generation != self.animation_generation {
                        continue;
                    }
                    if let Some(PageAnimationEntry::Streaming(anim)) =
                        self.session.animations.entries.get_mut(&page_id)
                    {
                        if anim.stream_id == stream_id {
                            anim.ended = true;
                        }
                    }
                }
                AnimationEvent::FrameRendered {
                    generation,
                    effects_revision,
                    page_id,
                    decode_key,
                    frame_index,
                    effects,
                    max_side,
                    image,
                } => {
                    if generation != self.animation_generation
                        || effects_revision != active_effects_revision
                    {
                        continue;
                    }
                    let Some(entry) = self.session.animations.entries.get_mut(&page_id) else {
                        continue;
                    };
                    match entry {
                        PageAnimationEntry::Ready(anim) => {
                            if anim.decode_key != decode_key
                                || anim.pending_render != Some((frame_index, effects, max_side))
                            {
                                continue;
                            }
                            anim.pending_render = None;
                            if effects != current_effects || max_side != current_max_side {
                                continue;
                            }
                            upload_animation_texture(ctx, &mut anim.texture, page_id, image);
                            anim.uploaded_state = Some((frame_index, effects, max_side));
                            uploaded_frame = true;
                        }
                        PageAnimationEntry::Streaming(anim) => {
                            if anim.decode_key != decode_key
                                || anim.pending_render != Some((frame_index, effects, max_side))
                            {
                                continue;
                            }
                            anim.pending_render = None;
                            if effects != current_effects || max_side != current_max_side {
                                continue;
                            }
                            let Some((current_sequence, _)) = anim.current.as_ref() else {
                                continue;
                            };
                            let current_sequence = *current_sequence;
                            if current_sequence != frame_index {
                                continue;
                            }
                            upload_animation_texture(ctx, &mut anim.texture, page_id, image);
                            anim.uploaded_state = Some((frame_index, effects, max_side));
                            if !anim.current_credited {
                                // `show_frame` already scheduled the next frame
                                // from this one's deadline; rendering off-thread
                                // must not push it back.
                                anim.current_credited = true;
                                credits.push(anim.stream_id);
                            }
                            uploaded_frame = true;
                        }
                        _ => continue,
                    }
                }
                AnimationEvent::FrameRenderFailed {
                    generation,
                    effects_revision,
                    page_id,
                    decode_key,
                    frame_index,
                    effects,
                    max_side,
                } => {
                    if generation != self.animation_generation
                        || effects_revision != active_effects_revision
                    {
                        continue;
                    }
                    let state = (frame_index, effects, max_side);
                    // Keep the previous texture on screen and mark this state
                    // done, so the same frame is not asked for again on every
                    // pass; a new frame or other effects ask again.
                    match self.session.animations.entries.get_mut(&page_id) {
                        Some(PageAnimationEntry::Ready(anim))
                            if anim.decode_key == decode_key
                                && anim.pending_render == Some(state) =>
                        {
                            anim.pending_render = None;
                            anim.uploaded_state = Some(state);
                        }
                        Some(PageAnimationEntry::Streaming(anim))
                            if anim.decode_key == decode_key
                                && anim.pending_render == Some(state) =>
                        {
                            anim.pending_render = None;
                            if anim
                                .current
                                .as_ref()
                                .is_some_and(|(sequence, _)| *sequence == frame_index)
                            {
                                anim.uploaded_state = Some(state);
                                if !anim.current_credited {
                                    // Playback moves on to the next frame.
                                    anim.current_credited = true;
                                    credits.push(anim.stream_id);
                                }
                            }
                        }
                        _ => continue,
                    }
                    render_failed = true;
                }
            }
        }
        if !credits.is_empty() {
            self.send_stream_credits(credits);
        }
        if added_ready || uploaded_frame || render_failed || (received_stream_frame && can_tick) {
            ctx.request_repaint();
        }
    }

    /// Evict decoded animations of pages off screen, least recently shown
    /// first, until they fit the book budget. One that alone exceeds the
    /// budget goes first, so smaller ones that fit stay cached. Pages on
    /// screen (`on_screen`) and pages a page-turn transition still paints
    /// (`transition`) are exempt.
    fn prune_animation_cache(&mut self, on_screen: &[PageId], transition: &[PageId]) {
        let exempt = |page_id: &PageId| on_screen.contains(page_id) || transition.contains(page_id);
        loop {
            let (cached_count, total_bytes) = self.session.animations.entries.iter().fold(
                (0usize, 0usize),
                |(count, bytes), (page_id, entry)| match entry {
                    PageAnimationEntry::Ready(anim) if !exempt(page_id) => {
                        (count + 1, bytes.saturating_add(anim.data.total_bytes))
                    }
                    _ => (count, bytes),
                },
            );
            if cached_count <= MAX_ACTIVE_ANIMATIONS && total_bytes <= MAX_BOOK_ANIMATION_BYTES {
                break;
            }
            let victim = self
                .session
                .animations
                .entries
                .iter()
                .filter_map(|(&page_id, entry)| match entry {
                    PageAnimationEntry::Ready(anim) if !exempt(&page_id) => Some((
                        page_id,
                        anim.data.total_bytes <= MAX_BOOK_ANIMATION_BYTES,
                        anim.last_used_pass,
                    )),
                    _ => None,
                })
                .min_by_key(|&(_, fits_budget, pass)| (fits_budget, pass))
                .map(|(page_id, _, _)| page_id);
            let Some(victim) = victim else {
                break;
            };
            self.session.animations.entries.remove(&victim);
        }
    }

    /// Take back the decodes of pages that left the screen; coming back asks
    /// again.
    fn cancel_offscreen_loads(&mut self, visible_ids: &[PageId]) {
        let BookAnimationState {
            entries,
            load_cancels,
            ..
        } = &mut self.session.animations;
        load_cancels.retain(|page_id, cancel| {
            if visible_ids.contains(page_id) {
                return true;
            }
            cancel.store(true, Ordering::Release);
            match entries.get_mut(page_id) {
                Some(PageAnimationEntry::Loading(_)) => {
                    entries.remove(page_id);
                }
                Some(PageAnimationEntry::Ready(anim)) => anim.pending_reload = None,
                Some(PageAnimationEntry::Streaming(anim)) => anim.pending_reload = None,
                Some(PageAnimationEntry::NotAnimated) | None => {}
            }
            false
        });
    }

    fn load_ticket(&mut self, page_id: PageId) -> LoadTicket {
        let animations = &mut self.session.animations;
        let playing = animations.playing;
        let resume_at = match animations.entries.get(&page_id) {
            Some(PageAnimationEntry::Ready(anim)) if !playing || anim.finished => {
                Some(anim.position())
            }
            Some(PageAnimationEntry::Streaming(anim)) if !playing || anim.finished => {
                anim.current.as_ref().map(|(sequence, _)| *sequence)
            }
            _ => None,
        };
        LoadTicket {
            cancel: Arc::clone(animations.load_cancels.entry(page_id).or_default()),
            resume_at,
        }
    }

    fn drop_invisible_streams(&mut self, visible_ids: &[PageId]) {
        let mut dropped = Vec::new();
        self.session
            .animations
            .entries
            .retain(|page_id, entry| match entry {
                PageAnimationEntry::Streaming(anim) if !visible_ids.contains(page_id) => {
                    dropped.push((*page_id, anim.stream_id));
                    false
                }
                _ => true,
            });
        if dropped.is_empty() {
            return;
        }
        let generation = self.animation_generation;
        let mut failed = false;
        if let Some(worker) = self.animation_worker.as_ref() {
            for (page_id, stream_id) in dropped {
                if !worker.drop_stream(generation, page_id, stream_id) {
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            self.discard_stopped_animation_worker();
        }
    }

    fn send_stream_credits(&mut self, credits: Vec<u64>) {
        let generation = self.animation_generation;
        let mut failed = false;
        if let Some(worker) = self.animation_worker.as_ref() {
            for stream_id in credits {
                if !worker.enqueue_stream_credit(generation, stream_id) {
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            self.discard_stopped_animation_worker();
        }
    }

    pub(in crate::app) fn retain_animations_for_source(
        &mut self,
        source: &dyn crate::core::source::BookSource,
    ) {
        let mut dropped = Vec::new();
        self.session.animations.entries.retain(|page_id, entry| {
            let keep = source.page_index_for_id(*page_id).is_some();
            match entry {
                PageAnimationEntry::Streaming(anim) if !keep => {
                    dropped.push((*page_id, anim.stream_id));
                }
                _ => {}
            }
            keep
        });
        if dropped.is_empty() {
            return;
        }
        let generation = self.animation_generation;
        let mut failed = false;
        if let Some(worker) = self.animation_worker.as_ref() {
            for (page_id, stream_id) in dropped {
                if !worker.drop_stream(generation, page_id, stream_id) {
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            self.discard_stopped_animation_worker();
        }
    }

    /// Request frame decoding once for an animated visible page, and if decoded
    /// frames are ready, return a `PageVisual::Ready` backed by an in-place
    /// updated `TextureHandle`.
    pub(in crate::app) fn animated_page_visual(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        best_key: PageCacheKey,
        page: &PreparedPage,
    ) -> Option<PageVisual> {
        if !page.is_animated {
            return None;
        }
        let page_id = best_key.page_id;
        let decode_options = self.decode_options();
        let needed_key =
            AnimationDecodeKey::for_page(self.session.target_long_edge, page, decode_options);

        let initial_load_needed = match self.session.animations.entries.get(&page_id) {
            None => true,
            Some(PageAnimationEntry::Loading(loading_key)) => loading_key.needs_reload(needed_key),
            Some(PageAnimationEntry::NotAnimated) => return None,
            Some(PageAnimationEntry::Ready(_) | PageAnimationEntry::Streaming(_)) => false,
        };
        // Only a page on screen starts a decode (see `animation_page_on_screen`);
        // other paints show the existing texture, or the static page.
        if initial_load_needed {
            if !self.animation_page_on_screen(index) {
                return None;
            }
            if let Some(source) = self.session.source.clone() {
                let generation = self.animation_generation;
                let ticket = self.load_ticket(page_id);
                if let Some(worker) = self.ensure_animation_worker() {
                    worker.set_generation(generation);
                    if worker.request_load(
                        generation,
                        page_id,
                        needed_key,
                        source,
                        index,
                        decode_options,
                        ticket,
                    ) {
                        self.session
                            .animations
                            .entries
                            .insert(page_id, PageAnimationEntry::Loading(needed_key));
                    } else {
                        self.discard_stopped_animation_worker();
                    }
                }
            }
            return None;
        }
        if !matches!(
            self.session.animations.entries.get(&page_id),
            Some(PageAnimationEntry::Ready(_) | PageAnimationEntry::Streaming(_))
        ) {
            return None;
        }

        // If the window grew or zoom increased substantially, reload higher-res
        // frames in the background while keeping the current playback smooth.
        let upgrade_needed = match self.session.animations.entries.get(&page_id) {
            Some(PageAnimationEntry::Ready(anim)) => anim.wants_reload(needed_key),
            Some(PageAnimationEntry::Streaming(anim)) => anim.wants_reload(needed_key),
            _ => false,
        };
        if upgrade_needed && self.animation_page_on_screen(index) {
            if let Some(source) = self.session.source.clone() {
                let generation = self.animation_generation;
                let ticket = self.load_ticket(page_id);
                if let Some(worker) = self.ensure_animation_worker() {
                    worker.set_generation(generation);
                    if worker.request_load(
                        generation,
                        page_id,
                        needed_key,
                        source,
                        index,
                        decode_options,
                        ticket,
                    ) {
                        match self.session.animations.entries.get_mut(&page_id) {
                            Some(PageAnimationEntry::Ready(anim)) => {
                                anim.pending_reload = Some(needed_key);
                            }
                            Some(PageAnimationEntry::Streaming(anim)) => {
                                anim.pending_reload = Some(needed_key);
                            }
                            _ => {}
                        }
                    } else {
                        self.discard_stopped_animation_worker();
                    }
                }
            }
        }

        let effects = self.display_effects();
        let max_side = ctx.input(|input| input.max_texture_side);
        let pass = ctx.cumulative_pass_nr();
        let downscale_filter = self.settings.expert_downscale.cpu.filter();

        enum UploadAction {
            Ready,
            OffThread {
                decode_key: AnimationDecodeKey,
                frame_index: usize,
                pixels: PagePixels,
                width: usize,
                height: usize,
            },
        }

        let mut credits = Vec::new();
        let action = {
            let entry = self.session.animations.entries.get_mut(&page_id)?;
            match entry {
                PageAnimationEntry::Ready(anim) => {
                    anim.last_used_pass = pass;
                    let frame_index = anim
                        .frame_index
                        .min(anim.data.frames.len().saturating_sub(1));
                    let frame = &anim.data.frames[frame_index];
                    let needs_off_thread = effects != ViewEffects::default()
                        || frame.width > max_side
                        || frame.height > max_side;
                    if !needs_off_thread {
                        if anim.texture.is_none()
                            || anim.uploaded_state != Some((frame_index, effects, max_side))
                        {
                            let image = color_image_within_texture_limit(
                                &frame.pixels,
                                [frame.width, frame.height],
                                max_side,
                                downscale_filter,
                            );
                            upload_animation_texture(
                                ctx,
                                &mut anim.texture,
                                page_id,
                                Arc::new(image),
                            );
                            anim.uploaded_state = Some((frame_index, effects, max_side));
                            anim.pending_render = None;
                        }
                        UploadAction::Ready
                    } else if anim.uploaded_state != Some((frame_index, effects, max_side))
                        && anim
                            .pending_render
                            .is_none_or(|(_, pending_effects, pending_side)| {
                                (pending_effects, pending_side) != (effects, max_side)
                            })
                    {
                        // One render at a time. The clock does not wait for
                        // it, so when a frame takes longer to render than to
                        // show, asking for each new frame would outdate every
                        // answer before it arrives and the picture would never
                        // change. This way frames are skipped instead.
                        let pixels = frame.pixels.clone();
                        let width = frame.width;
                        let height = frame.height;
                        anim.pending_render = Some((frame_index, effects, max_side));
                        UploadAction::OffThread {
                            decode_key: anim.decode_key,
                            frame_index,
                            pixels,
                            width,
                            height,
                        }
                    } else {
                        UploadAction::Ready
                    }
                }
                // A new stream (a larger size, or a replay) has not delivered
                // a frame yet: keep the last picture instead of falling back
                // to the static first frame.
                PageAnimationEntry::Streaming(anim) if anim.current.is_none() => {
                    anim.last_used_pass = pass;
                    UploadAction::Ready
                }
                PageAnimationEntry::Streaming(anim) => {
                    anim.last_used_pass = pass;
                    let (sequence, frame) = anim.current.as_ref()?;
                    let frame_index = *sequence;
                    let needs_off_thread = effects != ViewEffects::default()
                        || frame.width > max_side
                        || frame.height > max_side;
                    if !needs_off_thread {
                        if anim.texture.is_none()
                            || anim.uploaded_state != Some((frame_index, effects, max_side))
                        {
                            let image = color_image_within_texture_limit(
                                &frame.pixels,
                                [frame.width, frame.height],
                                max_side,
                                downscale_filter,
                            );
                            upload_animation_texture(
                                ctx,
                                &mut anim.texture,
                                page_id,
                                Arc::new(image),
                            );
                            anim.uploaded_state = Some((frame_index, effects, max_side));
                            anim.pending_render = None;
                        }
                        if !anim.current_credited {
                            anim.current_credited = true;
                            credits.push(anim.stream_id);
                        }
                        UploadAction::Ready
                    } else if anim.uploaded_state != Some((frame_index, effects, max_side))
                        && anim.pending_render != Some((frame_index, effects, max_side))
                    {
                        let pixels = frame.pixels.clone();
                        let width = frame.width;
                        let height = frame.height;
                        anim.pending_render = Some((frame_index, effects, max_side));
                        UploadAction::OffThread {
                            decode_key: anim.decode_key,
                            frame_index,
                            pixels,
                            width,
                            height,
                        }
                    } else {
                        UploadAction::Ready
                    }
                }
                _ => return None,
            }
        };

        if !credits.is_empty() {
            self.send_stream_credits(credits);
        }

        if let UploadAction::OffThread {
            decode_key,
            frame_index,
            pixels,
            width,
            height,
        } = action
        {
            let generation = self.animation_generation;
            let bump_revision = self.session.animations.last_render_effects
                != Some((effects, max_side));
            if bump_revision {
                self.session.animations.last_render_effects = Some((effects, max_side));
                // Every other render still in flight was asked for under the
                // old revision: the worker skips it and its result is dropped,
                // so none of them will answer. Ask again on the next paint.
                for (&other_id, entry) in self.session.animations.entries.iter_mut() {
                    if other_id == page_id {
                        continue;
                    }
                    match entry {
                        PageAnimationEntry::Ready(anim) => anim.pending_render = None,
                        PageAnimationEntry::Streaming(anim) => anim.pending_render = None,
                        _ => {}
                    }
                }
            }
            let queued = if let Some(worker) = self.ensure_animation_worker() {
                worker.set_generation(generation);
                let effects_revision = if bump_revision {
                    worker.bump_effects_revision()
                } else {
                    worker.current_effects_revision()
                };
                worker.enqueue_render_frame(
                    generation,
                    effects_revision,
                    page_id,
                    decode_key,
                    frame_index,
                    pixels,
                    width,
                    height,
                    effects,
                    max_side,
                    downscale_filter,
                )
            } else {
                false
            };
            if !queued {
                self.discard_stopped_animation_worker();
                match self.session.animations.entries.get_mut(&page_id) {
                    Some(PageAnimationEntry::Ready(anim)) => anim.pending_render = None,
                    Some(PageAnimationEntry::Streaming(anim)) => anim.pending_render = None,
                    _ => {}
                }
            }
        }

        let (texture, original_width, original_height) =
            match self.session.animations.entries.get(&page_id)? {
                PageAnimationEntry::Ready(anim) => (
                    anim.texture.clone()?,
                    anim.data.original_width,
                    anim.data.original_height,
                ),
                PageAnimationEntry::Streaming(anim) => (
                    anim.texture.clone()?,
                    anim.metadata.original_width,
                    anim.metadata.original_height,
                ),
                _ => return None,
            };
        let size = transformed_page_size(
            original_width as f32,
            original_height as f32,
            effects.transform,
        );
        Some(PageVisual::Ready {
            texture,
            size,
            render_info: Some(PageRenderInfo::from_page(index, best_key, page)),
        })
    }
}

fn upload_animation_texture(
    ctx: &egui::Context,
    texture: &mut Option<TextureHandle>,
    page_id: PageId,
    image: Arc<ColorImage>,
) {
    let image_data = egui::ImageData::Color(image);
    match texture.as_mut() {
        Some(texture) => texture.set(image_data, TextureOptions::LINEAR),
        None => {
            *texture = Some(ctx.load_texture(
                format!("anim-page-{}", page_id.0),
                image_data,
                TextureOptions::LINEAR,
            ));
        }
    }
}

#[cfg(test)]
mod tests;
