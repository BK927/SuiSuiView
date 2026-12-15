//! On-demand playback for animated pages (GIF, Animated WebP, APNG).
//!
//! Static books never spawn the decode thread. When a visible `PreparedPage`
//! carries `is_animated == true`, this module decodes its frames on a
//! background worker, caches a bounded number of active animations on
//! [`super::session::ReaderSession`], advances frames only while the page is
//! visible and playback is active, and updates a single `TextureHandle`
//! in-place per animated page so GPU texture caches never churn.

use super::viewer::{PageRenderInfo, PageVisual};
use super::{PageCacheKey, SuiSuiViewApp};
use crate::core::effects::{apply_effects_to_image, transformed_page_size, ViewEffects};
use crate::core::source::{PageId, SharedSource};
use crate::core::state::CpuScaleFilter;
use crate::core::worker::{
    color_image_within_texture_limit, decode_animation_frames_until, AnimationLoopCount,
    DecodeOptions, DecodedAnimation, PagePixels, PreparedPage, MAX_ANIMATION_LONG_EDGE,
};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use egui::{self, ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, HashSet};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const MAX_ACTIVE_ANIMATIONS: usize = 4;
const MAX_BOOK_ANIMATION_BYTES: usize = 96 * 1024 * 1024;
/// Minimum target-edge increase (px) before re-decoding an already-ready
/// animation at higher resolution, avoiding churn during window resize drags.
const RELOAD_LONG_EDGE_HYSTERESIS: u32 = 128;

pub(in crate::app) struct BookAnimationState {
    pub(in crate::app) playing: bool,
    was_ticking: bool,
    last_render_effects: Option<(ViewEffects, usize)>,
    entries: HashMap<PageId, PageAnimationEntry>,
}

impl Default for BookAnimationState {
    fn default() -> Self {
        Self {
            playing: true,
            was_ticking: false,
            last_render_effects: None,
            entries: HashMap::new(),
        }
    }
}

impl BookAnimationState {
    pub(in crate::app) fn clear_entries(&mut self) {
        self.entries.clear();
        self.was_ticking = false;
        self.last_render_effects = None;
    }

