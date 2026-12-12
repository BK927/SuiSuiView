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
use crate::core::worker::{
    color_image_within_texture_limit, decode_animation_frames, AnimationLoopCount,
    DecodedAnimation, PreparedPage,
};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use egui::{self, TextureHandle, TextureOptions};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const MAX_ACTIVE_ANIMATIONS: usize = 4;
const MAX_BOOK_ANIMATION_BYTES: usize = 96 * 1024 * 1024;

pub(in crate::app) struct BookAnimationState {
    pub(in crate::app) playing: bool,
    was_ticking: bool,
    entries: HashMap<PageId, PageAnimationEntry>,
}

impl Default for BookAnimationState {
    fn default() -> Self {
        Self {
            playing: true,
            was_ticking: false,
            entries: HashMap::new(),
        }
    }
}

enum PageAnimationEntry {
    Loading,
    NotAnimated,
    Ready(ActiveAnimation),
}

struct ActiveAnimation {
    data: Arc<DecodedAnimation>,
    frame_index: usize,
    completed_loops: u32,
    finished: bool,
    next_frame_at: Instant,
    texture: Option<TextureHandle>,
    uploaded_state: Option<(usize, ViewEffects, usize)>,
    last_used_pass: u64,
}

impl ActiveAnimation {
    fn new(data: Arc<DecodedAnimation>, now: Instant, pass: u64) -> Self {
        let delay = data
            .frames
            .first()
            .map_or(Duration::from_millis(100), |frame| frame.delay);
        Self {
            data,
            frame_index: 0,
            completed_loops: 0,
            finished: false,
            next_frame_at: now + delay,
            texture: None,
            uploaded_state: None,
            last_used_pass: pass,
        }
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
        source: SharedSource,
        page_index: usize,
        target_long_edge: u32,
    },
    Sync(Sender<()>),
}

struct AnimationEvent {
    generation: u64,
    page_id: PageId,
    decoded: Option<Arc<DecodedAnimation>>,
}

pub(in crate::app) struct AnimationWorker {
    tx: Sender<AnimationCommand>,
    rx: Receiver<AnimationEvent>,
    generation: Arc<AtomicU64>,
}

impl AnimationWorker {
    fn new(ctx: egui::Context, initial_generation: u64) -> Self {
        let (tx, command_rx) = unbounded::<AnimationCommand>();
        let (event_tx, rx) = unbounded::<AnimationEvent>();
        let generation = Arc::new(AtomicU64::new(initial_generation));
        let worker_generation = generation.clone();

        let _ = thread::Builder::new()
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
                            source,
                            page_index,
                            target_long_edge,
                        } => {
                            if generation != worker_generation.load(Ordering::Acquire) {
                                continue;
                            }
                            let decoded = source
                                .read_page(page_index)
                                .ok()
                                .and_then(|bytes| {
                                    if generation != worker_generation.load(Ordering::Acquire) {
                                        return None;
                                    }
                                    decode_animation_frames(&bytes, target_long_edge).ok().flatten()
                                })
                                .map(Arc::new);
                            if generation != worker_generation.load(Ordering::Acquire) {
                                continue;
                            }
                            if event_tx
                                .send(AnimationEvent {
                                    generation,
                                    page_id,
                                    decoded,
                                })
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    }
                }
            });

        Self { tx, rx, generation }
    }

    fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }

    fn enqueue(
        &self,
        generation: u64,
        page_id: PageId,
        source: SharedSource,
        page_index: usize,
        target_long_edge: u32,
    ) {
        let _ = self.tx.send(AnimationCommand::Load {
            generation,
            page_id,
            source,
            page_index,
            target_long_edge,
        });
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
                Some(PageAnimationEntry::Ready(_) | PageAnimationEntry::Loading)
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

    fn drain_animation_events(&mut self, ctx: &egui::Context) {
        let events: Vec<AnimationEvent> = match self.animation_worker.as_ref() {
            Some(worker) => {
                let mut collected = Vec::new();
                while let Ok(event) = worker.rx.try_recv() {
                    collected.push(event);
                }
                collected
            }
            None => return,
        };
        if events.is_empty() {
            return;
        }
        let now = Instant::now();
        let pass = ctx.cumulative_pass_nr();
        let mut added_ready = false;
        for event in events {
            if event.generation != self.animation_generation {
                continue;
            }
            match event.decoded {
                Some(data) => {
                    self.session.animations.entries.insert(
                        event.page_id,
                        PageAnimationEntry::Ready(ActiveAnimation::new(data, now, pass)),
                    );
                    added_ready = true;
                }
                None => {
                    self.session
                        .animations
                        .entries
                        .insert(event.page_id, PageAnimationEntry::NotAnimated);
                }
            }
        }
        if added_ready {
            self.prune_animation_cache();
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
        if !self.session.animations.entries.contains_key(&page_id) {
            if let Some(source) = self.session.source.clone() {
                self.session
                    .animations
                    .entries
                    .insert(page_id, PageAnimationEntry::Loading);
                let generation = self.animation_generation;
                let worker = self
                    .animation_worker
                    .get_or_insert_with(|| AnimationWorker::new(self.egui_ctx.clone(), generation));
                worker.set_generation(generation);
                worker.enqueue(
                    generation,
                    page_id,
                    source,
                    index,
                    self.session.target_long_edge,
                );
            }
            return None;
        }

        let effects = self.display_effects();
        let max_side = ctx.input(|input| input.max_texture_side);
        let pass = ctx.cumulative_pass_nr();
        let downscale_filter = self.settings.expert_downscale.cpu.filter();
        let PageAnimationEntry::Ready(anim) = self.session.animations.entries.get_mut(&page_id)?
        else {
            return None;
        };
        anim.last_used_pass = pass;
        let frame_index = anim.frame_index.min(anim.data.frames.len().saturating_sub(1));
        let needs_upload = anim.texture.is_none()
            || anim.uploaded_state != Some((frame_index, effects, max_side));
        if needs_upload {
            let frame = &anim.data.frames[frame_index];
            let mut image = color_image_within_texture_limit(
                &frame.pixels,
                [frame.width, frame.height],
                max_side,
                downscale_filter,
            );
            if effects != ViewEffects::default() {
                image = apply_effects_to_image(&image, effects);
            }
            let image_data = egui::ImageData::Color(Arc::new(image));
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
            anim.uploaded_state = Some((frame_index, effects, max_side));
        }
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
            truncated: false,
        })
    }

    #[test]
    fn infinite_animation_loops_and_schedules_next_frame_delay() {
        let t0 = Instant::now();
        let mut anim = ActiveAnimation::new(
            synthetic_animation(&[50, 80], AnimationLoopCount::Infinite),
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
}