    /// True while a page has an animation loading or ready, so static
    /// original-inspection texture shortcuts never freeze playback on frame 0.
    pub(in crate::app) fn is_tracked(&self, page_id: PageId) -> bool {
        matches!(
            self.entries.get(&page_id),
            Some(PageAnimationEntry::Loading(_) | PageAnimationEntry::Ready(_))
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
            target_long_edge: requested_long_edge
                .min(natural_long_edge)
                .clamp(256, MAX_ANIMATION_LONG_EDGE),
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
}

enum PageAnimationEntry {
    Loading(AnimationDecodeKey),
    NotAnimated,
    Ready(ActiveAnimation),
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
            pending_reload: None,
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
    /// metadata settings, not already requested, and not covered by an
    /// upgrade that already failed (which would fail again on every pass).
    fn wants_reload(&self, needed: AnimationDecodeKey) -> bool {
        self.decode_key.needs_reload(needed)
            && self.pending_reload != Some(needed)
            && self
                .failed_reload
                .is_none_or(|failed| failed.needs_reload(needed))
    }

    fn reload_failed(&mut self, decode_key: AnimationDecodeKey) {
        self.pending_reload = None;
        self.failed_reload = Some(decode_key);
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
            let next = self.frame_index + 1;
            if next < self.data.frames.len() {
                self.frame_index = next;
                self.next_frame_at = now + self.current_delay();
            } else {
                self.completed_loops = self.completed_loops.saturating_add(1);
                match self.data.loop_count {
                    AnimationLoopCount::Infinite => {
                        self.frame_index = 0;
                        self.next_frame_at = now + self.current_delay();
                    }
                    AnimationLoopCount::Finite(max_loops) => {
                        if self.completed_loops >= max_loops {
                            self.finished = true;
                            return None;
                        }
                        self.frame_index = 0;
                        self.next_frame_at = now + self.current_delay();
                    }
                }
            }
        }
        Some(
            self.next_frame_at
                .saturating_duration_since(now)
                .max(Duration::from_millis(4)),
        )
    }
}

enum AnimationCommand {
    Load {
        generation: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        source: SharedSource,
        page_index: usize,
        decode_options: DecodeOptions,
    },
    RenderFrame {
        generation: u64,
        effects_revision: u64,
        page_id: PageId,
        frame_index: usize,
        pixels: PagePixels,
        width: usize,
        height: usize,
        effects: ViewEffects,
        max_side: usize,
        downscale_filter: CpuScaleFilter,
    },
    Sync(Sender<()>),
}

enum AnimationEvent {
    Loaded {
        generation: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        decoded: Option<Arc<DecodedAnimation>>,
    },
    FrameRendered {
        generation: u64,
        effects_revision: u64,
        page_id: PageId,
        frame_index: usize,
        effects: ViewEffects,
        max_side: usize,
        image: Arc<ColorImage>,
    },
}

pub(in crate::app) struct AnimationWorker {
    tx: Sender<AnimationCommand>,
    rx: Receiver<AnimationEvent>,
    generation: Arc<AtomicU64>,
    effects_revision: Arc<AtomicU64>,
}

impl AnimationWorker {
    fn try_new(ctx: egui::Context, initial_generation: u64) -> Option<Self> {
        let (tx, command_rx) = unbounded::<AnimationCommand>();
        let (event_tx, rx) = unbounded::<AnimationEvent>();
        let generation = Arc::new(AtomicU64::new(initial_generation));
        let effects_revision = Arc::new(AtomicU64::new(0));
        let worker_generation = generation.clone();
        let worker_effects_revision = effects_revision.clone();

        thread::Builder::new()
            .name("suisuiview-anim".to_owned())
            .spawn(move || {
                while let Ok(command) = command_rx.recv() {
                    match command {
                        AnimationCommand::Sync(done) => {
                            let _ = done.send(());
                        }
                        AnimationCommand::Load {
                            generation,
                            page_id,
                            decode_key,
                            source,
                            page_index,
                            decode_options,
                        } => {
                            let cancelled =
                                || generation != worker_generation.load(Ordering::Acquire);
                            if cancelled() {
                                continue;
                            }
                            // A reader or decoder panic on one malformed file
                            // reports "not animated" instead of ending this
                            // thread, and with it playback for the session.
                            let decoded = panic::catch_unwind(AssertUnwindSafe(move || {
                                let bytes = source.read_page(page_index).ok();
                                // Decoding needs only the bytes: let go of the
                                // book now, so an open archive's file handle is
                                // not held (and the file kept undeletable) for
                                // the whole decode.
                                drop(source);
                                let bytes = bytes?;
                                if cancelled() {
                                    return None;
                                }
                                decode_animation_frames_until(
                                    &bytes,
                                    decode_key.target_long_edge,
                                    decode_options,
                                    &cancelled,
                                )
                                .ok()
                                .flatten()
                            }))
                            .unwrap_or(None)
                            .map(Arc::new);
                            if generation != worker_generation.load(Ordering::Acquire) {
                                continue;
                            }
                            if event_tx
                                .send(AnimationEvent::Loaded {
                                    generation,
                                    page_id,
                                    decode_key,
                                    decoded,
                                })
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                        }
                        AnimationCommand::RenderFrame {
                            generation,
                            effects_revision,
                            page_id,
                            frame_index,
                            pixels,
                            width,
                            height,
                            effects,
                            max_side,
                            downscale_filter,
                        } => {
                            if generation != worker_generation.load(Ordering::Acquire)
                                || effects_revision
                                    != worker_effects_revision.load(Ordering::Acquire)
                            {
                                continue;
                            }
                            let Ok(image) = panic::catch_unwind(AssertUnwindSafe(|| {
                                let image = color_image_within_texture_limit(
                                    &pixels,
                                    [width, height],
                                    max_side,
                                    downscale_filter,
                                );
                                if effects != ViewEffects::default() {
                                    apply_effects_to_image(&image, effects)
                                } else {
                                    image
                                }
                            })) else {
                                continue;
                            };
                            if generation != worker_generation.load(Ordering::Acquire)
                                || effects_revision
                                    != worker_effects_revision.load(Ordering::Acquire)
                            {
                                continue;
                            }
                            if event_tx
                                .send(AnimationEvent::FrameRendered {
                                    generation,
                                    effects_revision,
                                    page_id,
                                    frame_index,
                                    effects,
                                    max_side,
                                    image: Arc::new(image),
                                })
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    }
                }
            })
            .ok()?;

        Some(Self {
            tx,
            rx,
            generation,
            effects_revision,
        })
    }

    fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }

    fn current_effects_revision(&self) -> u64 {
        self.effects_revision.load(Ordering::Acquire)
    }

    fn bump_effects_revision(&self) -> u64 {
        self.effects_revision
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
    }

    fn enqueue_load(
        &self,
        generation: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        source: SharedSource,
        page_index: usize,
        decode_options: DecodeOptions,
    ) -> bool {
        self.tx
            .send(AnimationCommand::Load {
                generation,
                page_id,
                decode_key,
                source,
                page_index,
                decode_options,
            })
            .is_ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_render_frame(
        &self,
        generation: u64,
        effects_revision: u64,
        page_id: PageId,
        frame_index: usize,
        pixels: PagePixels,
        width: usize,
        height: usize,
        effects: ViewEffects,
        max_side: usize,
        downscale_filter: CpuScaleFilter,
    ) -> bool {
        self.tx
            .send(AnimationCommand::RenderFrame {
                generation,
                effects_revision,
                page_id,
                frame_index,
                pixels,
                width,
                height,
                effects,
                max_side,
                downscale_filter,
            })
            .is_ok()
    }

    fn cancel_blocking(&self, next_generation: u64) {
        self.set_generation(next_generation);
        let (done_tx, done_rx) = bounded(1);
        if self.tx.send(AnimationCommand::Sync(done_tx)).is_ok() {
            let _ = done_rx.recv_timeout(Duration::from_millis(200));
        }
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn bump_animation_generation(&mut self) {
        self.animation_generation = self.animation_generation.wrapping_add(1);
        if let Some(worker) = self.animation_worker.as_ref() {
            worker.set_generation(self.animation_generation);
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
            for entry in self.session.animations.entries.values_mut() {
                if let PageAnimationEntry::Ready(anim) = entry {
                    if anim.finished {
                        anim.frame_index = 0;
                        anim.completed_loops = 0;
                        anim.finished = false;
                    }
                    anim.next_frame_at = now + anim.current_delay();
                }
            }
            self.notify(i18n.text("status.animation_playing"));
        } else {
            self.notify(i18n.text("status.animation_paused"));
        }
        self.egui_ctx.request_repaint();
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
                Some(PageAnimationEntry::Ready(_) | PageAnimationEntry::Loading(_))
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

    pub(in crate::app) fn drive_animations(&mut self, ctx: &egui::Context) {
        self.drain_animation_events(ctx);
        if self.session.animations.entries.is_empty() {
            self.session.animations.was_ticking = false;
            return;
        }
        let visible_ids: Vec<PageId> = self
            .session
            .source
            .as_ref()
            .map(|source| {
                self.visible_page_indices()
                    .into_iter()
                    .filter_map(|index| source.page_id(index))
                    .collect()
            })
            .unwrap_or_default();

        let can_tick = self.session.animations.playing
            && !self.session.overview.is_open()
            && !self.delete_in_progress()
            && self.session.pending_delete_dialog.is_none()
            && !self.settings_open
            && !self.about_open
            && ctx.input(|input| input.focused);

        let now = Instant::now();
        let resumed = can_tick && !self.session.animations.was_ticking;
        self.session.animations.was_ticking = can_tick;
        if !can_tick {
            return;
        }

        let mut min_wait: Option<Duration> = None;
        for page_id in visible_ids {
            if let Some(PageAnimationEntry::Ready(anim)) =
                self.session.animations.entries.get_mut(&page_id)
            {
                if resumed && !anim.finished {
                    anim.next_frame_at = now + anim.current_delay();
                }
                if let Some(wait) = anim.tick(now) {
                    min_wait = Some(min_wait.map_or(wait, |prev| prev.min(wait)));
                }
            }
        }
        if let Some(wait) = min_wait {
            ctx.request_repaint_after(wait);
        }
    }

    fn ensure_animation_worker(&mut self) -> Option<&AnimationWorker> {
        if self.animation_worker.is_none() {
            self.animation_worker =
                AnimationWorker::try_new(self.egui_ctx.clone(), self.animation_generation);
        }
        self.animation_worker.as_ref()
    }

    /// A send fails only when the worker thread has ended; drop it so the next
    /// request starts a fresh one instead of failing for the whole session,
    /// and ask again for whatever the stopped thread left unanswered.
    fn discard_stopped_animation_worker(&mut self) {
        self.animation_worker = None;
        let entries = &mut self.session.animations.entries;
        entries.retain(|_, entry| !matches!(entry, PageAnimationEntry::Loading(_)));
        for entry in entries.values_mut() {
            if let PageAnimationEntry::Ready(anim) = entry {
                anim.pending_reload = None;
                anim.pending_render = None;
            }
        }
    }

    fn drain_animation_events(&mut self, ctx: &egui::Context) {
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
                            let entry = match self.session.animations.entries.remove(&page_id) {
                                Some(PageAnimationEntry::Ready(existing)) => {
                                    PageAnimationEntry::Ready(existing.upgraded(data, decode_key))
                                }
                                _ => PageAnimationEntry::Ready(ActiveAnimation::new(
                                    data, decode_key, now, pass,
                                )),
                            };
                            self.session.animations.entries.insert(page_id, entry);
                            added_ready = true;
                        }
                        None => match self.session.animations.entries.get_mut(&page_id) {
                            Some(PageAnimationEntry::Ready(existing)) => {
                                existing.reload_failed(decode_key);
                            }
                            _ => {
                                self.session
                                    .animations
                                    .entries
                                    .insert(page_id, PageAnimationEntry::NotAnimated);
                            }
                        },
                    }
                }
                AnimationEvent::FrameRendered {
                    generation,
                    effects_revision,
                    page_id,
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
                    let Some(PageAnimationEntry::Ready(anim)) =
                        self.session.animations.entries.get_mut(&page_id)
                    else {
                        continue;
                    };
                    if anim.pending_render == Some((frame_index, effects, max_side)) {
                        anim.pending_render = None;
                    }
                    if effects != current_effects || max_side != current_max_side {
                        continue;
                    }
                    upload_animation_texture(ctx, anim, page_id, image);
                    anim.uploaded_state = Some((frame_index, effects, max_side));
                    uploaded_frame = true;
                }
            }
        }
        if added_ready {
            self.prune_animation_cache();
        }
        if added_ready || uploaded_frame {
            ctx.request_repaint();
        }
    }

    fn prune_animation_cache(&mut self) {
        let visible: HashSet<PageId> = self
            .session
            .source
            .as_ref()
            .map(|source| {
                self.visible_page_indices()
                    .into_iter()
                    .filter_map(|index| source.page_id(index))
                    .collect()
            })
            .unwrap_or_default();

        loop {
            let (ready_count, total_bytes) = self.session.animations.entries.values().fold(
                (0usize, 0usize),
                |(count, bytes), entry| match entry {
                    PageAnimationEntry::Ready(anim) => {
                        (count + 1, bytes.saturating_add(anim.data.total_bytes))
                    }
                    _ => (count, bytes),
                },
            );
            if ready_count <= MAX_ACTIVE_ANIMATIONS && total_bytes <= MAX_BOOK_ANIMATION_BYTES {
                break;
            }
            let victim = self
                .session
                .animations
                .entries
                .iter()
                .filter_map(|(&page_id, entry)| match entry {
                    PageAnimationEntry::Ready(anim) if !visible.contains(&page_id) => {
                        Some((page_id, anim.last_used_pass))
                    }
                    _ => None,
                })
                .min_by_key(|(_, pass)| *pass)
                .map(|(page_id, _)| page_id);
            let Some(victim) = victim else {
                break;
            };
            self.session.animations.entries.remove(&victim);
        }
    }

    pub(in crate::app) fn retain_animations_for_source(&mut self, source: &dyn crate::core::source::BookSource) {
        self.session
            .animations
            .entries
            .retain(|page_id, _| source.page_index_for_id(*page_id).is_some());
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
            Some(PageAnimationEntry::Ready(_)) => false,
        };
        if initial_load_needed {
            if let Some(source) = self.session.source.clone() {
                let generation = self.animation_generation;
                if let Some(worker) = self.ensure_animation_worker() {
                    worker.set_generation(generation);
                    if worker.enqueue_load(
                        generation,
                        page_id,
                        needed_key,
                        source,
                        index,
                        decode_options,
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
            Some(PageAnimationEntry::Ready(_))
        ) {
            return None;
        }

        // If the window grew or zoom increased substantially, reload higher-res
        // frames in the background while keeping the current playback smooth.
        let upgrade_needed = match self.session.animations.entries.get(&page_id) {
            Some(PageAnimationEntry::Ready(anim)) => anim.wants_reload(needed_key),
            _ => false,
        };
        if upgrade_needed {
            if let Some(source) = self.session.source.clone() {
                let generation = self.animation_generation;
                if let Some(worker) = self.ensure_animation_worker() {
                    worker.set_generation(generation);
                    if worker.enqueue_load(
                        generation,
                        page_id,
                        needed_key,
                        source,
                        index,
                        decode_options,
                    ) {
                        if let Some(PageAnimationEntry::Ready(anim)) =
                            self.session.animations.entries.get_mut(&page_id)
                        {
                            anim.pending_reload = Some(needed_key);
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
                frame_index: usize,
                pixels: PagePixels,
                width: usize,
                height: usize,
            },
        }

        let action = {
            let PageAnimationEntry::Ready(anim) =
                self.session.animations.entries.get_mut(&page_id)?
            else {
                return None;
            };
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
                    upload_animation_texture(ctx, anim, page_id, Arc::new(image));
                    anim.uploaded_state = Some((frame_index, effects, max_side));
                    anim.pending_render = None;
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
                    frame_index,
                    pixels,
                    width,
                    height,
                }
            } else {
                UploadAction::Ready
            }
        };

        if let UploadAction::OffThread {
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
                if let Some(PageAnimationEntry::Ready(anim)) =
                    self.session.animations.entries.get_mut(&page_id)
                {
                    anim.pending_render = None;
                }
            }
        }

        let PageAnimationEntry::Ready(anim) = self.session.animations.entries.get(&page_id)? else {
            return None;
        };
        let texture = anim.texture.clone()?;
        let size = transformed_page_size(
            anim.data.original_width as f32,
            anim.data.original_height as f32,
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
    anim: &mut ActiveAnimation,
    page_id: PageId,
    image: Arc<ColorImage>,
) {
    let image_data = egui::ImageData::Color(image);
    match anim.texture.as_mut() {
        Some(texture) => texture.set(image_data, TextureOptions::LINEAR),
        None => {
            anim.texture = Some(ctx.load_texture(
                format!("anim-page-{}", page_id.0),
                image_data,
                TextureOptions::LINEAR,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::worker::{AnimatedFormat, AnimatedFrame, PagePixels};

    fn synthetic_animation(delays_ms: &[u64], loop_count: AnimationLoopCount) -> Arc<DecodedAnimation> {
        let frames: Vec<AnimatedFrame> = delays_ms
            .iter()
            .enumerate()
            .map(|(i, &ms)| AnimatedFrame {
                pixels: PagePixels::Rgba(Arc::new(vec![i as u8; 16])),
                width: 2,
                height: 2,
                delay: Duration::from_millis(ms),
            })
            .collect();
        let total_bytes = frames.len() * 16;
        Arc::new(DecodedAnimation {
            format: AnimatedFormat::Gif,
            original_width: 2,
            original_height: 2,
            frames,
            loop_count,
            total_bytes,
        })
    }

    fn test_decode_key() -> AnimationDecodeKey {
        AnimationDecodeKey {
            target_long_edge: 1024,
            apply_exif_orientation: true,
            apply_embedded_icc: true,
        }
    }

    #[test]
    fn infinite_animation_loops_and_schedules_next_frame_delay() {
        let t0 = Instant::now();
        let mut anim = ActiveAnimation::new(
            synthetic_animation(&[50, 80], AnimationLoopCount::Infinite),
            test_decode_key(),
            t0,
            1,
        );
        assert_eq!(anim.frame_index, 0);
        // Before frame 0 expires: stay on frame 0 and wait.
        let wait = anim.tick(t0 + Duration::from_millis(20)).unwrap();
        assert_eq!(anim.frame_index, 0);
        assert!(wait <= Duration::from_millis(30));

        // After 50ms: advance to frame 1 (delay 80ms).
        let wait = anim.tick(t0 + Duration::from_millis(55)).unwrap();
        assert_eq!(anim.frame_index, 1);
        assert_eq!(wait, Duration::from_millis(80));

        // After another 80ms: wrap back to frame 0.
        let wait = anim.tick(t0 + Duration::from_millis(140)).unwrap();
        assert_eq!(anim.frame_index, 0);
        assert_eq!(wait, Duration::from_millis(50));
    }

    #[test]
    fn finite_animation_stops_on_last_frame_after_loop_limit() {
        let t0 = Instant::now();
        let mut anim = ActiveAnimation::new(
            synthetic_animation(&[40, 40], AnimationLoopCount::Finite(1)),
            test_decode_key(),
            t0,
            1,
        );
        assert!(anim.tick(t0 + Duration::from_millis(45)).is_some());
        assert_eq!(anim.frame_index, 1);
        assert!(!anim.finished);

        assert!(anim.tick(t0 + Duration::from_millis(90)).is_none());
        assert_eq!(anim.frame_index, 1);
        assert!(anim.finished);
    }

    struct OnePageBook {
        path: std::path::PathBuf,
        page: Option<Vec<u8>>,
        reads: Option<Sender<()>>,
    }

    impl crate::core::source::BookSource for OnePageBook {
        fn title(&self) -> &str {
            "book"
        }
        fn source_path(&self) -> &std::path::Path {
            &self.path
        }
        fn book_id(&self) -> &str {
            "animation-worker-test"
        }
        fn page_count(&self) -> usize {
            1
        }
        fn page_name(&self, _index: usize) -> Option<&str> {
            Some("page.gif")
        }
        fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
            if let Some(reads) = &self.reads {
                let _ = reads.send(());
            }
            match &self.page {
                Some(bytes) => Ok(bytes.clone()),
                None => panic!("synthetic page reader panic"),
            }
        }
    }

    /// Hundreds of 1x1 frames on a 1024x1024 canvas: tiny to build, but each
    /// frame decodes and resizes the whole canvas, so decoding takes seconds.
    fn slow_to_decode_gif() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let palette = [255, 0, 0, 0, 0, 255];
            let mut encoder = gif::Encoder::new(&mut bytes, 1024, 1024, &palette).unwrap();
            for i in 0..400u16 {
                let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![1], None);
                frame.left = i;
                encoder.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    fn two_frame_gif() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let palette = [255, 0, 0, 0, 0, 255];
            let mut encoder = gif::Encoder::new(&mut bytes, 4, 4, &palette).unwrap();
            for i in 0..2u8 {
                let frame = gif::Frame::from_indexed_pixels(4, 4, vec![i; 16], None);
                encoder.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    fn next_loaded(worker: &AnimationWorker) -> (PageId, Option<Arc<DecodedAnimation>>) {
        match worker
            .rx
            .recv_timeout(Duration::from_secs(20))
            .expect("animation worker answered")
        {
            AnimationEvent::Loaded {
                page_id, decoded, ..
            } => (page_id, decoded),
            AnimationEvent::FrameRendered { .. } => panic!("expected a load result"),
        }
    }

    #[test]
    fn worker_survives_a_panicking_page_and_keeps_serving() {
        let worker = AnimationWorker::try_new(egui::Context::default(), 1).expect("spawn worker");
        let book = |page| -> SharedSource {
            Arc::new(OnePageBook {
                path: std::path::PathBuf::from("book.cbz"),
                page,
                reads: None,
            })
        };

        assert!(worker.enqueue_load(
            1,
            PageId(0),
            test_decode_key(),
            book(None),
            0,
            DecodeOptions::default(),
        ));
        let (page_id, decoded) = next_loaded(&worker);
        assert_eq!(page_id, PageId(0));
        assert!(decoded.is_none());

        assert!(worker.enqueue_load(
            1,
            PageId(1),
            test_decode_key(),
            book(Some(two_frame_gif())),
            0,
            DecodeOptions::default(),
        ));
        let (page_id, decoded) = next_loaded(&worker);
        assert_eq!(page_id, PageId(1));
        assert_eq!(decoded.expect("animation decoded").frames.len(), 2);
    }

    #[test]
    fn worker_releases_the_book_while_decoding_and_stops_when_cancelled() {
        let worker = AnimationWorker::try_new(egui::Context::default(), 1).expect("spawn worker");
        let (reads_tx, reads_rx) = unbounded();
        let book: SharedSource = Arc::new(OnePageBook {
            path: std::path::PathBuf::from("book.cbz"),
            page: Some(slow_to_decode_gif()),
            reads: Some(reads_tx),
        });
        let book_alive = Arc::downgrade(&book);
        assert!(worker.enqueue_load(
            1,
            PageId(0),
            test_decode_key(),
            book,
            0,
            DecodeOptions::default(),
        ));
        reads_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("worker read the page");

        // The decode is under way, but the book (an open archive's file
        // handle, in the app) is no longer held.
        let released_by = Instant::now() + Duration::from_secs(1);
        while book_alive.upgrade().is_some() {
            assert!(Instant::now() < released_by, "worker held the book");
            thread::sleep(Duration::from_millis(1));
        }

        // A new generation stops the decode within a frame.
        worker.set_generation(2);
        let (done_tx, done_rx) = bounded(1);
        assert!(worker.tx.send(AnimationCommand::Sync(done_tx)).is_ok());
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("cancelled decode stopped");
        assert!(worker.rx.try_recv().is_err(), "a cancelled load reported");
    }

    #[test]
    fn failed_resolution_upgrade_is_not_requested_again() {
        let small = AnimationDecodeKey {
            target_long_edge: 600,
            ..test_decode_key()
        };
        let large = AnimationDecodeKey {
            target_long_edge: 1600,
            ..small
        };
        let mut anim = ActiveAnimation::new(
            synthetic_animation(&[50, 50], AnimationLoopCount::Infinite),
            small,
            Instant::now(),
            1,
        );
        assert!(anim.wants_reload(large));
        anim.pending_reload = Some(large);
        assert!(!anim.wants_reload(large));

        anim.reload_failed(large);
        assert!(!anim.wants_reload(large));
        assert!(!anim.wants_reload(AnimationDecodeKey {
            target_long_edge: 1650,
            ..large
        }));
        // Much larger or other metadata settings may still succeed.
        assert!(anim.wants_reload(AnimationDecodeKey {
            target_long_edge: 2048,
            ..large
        }));
        assert!(anim.wants_reload(AnimationDecodeKey {
            apply_embedded_icc: false,
            ..large
        }));
    }

    #[test]
    fn decode_key_reloads_when_resolution_or_metadata_settings_change() {
        let small = AnimationDecodeKey {
            target_long_edge: 600,
            apply_exif_orientation: true,
            apply_embedded_icc: true,
        };
        let slight_resize = AnimationDecodeKey {
            target_long_edge: 680,
            ..small
        };
        let maximized = AnimationDecodeKey {
            target_long_edge: 1600,
            ..small
        };
        let exif_toggled = AnimationDecodeKey {
            apply_exif_orientation: false,
            ..small
        };
        assert!(!small.needs_reload(slight_resize));
        assert!(small.needs_reload(maximized));
        assert!(small.needs_reload(exif_toggled));
    }
}
