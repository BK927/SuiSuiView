//! On-demand playback for animated pages (GIF, Animated WebP, APNG).
//!
//! Static books never spawn the decode thread. When a visible `PreparedPage`
//! carries `is_animated == true`, this module decodes its frames on a
//! background worker, caches a bounded number of active animations on
//! [`super::session::ReaderSession`], advances frames only while the page is
//! visible and playback is active, and updates a single `TextureHandle`
//! in-place per animated page so GPU texture caches never churn.

use super::viewer::{PageRenderInfo, PageVisual, TRANSITION_MS};
use super::{PageCacheKey, SuiSuiViewApp};
use crate::core::effects::{apply_effects_to_image, transformed_page_size, ViewEffects};
use crate::core::source::{PageId, SharedSource};
use crate::core::state::CpuScaleFilter;
use crate::core::worker::{
    color_image_within_texture_limit, plan_animation, AnimatedFrame, AnimationLoopCount,
    AnimationPlan, AnimationStream, DecodeOptions, DecodedAnimation, PageError, PagePixels,
    PreparedPage,
};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use egui::{self, ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, VecDeque};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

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

/// Rebuild a stream's decoder. A decoder panic on a malformed file counts as
/// a failed restart: it ends that stream only, never the worker thread.
fn restart_guarded(restart: impl FnOnce() -> Result<(), PageError>) -> bool {
    panic::catch_unwind(AssertUnwindSafe(restart)).is_ok_and(|result| result.is_ok())
}

/// What a decode request carries besides what to decode.
#[derive(Clone, Default)]
struct LoadTicket {
    /// Raised when the page leaves the screen: the request is then dropped
    /// unanswered. Without it, flipping through animated pages made the page
    /// one stops on wait for a full decode of every page passed.
    cancel: Arc<AtomicBool>,
    /// The frame on screen (counted over all loops) when playback is paused
    /// or over. A stream then starts there and delivers that frame at once,
    /// so zooming into a paused animation keeps the picture.
    resume_at: Option<usize>,
}

/// Decode a fresh stream up to frame `skip` of its first pass and return that
/// frame with its index, or the last one before it if the file has fewer.
fn decode_up_to(
    stream: &mut AnimationStream,
    skip: usize,
    is_cancelled: &dyn Fn() -> bool,
) -> Option<(usize, AnimatedFrame)> {
    let mut reached = None;
    for index in 0..=skip {
        if is_cancelled() {
            return None;
        }
        match panic::catch_unwind(AssertUnwindSafe(|| stream.next_frame())) {
            Ok(Ok(Some(frame))) => reached = Some((index, frame)),
            _ => break,
        }
    }
    reached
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StreamMetadata {
    frame_width: usize,
    frame_height: usize,
    original_width: usize,
    original_height: usize,
    loop_count: AnimationLoopCount,
    declared_frame_count: usize,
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

enum AnimationCommand {
    Load {
        generation: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        source: SharedSource,
        page_index: usize,
        decode_options: DecodeOptions,
        ticket: LoadTicket,
    },
    RenderFrame {
        generation: u64,
        effects_revision: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        frame_index: usize,
        pixels: PagePixels,
        width: usize,
        height: usize,
        effects: ViewEffects,
        max_side: usize,
        downscale_filter: CpuScaleFilter,
    },
    StreamCredit {
        generation: u64,
        stream_id: u64,
    },
    SetStreamPlayback {
        active: bool,
    },
    /// Drops `stream_id` only: an upgrade load queued earlier may already
    /// have replaced it with a newer stream for the same page.
    DropStream {
        generation: u64,
        page_id: PageId,
        stream_id: u64,
    },
    RestartStream {
        generation: u64,
        stream_id: u64,
    },
    DropStaleStreams,
    Sync(Sender<()>),
}

enum AnimationEvent {
    Loaded {
        generation: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        decoded: Option<Arc<DecodedAnimation>>,
    },
    StreamLoaded {
        generation: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        stream_id: u64,
        metadata: StreamMetadata,
        /// It starts at the frame its request was paused on.
        resumed: bool,
    },
    StreamFrame {
        generation: u64,
        page_id: PageId,
        stream_id: u64,
        sequence: usize,
        frame: AnimatedFrame,
    },
    StreamEnded {
        generation: u64,
        page_id: PageId,
        stream_id: u64,
    },
    FrameRendered {
        generation: u64,
        effects_revision: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        frame_index: usize,
        effects: ViewEffects,
        max_side: usize,
        image: Arc<ColorImage>,
    },
    /// Rendering a frame panicked: the app stops waiting for it.
    FrameRenderFailed {
        generation: u64,
        effects_revision: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        frame_index: usize,
        effects: ViewEffects,
        max_side: usize,
    },
}

struct WorkerStream {
    generation: u64,
    page_id: PageId,
    stream_id: u64,
    stream: AnimationStream,
    loop_count: AnimationLoopCount,
    next_sequence: usize,
    frames_in_pass: usize,
    completed_loops: u32,
    in_flight: usize,
    finished: bool,
    last_served: u64,
}

enum DecodeStep {
    Event(AnimationEvent),
    Restarted,
    Idle,
}

struct WorkerState {
    ctx: egui::Context,
    event_tx: Sender<AnimationEvent>,
    generation: Arc<AtomicU64>,
    effects_revision: Arc<AtomicU64>,
    all_frames_allowance: usize,
    streams: HashMap<PageId, WorkerStream>,
    next_stream_id: u64,
    playback_active: bool,
    frames_served: u64,
}

impl WorkerState {
    fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn drop_stale_streams(&mut self) {
        let current = self.current_generation();
        self.streams
            .retain(|_, stream| stream.generation == current);
    }

    fn send_event(&self, event: AnimationEvent) -> bool {
        if self.event_tx.send(event).is_err() {
            return false;
        }
        self.ctx.request_repaint();
        true
    }

    fn run(mut self, command_rx: Receiver<AnimationCommand>) {
        loop {
            self.drop_stale_streams();
            while let Ok(command) = command_rx.try_recv() {
                if !self.handle_command(command) {
                    return;
                }
                self.drop_stale_streams();
            }
            if self.playback_active {
                match self.decode_one_frame() {
                    DecodeStep::Event(event) => {
                        if !self.send_event(event) {
                            return;
                        }
                        continue;
                    }
                    DecodeStep::Restarted => continue,
                    DecodeStep::Idle => {}
                }
            }
            match command_rx.recv() {
                Ok(command) => {
                    if !self.handle_command(command) {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }

    fn decode_one_frame(&mut self) -> DecodeStep {
        // With two streams on screen, the one that is behind goes first, then
        // the one that waited longer. A fixed order let a slow stream, which
        // never gets ahead, keep the other on its first frame for good.
        let next = self
            .streams
            .iter()
            .filter(|(_, stream)| !stream.finished && stream.in_flight < STREAM_FRAMES_AHEAD)
            .min_by_key(|(_, stream)| (stream.in_flight, stream.last_served))
            .map(|(page_id, _)| *page_id);
        self.frames_served = self.frames_served.wrapping_add(1);
        if let Some(stream) = next.and_then(|page_id| self.streams.get_mut(&page_id)) {
            stream.last_served = self.frames_served;
            // A decoder panic on one malformed file ends that stream only,
            // never this thread (and with it playback for the session).
            let next = panic::catch_unwind(AssertUnwindSafe(|| stream.stream.next_frame()))
                .unwrap_or(Err(PageError::DecoderPanicked));
            match next {
                Ok(Some(frame)) => {
                    let sequence = stream.next_sequence;
                    stream.next_sequence = stream.next_sequence.wrapping_add(1);
                    stream.frames_in_pass += 1;
                    stream.in_flight += 1;
                    return DecodeStep::Event(AnimationEvent::StreamFrame {
                        generation: stream.generation,
                        page_id: stream.page_id,
                        stream_id: stream.stream_id,
                        sequence,
                        frame,
                    });
                }
                Ok(None) => {
                    let pass_frames = stream.frames_in_pass;
                    stream.frames_in_pass = 0;
                    stream.completed_loops = stream.completed_loops.saturating_add(1);
                    let can_continue = pass_frames > 0
                        && match stream.loop_count {
                            AnimationLoopCount::Infinite => true,
                            AnimationLoopCount::Finite(max_loops) => {
                                stream.completed_loops < max_loops
                            }
                        };
                    let restarted = can_continue && restart_guarded(|| stream.stream.restart());
                    if !restarted {
                        stream.finished = true;
                        return DecodeStep::Event(AnimationEvent::StreamEnded {
                            generation: stream.generation,
                            page_id: stream.page_id,
                            stream_id: stream.stream_id,
                        });
                    }
                    return DecodeStep::Restarted;
                }
                Err(_) => {
                    stream.finished = true;
                    return DecodeStep::Event(AnimationEvent::StreamEnded {
                        generation: stream.generation,
                        page_id: stream.page_id,
                        stream_id: stream.stream_id,
                    });
                }
            }
        }
        DecodeStep::Idle
    }

    fn handle_command(&mut self, command: AnimationCommand) -> bool {
        match command {
            AnimationCommand::Sync(done) => {
                self.drop_stale_streams();
                let _ = done.send(());
                true
            }
            AnimationCommand::DropStaleStreams => {
                self.drop_stale_streams();
                true
            }
            AnimationCommand::SetStreamPlayback { active } => {
                self.playback_active = active;
                true
            }
            AnimationCommand::DropStream {
                generation,
                page_id,
                stream_id,
            } => {
                if self.streams.get(&page_id).is_some_and(|stream| {
                    stream.generation == generation && stream.stream_id == stream_id
                }) {
                    self.streams.remove(&page_id);
                }
                true
            }
            AnimationCommand::StreamCredit {
                generation,
                stream_id,
            } => {
                if generation == self.current_generation() {
                    if let Some(stream) = self
                        .streams
                        .values_mut()
                        .find(|stream| stream.stream_id == stream_id)
                    {
                        stream.in_flight = stream.in_flight.saturating_sub(1);
                    }
                }
                true
            }
            AnimationCommand::RestartStream {
                generation,
                stream_id,
            } => {
                if generation != self.current_generation() {
                    return true;
                }
                let Some(stream) = self
                    .streams
                    .values_mut()
                    .find(|stream| stream.stream_id == stream_id)
                else {
                    return true;
                };
                let ended = if restart_guarded(|| stream.stream.restart()) {
                    stream.finished = false;
                    stream.completed_loops = 0;
                    stream.frames_in_pass = 0;
                    stream.in_flight = 0;
                    None
                } else {
                    stream.finished = true;
                    Some(AnimationEvent::StreamEnded {
                        generation: stream.generation,
                        page_id: stream.page_id,
                        stream_id: stream.stream_id,
                    })
                };
                match ended {
                    Some(event) => self.send_event(event),
                    None => true,
                }
            }
            AnimationCommand::Load {
                generation,
                page_id,
                decode_key,
                source,
                page_index,
                decode_options,
                ticket,
            } => self.handle_load(
                generation,
                page_id,
                decode_key,
                source,
                page_index,
                decode_options,
                ticket,
            ),
            AnimationCommand::RenderFrame {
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
            } => self.handle_render_frame(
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
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_load(
        &mut self,
        generation: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        source: SharedSource,
        page_index: usize,
        decode_options: DecodeOptions,
        ticket: LoadTicket,
    ) -> bool {
        let worker_generation = Arc::clone(&self.generation);
        let is_cancelled = move || {
            generation != worker_generation.load(Ordering::Acquire)
                || ticket.cancel.load(Ordering::Acquire)
        };
        if is_cancelled() {
            return true;
        }
        let allowance = self.all_frames_allowance;
        let plan = panic::catch_unwind(AssertUnwindSafe(|| {
            let bytes = source.read_page(page_index).ok();
            // Decoding needs only the bytes: let go of the book now, so an
            // open archive's file handle is not held (and the file kept
            // undeletable) for the whole decode.
            drop(source);
            let bytes = bytes?;
            if is_cancelled() {
                return None;
            }
            Some(plan_animation(
                Arc::from(bytes),
                decode_key.target_long_edge,
                decode_options,
                allowance,
                &is_cancelled,
            ))
        }))
        .ok()
        .flatten();
        if is_cancelled() {
            return true;
        }
        match plan {
            Some(Ok(AnimationPlan::AllFrames(animation))) => {
                self.streams.remove(&page_id);
                self.send_event(AnimationEvent::Loaded {
                    generation,
                    page_id,
                    decode_key,
                    decoded: Some(Arc::new(animation)),
                })
            }
            Some(Ok(AnimationPlan::Stream(mut stream))) => {
                let pass_len = stream.declared_frame_count().max(1);
                let resumed = ticket.resume_at.and_then(|position| {
                    let (index, frame) =
                        decode_up_to(&mut stream, position % pass_len, &is_cancelled)?;
                    Some((position / pass_len, index, frame))
                });
                if is_cancelled() {
                    return true;
                }
                let (completed_loops, frames_in_pass, next_sequence) = match &resumed {
                    Some((loops, index, _)) => (
                        u32::try_from(*loops).unwrap_or(u32::MAX),
                        index + 1,
                        loops.saturating_mul(pass_len).saturating_add(index + 1),
                    ),
                    None => (0, 0, 0),
                };
                let stream_id = self.next_stream_id;
                self.next_stream_id = self.next_stream_id.wrapping_add(1);
                let metadata = StreamMetadata {
                    frame_width: stream.frame_dimensions().0,
                    frame_height: stream.frame_dimensions().1,
                    original_width: stream.original_dimensions().0,
                    original_height: stream.original_dimensions().1,
                    loop_count: stream.loop_count(),
                    declared_frame_count: stream.declared_frame_count(),
                };
                let loop_count = metadata.loop_count;
                self.streams.insert(
                    page_id,
                    WorkerStream {
                        generation,
                        page_id,
                        stream_id,
                        stream,
                        loop_count,
                        next_sequence,
                        frames_in_pass,
                        completed_loops,
                        in_flight: usize::from(resumed.is_some()),
                        finished: false,
                        last_served: 0,
                    },
                );
                if !self.send_event(AnimationEvent::StreamLoaded {
                    generation,
                    page_id,
                    decode_key,
                    stream_id,
                    metadata,
                    resumed: resumed.is_some(),
                }) {
                    return false;
                }
                match resumed {
                    Some((_, _, frame)) => self.send_event(AnimationEvent::StreamFrame {
                        generation,
                        page_id,
                        stream_id,
                        sequence: next_sequence - 1,
                        frame,
                    }),
                    None => true,
                }
            }
            Some(Ok(AnimationPlan::Cancelled))
            | Some(Ok(AnimationPlan::NotAnimated))
            | Some(Err(_))
            | None => {
                // A failed upgrade leaves an existing stream (and an existing
                // all-frames animation) playing on the app side.
                self.send_event(AnimationEvent::Loaded {
                    generation,
                    page_id,
                    decode_key,
                    decoded: None,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_render_frame(
        &mut self,
        generation: u64,
        effects_revision: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        frame_index: usize,
        pixels: PagePixels,
        width: usize,
        height: usize,
        effects: ViewEffects,
        max_side: usize,
        downscale_filter: CpuScaleFilter,
    ) -> bool {
        if generation != self.current_generation()
            || effects_revision != self.effects_revision.load(Ordering::Acquire)
        {
            return true;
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
            // Answer anyway: the app waits for every render it asked for, and
            // a stream holds its next frame until this one is answered.
            return self.send_event(AnimationEvent::FrameRenderFailed {
                generation,
                effects_revision,
                page_id,
                decode_key,
                frame_index,
                effects,
                max_side,
            });
        };
        if generation != self.current_generation()
            || effects_revision != self.effects_revision.load(Ordering::Acquire)
        {
            return true;
        }
        self.send_event(AnimationEvent::FrameRendered {
            generation,
            effects_revision,
            page_id,
            decode_key,
            frame_index,
            effects,
            max_side,
            image: Arc::new(image),
        })
    }
}

pub(in crate::app) struct AnimationWorker {
    tx: Sender<AnimationCommand>,
    rx: Receiver<AnimationEvent>,
    generation: Arc<AtomicU64>,
    effects_revision: Arc<AtomicU64>,
}

impl AnimationWorker {
    fn try_new(
        ctx: egui::Context,
        initial_generation: u64,
        all_frames_allowance: usize,
    ) -> Option<Self> {
        let (tx, command_rx) = unbounded::<AnimationCommand>();
        let (event_tx, rx) = unbounded::<AnimationEvent>();
        let generation = Arc::new(AtomicU64::new(initial_generation));
        let effects_revision = Arc::new(AtomicU64::new(0));
        let worker_generation = generation.clone();
        let worker_effects_revision = effects_revision.clone();

        thread::Builder::new()
            .name("suisuiview-anim".to_owned())
            .spawn(move || {
                WorkerState {
                    ctx,
                    event_tx,
                    generation: worker_generation,
                    effects_revision: worker_effects_revision,
                    all_frames_allowance,
                    streams: HashMap::new(),
                    next_stream_id: 1,
                    playback_active: false,
                    frames_served: 0,
                }
                .run(command_rx);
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

    #[allow(clippy::too_many_arguments)]
    fn request_load(
        &self,
        generation: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
        source: SharedSource,
        page_index: usize,
        decode_options: DecodeOptions,
        ticket: LoadTicket,
    ) -> bool {
        self.tx
            .send(AnimationCommand::Load {
                generation,
                page_id,
                decode_key,
                source,
                page_index,
                decode_options,
                ticket,
            })
            .is_ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_render_frame(
        &self,
        generation: u64,
        effects_revision: u64,
        page_id: PageId,
        decode_key: AnimationDecodeKey,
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
                decode_key,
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

    fn enqueue_stream_credit(&self, generation: u64, stream_id: u64) -> bool {
        self.tx
            .send(AnimationCommand::StreamCredit {
                generation,
                stream_id,
            })
            .is_ok()
    }

    fn set_stream_playback(&self, active: bool) -> bool {
        self.tx
            .send(AnimationCommand::SetStreamPlayback { active })
            .is_ok()
    }

    fn drop_stream(&self, generation: u64, page_id: PageId, stream_id: u64) -> bool {
        self.tx
            .send(AnimationCommand::DropStream {
                generation,
                page_id,
                stream_id,
            })
            .is_ok()
    }

    fn restart_stream(&self, generation: u64, stream_id: u64) -> bool {
        self.tx
            .send(AnimationCommand::RestartStream {
                generation,
                stream_id,
            })
            .is_ok()
    }

    fn drop_stale_streams(&self) -> bool {
        self.tx.send(AnimationCommand::DropStaleStreams).is_ok()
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
mod tests {
    use super::*;
    use crate::core::worker::{AnimatedFormat, AnimatedFrame, PagePixels};

    impl AnimationWorker {
        /// A request nothing cancels, from the first frame.
        fn enqueue_load(
            &self,
            generation: u64,
            page_id: PageId,
            decode_key: AnimationDecodeKey,
            source: SharedSource,
            page_index: usize,
            decode_options: DecodeOptions,
        ) -> bool {
            self.request_load(
                generation,
                page_id,
                decode_key,
                source,
                page_index,
                decode_options,
                LoadTicket::default(),
            )
        }
    }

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

    fn synthetic_stream(
        delays_ms: &[u64],
        now: Instant,
    ) -> (StreamingAnimation, Vec<AnimatedFrame>) {
        let metadata = StreamMetadata {
            frame_width: 2,
            frame_height: 2,
            original_width: 2,
            original_height: 2,
            loop_count: AnimationLoopCount::Infinite,
            declared_frame_count: delays_ms.len(),
        };
        let anim = StreamingAnimation::new(1, test_decode_key(), metadata, now, 1, None, 1);
        let frames = synthetic_animation(delays_ms, AnimationLoopCount::Infinite)
            .frames
            .clone();
        (anim, frames)
    }

    fn gif_with_frames(delays_cs: &[u16], repeat: gif::Repeat) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let palette: Vec<u8> = (0..256u16)
                .flat_map(|index| {
                    let value = index as u8;
                    [value, value.wrapping_mul(3), value.wrapping_mul(7)]
                })
                .collect();
            let mut encoder = gif::Encoder::new(&mut bytes, 4, 4, &palette).unwrap();
            encoder.set_repeat(repeat).unwrap();
            for (index, &delay_cs) in delays_cs.iter().enumerate() {
                let color_index = index as u8;
                let mut frame = gif::Frame::from_indexed_pixels(4, 4, vec![color_index; 16], None);
                frame.delay = delay_cs;
                encoder.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    fn all_frames_of(bytes: &[u8]) -> Arc<DecodedAnimation> {
        match plan_animation(
            Arc::from(bytes),
            1024,
            DecodeOptions::default(),
            usize::MAX,
            &|| false,
        )
        .expect("plan animation")
        {
            AnimationPlan::AllFrames(animation) => Arc::new(animation),
            _ => panic!("expected an all-frames plan"),
        }
    }

    fn recv_animation_event(worker: &AnimationWorker) -> AnimationEvent {
        worker
            .rx
            .recv_timeout(Duration::from_secs(20))
            .expect("animation worker event")
    }

    fn load_streaming_worker(bytes: &[u8]) -> (AnimationWorker, PageId, u64, StreamMetadata) {
        let worker =
            AnimationWorker::try_new(egui::Context::default(), 1, 0).expect("spawn worker");
        assert!(worker.enqueue_load(
            1,
            PageId(0),
            test_decode_key(),
            Arc::new(OnePageBook {
                path: std::path::PathBuf::from("book.cbz"),
                page: Some(bytes.to_vec()),
                reads: None,
            }),
            0,
            DecodeOptions::default(),
        ));
        match recv_animation_event(&worker) {
            AnimationEvent::StreamLoaded {
                page_id,
                stream_id,
                metadata,
                ..
            } => (worker, page_id, stream_id, metadata),
            AnimationEvent::Loaded {
                decoded: Some(animation),
                ..
            } => panic!(
                "expected a stream, decoded {} frames",
                animation.frames.len()
            ),
            AnimationEvent::Loaded { .. } => panic!("expected a stream, got no animation"),
            _ => panic!("expected a stream load result"),
        }
    }

    fn push_stream_event(anim: &mut StreamingAnimation, event: AnimationEvent) {
        match event {
            AnimationEvent::StreamFrame {
                stream_id,
                sequence,
                frame,
                ..
            } if stream_id == anim.stream_id => {
                anim.queue.push_back((sequence, frame));
            }
            AnimationEvent::StreamEnded { stream_id, .. } if stream_id == anim.stream_id => {
                anim.ended = true;
            }
            _ => panic!("unexpected animation event"),
        }
    }

    fn show_streamed_frames(
        worker: &AnimationWorker,
        anim: &mut StreamingAnimation,
        target: usize,
    ) -> Vec<(usize, AnimatedFrame, Instant)> {
        let mut shown = Vec::new();
        let mut now = anim.next_frame_at;
        while shown.len() < target {
            while let Ok(event) = worker.rx.try_recv() {
                push_stream_event(anim, event);
            }
            let before = anim.current.as_ref().map(|(sequence, _)| *sequence);
            let _ = anim.tick(now);
            let after = anim.current.as_ref().map(|(sequence, _)| *sequence);
            if after != before {
                let (sequence, frame) = anim.current.clone().expect("current frame");
                assert_eq!(sequence, shown.len());
                shown.push((sequence, frame, now));
                anim.current_credited = true;
                assert!(worker.enqueue_stream_credit(1, anim.stream_id));
                if shown.len() < target {
                    while anim.queue.is_empty() && !anim.ended {
                        let event = recv_animation_event(worker);
                        push_stream_event(anim, event);
                    }
                    assert_eq!(
                        anim.next_frame_at.duration_since(now),
                        shown.last().expect("shown frame").1.delay
                    );
                    now = anim.next_frame_at;
                }
            } else if anim.queue.is_empty() && !anim.ended {
                let event = recv_animation_event(worker);
                push_stream_event(anim, event);
            } else {
                panic!("stream stalled at sequence {}", shown.len());
            }
        }
        shown
    }

    struct MultiPageBook {
        path: std::path::PathBuf,
        page_count: usize,
        bytes: Option<Vec<u8>>,
    }

    impl crate::core::source::BookSource for MultiPageBook {
        fn title(&self) -> &str {
            "book"
        }
        fn source_path(&self) -> &std::path::Path {
            &self.path
        }
        fn book_id(&self) -> &str {
            "animation-multi-page-test"
        }
        fn page_count(&self) -> usize {
            self.page_count
        }
        fn page_name(&self, index: usize) -> Option<&str> {
            (index < self.page_count).then_some("page.gif")
        }
        fn read_page(&self, index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
            self.bytes
                .clone()
                .ok_or(crate::core::source::SourceError::InvalidPage {
                    index,
                    page_count: self.page_count,
                })
        }
    }

    fn test_app_with_pages(
        page_count: usize,
        bytes: Option<Vec<u8>>,
    ) -> (SuiSuiViewApp, egui::Context, std::path::PathBuf) {
        static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "suisuiview-animation-test-{}-{serial}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = egui::Context::default();
        ctx.input_mut(|input| input.focused = true);
        let mut app = SuiSuiViewApp::new(
            crate::app::runtime::AppRuntime::new(
                ctx.clone(),
                crate::app::runtime::StartupReveal::HostManaged,
            ),
            crate::core::state::StateStore::open_in(&dir),
            None,
            None,
            None,
        );
        app.view_mode = crate::app::viewer::ViewMode::Single;
        app.session.source = Some(Arc::new(MultiPageBook {
            path: dir.join("book.cbz"),
            page_count,
            bytes,
        }));
        app.session.book_id = Some("animation-multi-page-test".to_owned());
        (app, ctx, dir)
    }

    fn prepare_animated_page(app: &mut SuiSuiViewApp, index: usize) {
        let target = app.session.target_long_edge;
        let key = app.page_key_at(index, target).expect("page key");
        app.session.decoded_pages.put(
            key,
            Arc::new(PreparedPage {
                pixels: PagePixels::Rgba(Arc::new(vec![255; 4 * 4 * 4])),
                original_width: 4,
                original_height: 4,
                display_width: 4,
                display_height: 4,
                byte_size: 4 * 4 * 4,
                target_long_edge: target,
                decode_backend: crate::core::worker::DecodeBackend::ImageCrate,
                notice: None,
                is_animated: true,
            }),
        );
    }

    fn request_animated_page(app: &mut SuiSuiViewApp, ctx: &egui::Context, index: usize) {
        let target = app.session.target_long_edge;
        let key = app.page_key_at(index, target).expect("page key");
        let page = app
            .session
            .decoded_pages
            .get(&key)
            .cloned()
            .expect("prepared page");
        let _ = app.animated_page_visual(ctx, index, key, &page);
    }

    fn wait_for_stream_readahead(
        app: &mut SuiSuiViewApp,
        ctx: &egui::Context,
        page_id: PageId,
    ) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < deadline, "stream did not fill read-ahead");
            app.drive_animations(ctx);
            if let Some(PageAnimationEntry::Streaming(anim)) =
                app.session.animations.entries.get(&page_id)
            {
                if anim.current.is_some() && anim.queue.len() + 1 == STREAM_FRAMES_AHEAD {
                    return anim.stream_id;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait until the worker has handled every command sent before this
    /// call, so the events they produce are already in its channel.
    fn sync_worker(worker: &AnimationWorker) {
        let (done_tx, done_rx) = bounded(1);
        assert!(worker.tx.send(AnimationCommand::Sync(done_tx)).is_ok());
        done_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("worker synced");
    }

    /// The decode key the app asks for when it paints prepared page `index`.
    fn needed_decode_key(app: &SuiSuiViewApp, index: usize) -> AnimationDecodeKey {
        let key = app
            .page_key_at(index, app.session.target_long_edge)
            .expect("page key");
        let page = app
            .session
            .decoded_pages
            .peek(&key)
            .cloned()
            .expect("prepared page");
        AnimationDecodeKey::for_page(app.session.target_long_edge, &page, app.decode_options())
    }

    fn ready_entry(total_bytes: usize, pass: u64) -> PageAnimationEntry {
        let mut data = (*synthetic_animation(&[50, 50], AnimationLoopCount::Infinite)).clone();
        data.total_bytes = total_bytes;
        PageAnimationEntry::Ready(ActiveAnimation::new(
            Arc::new(data),
            test_decode_key(),
            Instant::now(),
            pass,
        ))
    }

    fn outgoing_transition(
        from_indices: Vec<usize>,
        started_at: Instant,
    ) -> crate::app::viewer::Transition {
        crate::app::viewer::Transition {
            from_indices,
            target_long_edge: 1024,
            started_at,
            screen_sign: 1.0,
            style: crate::core::state::PageTransitionStyle::SlideFade,
        }
    }

    fn streaming_entry(app: &mut SuiSuiViewApp, page_id: PageId) -> &mut StreamingAnimation {
        match app.session.animations.entries.get_mut(&page_id) {
            Some(PageAnimationEntry::Streaming(anim)) => anim,
            _ => panic!("expected a streaming entry"),
        }
    }

    fn ready_entry_of(app: &SuiSuiViewApp, page_id: PageId) -> &ActiveAnimation {
        match app.session.animations.entries.get(&page_id) {
            Some(PageAnimationEntry::Ready(anim)) => anim,
            _ => panic!("expected a ready entry"),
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

        // After 50ms: advance to frame 1 (delay 80ms). The schedule runs from
        // deadlines, not from late tick times.
        let wait = anim.tick(t0 + Duration::from_millis(55)).unwrap();
        assert_eq!(anim.frame_index, 1);
        assert_eq!(wait, Duration::from_millis(75));

        // After another 80ms: wrap back to frame 0.
        let wait = anim.tick(t0 + Duration::from_millis(140)).unwrap();
        assert_eq!(anim.frame_index, 0);
        assert_eq!(wait, Duration::from_millis(40));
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

    #[test]
    fn all_frames_deadlines_do_not_drift_with_late_ticks() {
        let start = Instant::now();
        let mut anim = ActiveAnimation::new(
            synthetic_animation(&[30; 30], AnimationLoopCount::Infinite),
            test_decode_key(),
            start,
            1,
        );

        for _ in 0..29 {
            let now = anim.next_frame_at + Duration::from_millis(3);
            assert!(anim.tick(now).is_some());
        }
        assert_eq!(anim.frame_index, 29);
        assert_eq!(anim.next_frame_at, start + Duration::from_millis(30 * 30));
    }

    #[test]
    fn all_frames_resynchronise_after_long_gap() {
        let start = Instant::now();
        let mut anim = ActiveAnimation::new(
            synthetic_animation(&[30, 40, 50], AnimationLoopCount::Infinite),
            test_decode_key(),
            start,
            1,
        );

        let now = anim.next_frame_at + Duration::from_secs(2);
        let wait = anim.tick(now).expect("animation continues");
        assert_eq!(anim.frame_index, 1);
        assert_eq!(anim.next_frame_at, now + Duration::from_millis(40));
        assert_eq!(wait, Duration::from_millis(40));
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
            AnimationEvent::FrameRendered { .. }
            | AnimationEvent::FrameRenderFailed { .. }
            | AnimationEvent::StreamLoaded { .. }
            | AnimationEvent::StreamFrame { .. }
            | AnimationEvent::StreamEnded { .. } => panic!("expected a load result"),
        }
    }

    #[test]
    fn worker_survives_a_panicking_page_and_keeps_serving() {
        let worker = AnimationWorker::try_new(egui::Context::default(), 1, usize::MAX)
            .expect("spawn worker");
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
        let worker = AnimationWorker::try_new(egui::Context::default(), 1, usize::MAX)
            .expect("spawn worker");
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

    #[test]
    fn all_frames_allowance_scales_with_ram_and_clamps() {
        const MIB: usize = 1024 * 1024;
        assert_eq!(all_frames_allowance_for(4 * 1024 * MIB), 256 * MIB);
        assert_eq!(all_frames_allowance_for(8 * 1024 * MIB), 256 * MIB);
        assert_eq!(all_frames_allowance_for(16 * 1024 * MIB), 512 * MIB);
        assert_eq!(all_frames_allowance_for(32 * 1024 * MIB), 1024 * MIB);
        assert_eq!(all_frames_allowance_for(64 * 1024 * MIB), 1024 * MIB);
    }

    #[test]
    fn streamed_gif_plays_every_frame_in_order_for_two_loops_with_delays() {
        let delays_cs = [5u16, 8, 11, 14, 17, 20, 23, 26, 29, 32];
        let bytes = gif_with_frames(&delays_cs, gif::Repeat::Infinite);
        let expected = all_frames_of(&bytes);
        assert_eq!(expected.frames.len(), delays_cs.len());
        let (worker, page_id, stream_id, metadata) = load_streaming_worker(&bytes);
        assert_eq!(page_id, PageId(0));
        assert_eq!(metadata.frame_width, 4);
        assert_eq!(metadata.frame_height, 4);
        assert_eq!(metadata.original_width, 4);
        assert_eq!(metadata.original_height, 4);
        assert_eq!(metadata.loop_count, AnimationLoopCount::Infinite);
        assert_eq!(metadata.declared_frame_count, delays_cs.len());

        let mut anim = StreamingAnimation::new(
            stream_id,
            test_decode_key(),
            metadata,
            Instant::now(),
            1,
            None,
            1,
        );
        assert!(worker.set_stream_playback(true));
        let target = expected.frames.len() * 2;
        let shown = show_streamed_frames(&worker, &mut anim, target);
        assert_eq!(shown.len(), target);
        for (index, (sequence, frame, _)) in shown.iter().enumerate() {
            assert_eq!(*sequence, index);
            let expected_frame = &expected.frames[index % expected.frames.len()];
            assert_eq!(frame.width, expected_frame.width);
            assert_eq!(frame.height, expected_frame.height);
            assert_eq!(frame.delay, expected_frame.delay);
            assert_eq!(frame.pixels.as_slice(), expected_frame.pixels.as_slice());
        }
        for pair in shown.windows(2) {
            assert_eq!(pair[1].2.duration_since(pair[0].2), pair[0].1.delay);
        }
    }

    #[test]
    fn streamed_finite_gif_stops_on_last_frame() {
        let delays_cs = [5u16, 8, 11, 14, 17];
        let bytes = gif_with_frames(&delays_cs, gif::Repeat::Finite(1));
        let expected = all_frames_of(&bytes);
        let (worker, _, stream_id, metadata) = load_streaming_worker(&bytes);
        assert_eq!(metadata.loop_count, AnimationLoopCount::Finite(2));
        assert_eq!(metadata.declared_frame_count, delays_cs.len());
        let mut anim = StreamingAnimation::new(
            stream_id,
            test_decode_key(),
            metadata,
            Instant::now(),
            1,
            None,
            1,
        );
        assert!(worker.set_stream_playback(true));
        let target = expected.frames.len() * 2;
        let shown = show_streamed_frames(&worker, &mut anim, target);
        for (index, (sequence, frame, _)) in shown.iter().enumerate() {
            assert_eq!(*sequence, index);
            let expected_frame = &expected.frames[index % expected.frames.len()];
            assert_eq!(frame.delay, expected_frame.delay);
            assert_eq!(frame.pixels.as_slice(), expected_frame.pixels.as_slice());
        }
        while !anim.ended {
            let event = recv_animation_event(&worker);
            push_stream_event(&mut anim, event);
        }
        assert!(anim.queue.is_empty());
        assert!(!anim.finished);
        let now = anim.next_frame_at;
        let last_sequence = anim.current.as_ref().expect("last frame").0;
        assert_eq!(last_sequence, target - 1);
        assert!(anim.tick(now).is_none());
        assert!(anim.finished);
        assert_eq!(anim.current.as_ref().expect("last frame").0, last_sequence);
        assert!(matches!(
            worker.rx.recv_timeout(Duration::from_millis(100)),
            Err(crossbeam_channel::RecvTimeoutError::Timeout)
        ));
    }

    #[test]
    fn streaming_deadlines_do_not_drift_with_late_ticks() {
        let start = Instant::now();
        let (mut anim, frames) = synthetic_stream(&[30; 30], start);
        for (sequence, frame) in frames.into_iter().enumerate() {
            anim.queue.push_back((sequence, frame));
        }

        assert!(anim.tick(start).is_some());
        anim.current_credited = true;
        for sequence in 1..30 {
            let now = anim.next_frame_at + Duration::from_millis(3);
            assert!(anim.tick(now).is_some());
            assert_eq!(anim.current.as_ref().map(|(seq, _)| *seq), Some(sequence));
            anim.current_credited = true;
        }
        assert_eq!(anim.next_frame_at, start + Duration::from_millis(30 * 30));
    }

    #[test]
    fn streaming_resynchronises_after_long_gap() {
        let start = Instant::now();
        let (mut anim, frames) = synthetic_stream(&[30, 40, 50], start);
        for (sequence, frame) in frames.into_iter().enumerate() {
            anim.queue.push_back((sequence, frame));
        }

        assert!(anim.tick(start).is_some());
        anim.current_credited = true;
        let now = anim.next_frame_at + Duration::from_secs(2);
        let wait = anim.tick(now).expect("stream continues");
        assert_eq!(anim.current.as_ref().map(|(seq, _)| *seq), Some(1));
        assert_eq!(anim.next_frame_at, now + Duration::from_millis(40));
        assert_eq!(wait, Duration::from_millis(40));
    }

    #[test]
    fn streaming_late_frame_resynchronises_from_arrival() {
        let start = Instant::now();
        let (mut anim, frames) = synthetic_stream(&[30, 40, 50], start);
        anim.queue.push_back((0, frames[0].clone()));
        assert!(anim.tick(start).is_some());
        anim.current_credited = true;

        let deadline = anim.next_frame_at;
        assert!(anim.tick(deadline).is_none());
        assert_eq!(anim.current.as_ref().map(|(seq, _)| *seq), Some(0));

        let arrival = deadline + Duration::from_millis(200);
        anim.queue.push_back((1, frames[1].clone()));
        let wait = anim.tick(arrival).expect("late frame is shown");
        assert_eq!(anim.current.as_ref().map(|(seq, _)| *seq), Some(1));
        assert_eq!(anim.next_frame_at, arrival + Duration::from_millis(40));
        assert_eq!(wait, Duration::from_millis(40));
    }

    #[test]
    fn pausing_a_stream_stops_worker_decoding_until_resumed() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (worker, _, stream_id, _) = load_streaming_worker(&bytes);
        assert!(worker.set_stream_playback(true));
        let mut initial = Vec::new();
        while initial.len() < STREAM_FRAMES_AHEAD {
            match recv_animation_event(&worker) {
                AnimationEvent::StreamFrame { sequence, .. } => initial.push(sequence),
                _ => panic!("expected a stream frame"),
            }
        }
        assert_eq!(initial, (0..STREAM_FRAMES_AHEAD).collect::<Vec<_>>());
        assert!(worker.set_stream_playback(false));
        for _ in 0..STREAM_FRAMES_AHEAD {
            assert!(worker.enqueue_stream_credit(1, stream_id));
        }
        let (done_tx, done_rx) = bounded(1);
        assert!(worker.tx.send(AnimationCommand::Sync(done_tx)).is_ok());
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker synced");
        assert!(
            matches!(
                worker.rx.recv_timeout(Duration::from_millis(200)),
                Err(crossbeam_channel::RecvTimeoutError::Timeout)
            ),
            "paused stream decoded another frame"
        );
        assert!(worker.set_stream_playback(true));
        let mut resumed = Vec::new();
        while resumed.len() < STREAM_FRAMES_AHEAD {
            match recv_animation_event(&worker) {
                AnimationEvent::StreamFrame { sequence, .. } => resumed.push(sequence),
                _ => panic!("expected a stream frame"),
            }
        }
        assert_eq!(
            resumed,
            (STREAM_FRAMES_AHEAD..STREAM_FRAMES_AHEAD * 2).collect::<Vec<_>>()
        );
    }

    #[test]
    fn dropping_a_stream_stops_worker_events_for_it() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (worker, page_id, stream_id, _) = load_streaming_worker(&bytes);
        assert!(worker.set_stream_playback(true));
        for _ in 0..STREAM_FRAMES_AHEAD {
            match recv_animation_event(&worker) {
                AnimationEvent::StreamFrame { .. } => {}
                _ => panic!("expected a stream frame"),
            }
        }
        assert!(worker.drop_stream(1, page_id, stream_id));
        for _ in 0..STREAM_FRAMES_AHEAD {
            assert!(worker.enqueue_stream_credit(1, stream_id));
        }
        let (done_tx, done_rx) = bounded(1);
        assert!(worker.tx.send(AnimationCommand::Sync(done_tx)).is_ok());
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker synced");
        assert!(
            matches!(
                worker.rx.recv_timeout(Duration::from_millis(200)),
                Err(crossbeam_channel::RecvTimeoutError::Timeout)
            ),
            "dropped stream produced another event"
        );
    }

    #[test]
    fn pausing_the_app_stops_stream_decoding_until_resume() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (mut app, ctx, dir) = test_app_with_pages(1, Some(bytes));
        app.session.animations.all_frames_allowance_bytes = 0;
        prepare_animated_page(&mut app, 0);
        request_animated_page(&mut app, &ctx, 0);
        let stream_id = wait_for_stream_readahead(&mut app, &ctx, PageId(0));

        app.session.animations.playing = false;
        app.drive_animations(&ctx);
        assert_eq!(app.session.animations.stream_playback_sent, Some(false));

        {
            let generation = app.animation_generation;
            let worker = app.animation_worker.as_ref().expect("animation worker");
            for _ in 0..STREAM_FRAMES_AHEAD {
                assert!(worker.enqueue_stream_credit(generation, stream_id));
            }
            let (done_tx, done_rx) = bounded(1);
            assert!(worker.tx.send(AnimationCommand::Sync(done_tx)).is_ok());
            done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker synced");
            assert!(
                matches!(
                    worker.rx.recv_timeout(Duration::from_millis(200)),
                    Err(crossbeam_channel::RecvTimeoutError::Timeout)
                ),
                "paused app decoded another stream frame"
            );
        }

        app.session.animations.playing = true;
        app.drive_animations(&ctx);
        assert_eq!(app.session.animations.stream_playback_sent, Some(true));
        let worker = app.animation_worker.as_ref().expect("animation worker");
        match recv_animation_event(worker) {
            AnimationEvent::StreamFrame { sequence, .. } => {
                assert_eq!(sequence, STREAM_FRAMES_AHEAD);
            }
            _ => panic!("expected the resumed stream to continue"),
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_away_from_a_streamed_page_drops_the_stream() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (mut app, ctx, dir) = test_app_with_pages(2, Some(bytes));
        app.session.animations.all_frames_allowance_bytes = 0;
        prepare_animated_page(&mut app, 0);
        request_animated_page(&mut app, &ctx, 0);
        let stream_id = wait_for_stream_readahead(&mut app, &ctx, PageId(0));
        assert!(app.session.animations.is_tracked(PageId(0)));

        app.session.current_page = 1;
        app.drive_animations(&ctx);
        assert!(!app.session.animations.is_tracked(PageId(0)));

        let generation = app.animation_generation;
        let worker = app.animation_worker.as_ref().expect("animation worker");
        for _ in 0..STREAM_FRAMES_AHEAD {
            assert!(worker.enqueue_stream_credit(generation, stream_id));
        }
        let (done_tx, done_rx) = bounded(1);
        assert!(worker.tx.send(AnimationCommand::Sync(done_tx)).is_ok());
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker synced");
        assert!(
            matches!(
                worker.rx.recv_timeout(Duration::from_millis(200)),
                Err(crossbeam_channel::RecvTimeoutError::Timeout)
            ),
            "switched-away stream produced another event"
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn returning_after_an_offscreen_stream_load_starts_a_new_load() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (mut app, ctx, dir) = test_app_with_pages(2, Some(bytes));
        app.session.animations.all_frames_allowance_bytes = 0;
        prepare_animated_page(&mut app, 0);
        request_animated_page(&mut app, &ctx, 0);
        assert!(matches!(
            app.session.animations.entries.get(&PageId(0)),
            Some(PageAnimationEntry::Loading(_))
        ));

        // Turn away before the stream opens: its answer arrives off screen.
        app.session.current_page = 1;
        let deadline = Instant::now() + Duration::from_secs(20);
        while app.session.animations.entries.contains_key(&PageId(0)) {
            assert!(
                Instant::now() < deadline,
                "the answered load stayed Loading off screen"
            );
            app.drive_animations(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }

        // Back on the page, the animation asks again and plays.
        app.session.current_page = 0;
        request_animated_page(&mut app, &ctx, 0);
        assert!(matches!(
            app.session.animations.entries.get(&PageId(0)),
            Some(PageAnimationEntry::Loading(_))
        ));
        wait_for_stream_readahead(&mut app, &ctx, PageId(0));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leaving_a_page_takes_back_its_unfinished_decode() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (mut app, ctx, dir) = test_app_with_pages(2, Some(bytes));
        app.session.animations.all_frames_allowance_bytes = 0;
        for index in [0, 1] {
            prepare_animated_page(&mut app, index);
        }
        request_animated_page(&mut app, &ctx, 0);
        let first = Arc::clone(&app.session.animations.load_cancels[&PageId(0)]);

        app.session.current_page = 1;
        request_animated_page(&mut app, &ctx, 1);
        app.drive_animations(&ctx);
        assert!(first.load(Ordering::Acquire));
        assert!(!app.session.animations.entries.contains_key(&PageId(0)));
        // The page on screen keeps its own request, and coming back to the
        // first one is a new request, not the withdrawn one.
        assert!(!app.session.animations.load_cancels[&PageId(1)].load(Ordering::Acquire));
        app.session.current_page = 0;
        request_animated_page(&mut app, &ctx, 0);
        assert!(!app.session.animations.load_cancels[&PageId(0)].load(Ordering::Acquire));
        wait_for_stream_readahead(&mut app, &ctx, PageId(0));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_withdrawn_decode_is_not_answered() {
        let bytes = gif_with_frames(&[5; 6], gif::Repeat::Infinite);
        let worker = AnimationWorker::try_new(egui::Context::default(), 1, 0).unwrap();
        let ticket = LoadTicket::default();
        ticket.cancel.store(true, Ordering::Release);
        assert!(worker.request_load(
            1,
            PageId(0),
            test_decode_key(),
            Arc::new(OnePageBook {
                path: std::path::PathBuf::from("book.cbz"),
                page: Some(bytes),
                reads: None,
            }),
            0,
            DecodeOptions::default(),
            ticket,
        ));
        sync_worker(&worker);
        assert!(worker.rx.try_recv().is_err());
    }

    /// Zoom in on a streamed animation that `stop` halted on some later frame,
    /// and return the frame number before and after the larger decode.
    fn enlarge_stopped_stream(
        bytes: Vec<u8>,
        stop: impl Fn(&mut SuiSuiViewApp, &egui::Context),
    ) -> (usize, usize, bool) {
        let (mut app, ctx, dir) = test_app_with_pages(1, Some(bytes));
        app.session.animations.all_frames_allowance_bytes = 0;
        prepare_animated_page(&mut app, 0);
        request_animated_page(&mut app, &ctx, 0);
        let first_stream = wait_for_stream_readahead(&mut app, &ctx, PageId(0));
        stop(&mut app, &ctx);
        request_animated_page(&mut app, &ctx, 0);
        let before = streaming_entry(&mut app, PageId(0))
            .current
            .as_ref()
            .unwrap()
            .0;
        assert!(streaming_entry(&mut app, PageId(0)).texture.is_some());

        // Ask for a larger size, as zooming in does.
        streaming_entry(&mut app, PageId(0))
            .decode_key
            .target_long_edge = 1;
        request_animated_page(&mut app, &ctx, 0);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(
                Instant::now() < deadline,
                "the larger stream did not arrive"
            );
            app.drive_animations(&ctx);
            // Never the static first page while the new stream starts.
            let anim = streaming_entry(&mut app, PageId(0));
            assert!(anim.texture.is_some());
            if anim.stream_id != first_stream && anim.current.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let anim = streaming_entry(&mut app, PageId(0));
        let result = (before, anim.current.as_ref().unwrap().0, anim.finished);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn enlarging_a_paused_stream_keeps_its_frame() {
        let bytes = gif_with_frames(&[2; 8], gif::Repeat::Infinite);
        let (before, after, finished) = enlarge_stopped_stream(bytes, |app, ctx| {
            let deadline = Instant::now() + Duration::from_secs(20);
            // Into the second loop, to cover frames counted over all loops.
            while streaming_entry(app, PageId(0)).current.as_ref().unwrap().0 < 11 {
                assert!(Instant::now() < deadline, "playback stalled");
                request_animated_page(app, ctx, 0);
                app.drive_animations(ctx);
                std::thread::sleep(Duration::from_millis(2));
            }
            app.toggle_animation_playback();
        });
        assert!(before >= 11);
        assert_eq!(after, before);
        assert!(!finished);
    }

    #[test]
    fn enlarging_a_finished_stream_does_not_play_it_again() {
        let bytes = gif_with_frames(&[2; 6], gif::Repeat::Finite(0));
        let (before, after, finished) = enlarge_stopped_stream(bytes, |app, ctx| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !streaming_entry(app, PageId(0)).finished {
                assert!(Instant::now() < deadline, "playback did not finish");
                request_animated_page(app, ctx, 0);
                app.drive_animations(ctx);
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        assert_eq!(after, before);
        assert!(finished);
    }

    #[test]
    fn a_stream_that_is_always_behind_does_not_starve_another() {
        let (event_tx, _event_rx) = unbounded();
        let mut state = WorkerState {
            ctx: egui::Context::default(),
            event_tx,
            generation: Arc::new(AtomicU64::new(1)),
            effects_revision: Arc::new(AtomicU64::new(0)),
            all_frames_allowance: 0,
            streams: HashMap::new(),
            next_stream_id: 1,
            playback_active: true,
            frames_served: 0,
        };
        for page in 0..2 {
            let AnimationPlan::Stream(stream) = plan_animation(
                Arc::from(gif_with_frames(&[2; 8], gif::Repeat::Infinite)),
                1024,
                DecodeOptions::default(),
                0,
                &|| false,
            )
            .unwrap() else {
                panic!("expected a stream");
            };
            state.streams.insert(
                PageId(page),
                WorkerStream {
                    generation: 1,
                    page_id: PageId(page),
                    stream_id: page as u64,
                    stream,
                    loop_count: AnimationLoopCount::Infinite,
                    next_sequence: 0,
                    frames_in_pass: 0,
                    completed_loops: 0,
                    in_flight: 0,
                    finished: false,
                    last_served: 0,
                },
            );
        }
        let mut served = HashMap::new();
        for _ in 0..12 {
            if let DecodeStep::Event(AnimationEvent::StreamFrame { page_id, .. }) =
                state.decode_one_frame()
            {
                *served.entry(page_id).or_insert(0) += 1;
                // Shown at once: neither ever gets a frame ahead.
                state.streams.get_mut(&page_id).unwrap().in_flight = 0;
            }
        }
        assert_eq!(served.len(), 2, "{served:?}");
        assert!(served.values().all(|frames| *frames >= 5), "{served:?}");
    }

    #[test]
    fn a_failed_delete_lets_animations_load_again() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (mut app, ctx, dir) = test_app_with_pages(1, Some(bytes));
        app.session.animations.all_frames_allowance_bytes = 0;
        prepare_animated_page(&mut app, 0);
        request_animated_page(&mut app, &ctx, 0);
        let stopped = wait_for_stream_readahead(&mut app, &ctx, PageId(0));

        // What a delete does before and after the file turns out to be locked.
        app.cancel_animation_worker_blocking();
        assert!(app.reload_current_book_after_delete_failure());
        prepare_animated_page(&mut app, 0);
        request_animated_page(&mut app, &ctx, 0);
        assert_ne!(
            wait_for_stream_readahead(&mut app, &ctx, PageId(0)),
            stopped
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outgoing_transition_paint_does_not_start_a_load() {
        let (mut app, ctx, dir) = test_app_with_pages(2, None);
        prepare_animated_page(&mut app, 0);
        app.session.current_page = 1;
        // A start in the future keeps the transition live however slowly the
        // test runs: `elapsed()` saturates to zero until then.
        app.session.transition = Some(outgoing_transition(
            vec![0],
            Instant::now() + Duration::from_secs(60),
        ));

        // The outgoing page's stream was released this pass: no new load,
        // no Loading entry, the static page shows.
        request_animated_page(&mut app, &ctx, 0);
        assert!(!app.session.animations.entries.contains_key(&PageId(0)));
        assert!(
            app.animation_worker.is_none(),
            "an off-screen paint sent a load"
        );

        // A cached animation keeps its texture on the outgoing leg, and its
        // smaller decode does not ask for an upgrade from off screen.
        let mut anim = ActiveAnimation::new(
            synthetic_animation(&[50, 50], AnimationLoopCount::Infinite),
            AnimationDecodeKey {
                target_long_edge: 1,
                ..needed_decode_key(&app, 0)
            },
            Instant::now(),
            1,
        );
        let frame = &anim.data.frames[0];
        let image = color_image_within_texture_limit(
            &frame.pixels,
            [frame.width, frame.height],
            4096,
            CpuScaleFilter::default(),
        );
        upload_animation_texture(&ctx, &mut anim.texture, PageId(0), Arc::new(image));
        let texture_id = anim.texture.as_ref().expect("texture").id();
        app.session
            .animations
            .entries
            .insert(PageId(0), PageAnimationEntry::Ready(anim));
        let key = app
            .page_key_at(0, app.session.target_long_edge)
            .expect("page key");
        let page = app
            .session
            .decoded_pages
            .get(&key)
            .cloned()
            .expect("prepared page");
        match app.animated_page_visual(&ctx, 0, key, &page) {
            Some(PageVisual::Ready { texture, .. }) => assert_eq!(texture.id(), texture_id),
            _ => panic!("expected the cached animation texture"),
        }
        assert!(ready_entry_of(&app, PageId(0)).pending_reload.is_none());
        assert!(app.animation_worker.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_an_old_stream_id_keeps_the_newer_stream() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (worker, page_id, old_stream_id, _) = load_streaming_worker(&bytes);
        // An upgrade load replaces the stream before the app's drop of the
        // old one reaches the worker.
        assert!(worker.enqueue_load(
            1,
            page_id,
            test_decode_key(),
            Arc::new(OnePageBook {
                path: std::path::PathBuf::from("book.cbz"),
                page: Some(bytes),
                reads: None,
            }),
            0,
            DecodeOptions::default(),
        ));
        let new_stream_id = match recv_animation_event(&worker) {
            AnimationEvent::StreamLoaded { stream_id, .. } => stream_id,
            _ => panic!("expected the upgraded stream"),
        };
        assert_ne!(new_stream_id, old_stream_id);
        assert!(worker.drop_stream(1, page_id, old_stream_id));
        assert!(worker.set_stream_playback(true));
        match recv_animation_event(&worker) {
            AnimationEvent::StreamFrame {
                stream_id,
                sequence,
                ..
            } => {
                assert_eq!(stream_id, new_stream_id);
                assert_eq!(sequence, 0);
            }
            _ => panic!("expected the newer stream to keep decoding"),
        }
    }

    #[test]
    fn turning_away_releases_an_offscreen_animation_over_budget() {
        let (mut app, ctx, dir) = test_app_with_pages(4, None);
        let entries = &mut app.session.animations.entries;
        entries.insert(PageId(2), ready_entry(1024, 1));
        entries.insert(PageId(0), ready_entry(MAX_BOOK_ANIMATION_BYTES + 1, 2));
        app.drive_animations(&ctx);
        assert!(app.session.animations.entries.contains_key(&PageId(0)));

        app.session.current_page = 1;
        app.drive_animations(&ctx);
        assert!(
            !app.session.animations.entries.contains_key(&PageId(0)),
            "an off-screen animation over the book budget stayed in memory"
        );
        // A small one viewed earlier fits the budget and stays cached.
        assert!(matches!(
            app.session.animations.entries.get(&PageId(2)),
            Some(PageAnimationEntry::Ready(_))
        ));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outgoing_transition_keeps_its_animation_until_it_settles() {
        let (mut app, ctx, dir) = test_app_with_pages(2, None);
        app.session
            .animations
            .entries
            .insert(PageId(0), ready_entry(MAX_BOOK_ANIMATION_BYTES + 1, 1));
        app.session.current_page = 1;
        // A start in the future keeps the transition live however slowly the
        // test runs: `elapsed()` saturates to zero until then.
        app.session.transition = Some(outgoing_transition(
            vec![0],
            Instant::now() + Duration::from_secs(60),
        ));
        app.drive_animations(&ctx);
        assert!(
            matches!(
                app.session.animations.entries.get(&PageId(0)),
                Some(PageAnimationEntry::Ready(_))
            ),
            "the outgoing animation was evicted mid-transition"
        );

        // Past its duration the transition no longer paints the page, even
        // before `show_viewer` drops it.
        let settled = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("clock past one second");
        app.session.transition = Some(outgoing_transition(vec![0], settled));
        app.drive_animations(&ctx);
        assert!(!app.session.animations.entries.contains_key(&PageId(0)));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_panicking_frame_render_is_answered_and_the_stream_moves_on() {
        let (mut app, ctx, dir) = test_app_with_pages(2, None);
        let generation = app.animation_generation;
        let effects = app.display_effects();
        let max_side = ctx.input(|input| input.max_texture_side);
        let state = (0, effects, max_side);
        let mut ready = ActiveAnimation::new(
            synthetic_animation(&[50, 50], AnimationLoopCount::Infinite),
            test_decode_key(),
            Instant::now(),
            1,
        );
        ready.pending_render = Some(state);
        app.session
            .animations
            .entries
            .insert(PageId(0), PageAnimationEntry::Ready(ready));
        let now = Instant::now();
        let (mut stream, frames) = synthetic_stream(&[50, 50], now);
        stream.show_frame(0, frames[0].clone(), now);
        stream.queue.push_back((1, frames[1].clone()));
        stream.pending_render = Some(state);
        app.session
            .animations
            .entries
            .insert(PageId(1), PageAnimationEntry::Streaming(stream));
        {
            let worker = app.ensure_animation_worker().expect("animation worker");
            let revision = worker.current_effects_revision();
            for page in 0..2 {
                // Too few pixels for a 4x4 frame: rendering panics.
                assert!(worker.enqueue_render_frame(
                    generation,
                    revision,
                    PageId(page),
                    test_decode_key(),
                    0,
                    PagePixels::Rgba(Arc::new(vec![0; 16])),
                    4,
                    4,
                    effects,
                    max_side,
                    CpuScaleFilter::default(),
                ));
            }
            sync_worker(worker);
        }
        app.drain_animation_events(&ctx, true);

        let ready = ready_entry_of(&app, PageId(0));
        assert!(ready.pending_render.is_none());
        // Not asked for again on every pass.
        assert_eq!(ready.uploaded_state, Some(state));
        let stream = streaming_entry(&mut app, PageId(1));
        assert!(stream.pending_render.is_none());
        assert!(stream.current_credited);
        let deadline = stream.next_frame_at;
        assert!(stream.tick(deadline).is_some());
        assert_eq!(
            stream.current.as_ref().map(|(sequence, _)| *sequence),
            Some(1)
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_effects_revision_change_lets_a_paused_animation_render_again() {
        let (mut app, ctx, dir) = test_app_with_pages(2, None);
        app.session.animations.playing = false;
        let max_side = ctx.input(|input| input.max_texture_side);
        for index in 0..2 {
            prepare_animated_page(&mut app, index);
            let decode_key = needed_decode_key(&app, index);
            app.session.animations.entries.insert(
                PageId(index as u32),
                PageAnimationEntry::Ready(ActiveAnimation::new(
                    synthetic_animation(&[50, 50], AnimationLoopCount::Infinite),
                    decode_key,
                    Instant::now(),
                    1,
                )),
            );
        }
        let inverted = ViewEffects {
            invert_colors: true,
            ..ViewEffects::default()
        };
        let flipped = ViewEffects {
            transform: crate::core::effects::ViewTransform {
                flip_horizontal: true,
                ..Default::default()
            },
            ..inverted
        };

        // Page 0 asks for its frame under the first effects...
        app.session.effects = inverted;
        let first = app.display_effects();
        request_animated_page(&mut app, &ctx, 0);
        assert_eq!(
            ready_entry_of(&app, PageId(0)).pending_render,
            Some((0, first, max_side))
        );
        // ...the effects change and another page renders under them...
        app.session.effects = flipped;
        request_animated_page(&mut app, &ctx, 1);
        // ...and change back before page 0 paints again.
        app.session.effects = inverted;
        request_animated_page(&mut app, &ctx, 0);

        sync_worker(app.animation_worker.as_ref().expect("animation worker"));
        app.drain_animation_events(&ctx, false);
        let anim = ready_entry_of(&app, PageId(0));
        assert_eq!(
            anim.uploaded_state,
            Some((0, first, max_side)),
            "the paused animation never rendered with the current effects"
        );
        assert!(anim.pending_render.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_render_slower_than_the_clock_still_reaches_the_screen() {
        let (mut app, ctx, dir) = test_app_with_pages(1, None);
        app.session.animations.playing = false;
        let max_side = ctx.input(|input| input.max_texture_side);
        prepare_animated_page(&mut app, 0);
        let decode_key = needed_decode_key(&app, 0);
        app.session.animations.entries.insert(
            PageId(0),
            PageAnimationEntry::Ready(ActiveAnimation::new(
                synthetic_animation(&[50, 50, 50], AnimationLoopCount::Infinite),
                decode_key,
                Instant::now(),
                1,
            )),
        );
        app.session.effects = ViewEffects {
            invert_colors: true,
            ..ViewEffects::default()
        };
        let effects = app.display_effects();
        request_animated_page(&mut app, &ctx, 0);

        // The clock moves on twice before the first render is answered.
        for frame in 1..=2 {
            let Some(PageAnimationEntry::Ready(anim)) =
                app.session.animations.entries.get_mut(&PageId(0))
            else {
                panic!("the animation is ready");
            };
            anim.frame_index = frame;
            request_animated_page(&mut app, &ctx, 0);
            assert_eq!(
                ready_entry_of(&app, PageId(0)).pending_render,
                Some((0, effects, max_side)),
                "one render at a time"
            );
        }
        sync_worker(app.animation_worker.as_ref().expect("animation worker"));
        app.drain_animation_events(&ctx, false);
        assert_eq!(
            ready_entry_of(&app, PageId(0)).uploaded_state,
            Some((0, effects, max_side))
        );
        // Then the frame the clock is at now; frame 1 is skipped.
        request_animated_page(&mut app, &ctx, 0);
        sync_worker(app.animation_worker.as_ref().expect("animation worker"));
        app.drain_animation_events(&ctx, false);
        assert_eq!(
            ready_entry_of(&app, PageId(0)).uploaded_state,
            Some((2, effects, max_side))
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_reload_covers_nearby_sizes_with_the_same_hysteresis() {
        let key = |target_long_edge| AnimationDecodeKey {
            target_long_edge,
            ..test_decode_key()
        };
        let now = Instant::now();
        let mut ready = ActiveAnimation::new(
            synthetic_animation(&[50, 50], AnimationLoopCount::Infinite),
            key(1000),
            now,
            1,
        );
        ready.pending_reload = Some(key(1600));
        let (mut stream, _) = synthetic_stream(&[50, 50], now);
        stream.decode_key = key(1000);
        stream.pending_reload = Some(key(1600));
        for (needed, expected) in [(1450, false), (1664, false), (1800, true)] {
            assert_eq!(ready.wants_reload(key(needed)), expected, "ready, {needed}");
            assert_eq!(
                stream.wants_reload(key(needed)),
                expected,
                "stream, {needed}"
            );
        }
    }

    #[test]
    fn an_earlier_answer_keeps_a_later_request_pending() {
        let key = |target_long_edge| AnimationDecodeKey {
            target_long_edge,
            ..test_decode_key()
        };
        let data = || synthetic_animation(&[50, 50], AnimationLoopCount::Infinite);
        // 1210 and then 1464 were asked for.
        let mut anim = ActiveAnimation::new(data(), key(1000), Instant::now(), 1);
        anim.pending_reload = Some(key(1464));
        let anim = anim.upgraded(data(), key(1210));
        assert_eq!(anim.decode_key, key(1210));
        assert_eq!(anim.pending_reload, Some(key(1464)));
        assert!(!anim.wants_reload(key(1464)));
        let anim = anim.upgraded(data(), key(1464));
        assert_eq!(anim.pending_reload, None);

        let mut anim = ActiveAnimation::new(data(), key(1000), Instant::now(), 1);
        anim.pending_reload = Some(key(1464));
        anim.reload_failed(key(1210));
        assert_eq!(anim.pending_reload, Some(key(1464)));
        assert!(!anim.wants_reload(key(1464)));
        anim.reload_failed(key(1464));
        assert_eq!(anim.pending_reload, None);
    }

    #[test]
    fn a_stream_for_an_earlier_request_keeps_the_later_one_pending() {
        let bytes = gif_with_frames(&[500; 16], gif::Repeat::Infinite);
        let (mut app, ctx, dir) = test_app_with_pages(1, Some(bytes));
        app.session.animations.all_frames_allowance_bytes = 0;
        prepare_animated_page(&mut app, 0);
        let later = needed_decode_key(&app, 0);
        let earlier = AnimationDecodeKey {
            target_long_edge: later.target_long_edge - RELOAD_LONG_EDGE_HYSTERESIS - 1,
            ..later
        };
        // `earlier` is in flight; the app has since asked for `later`.
        app.session
            .animations
            .entries
            .insert(PageId(0), PageAnimationEntry::Loading(later));
        {
            let generation = app.animation_generation;
            let source = app.session.source.clone().expect("book");
            let decode_options = app.decode_options();
            let worker = app.ensure_animation_worker().expect("animation worker");
            assert!(worker.enqueue_load(generation, PageId(0), earlier, source, 0, decode_options));
            sync_worker(worker);
        }
        app.drain_animation_events(&ctx, true);
        let anim = streaming_entry(&mut app, PageId(0));
        assert_eq!(anim.decode_key, earlier);
        assert_eq!(anim.pending_reload, Some(later));
        assert!(!anim.wants_reload(later));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_superseded_smaller_decode_does_not_replace_a_larger_one() {
        let (mut app, ctx, dir) = test_app_with_pages(1, Some(two_frame_gif()));
        let larger = AnimationDecodeKey {
            target_long_edge: 1600,
            ..test_decode_key()
        };
        let smaller = AnimationDecodeKey {
            target_long_edge: 1000,
            ..larger
        };
        app.session.animations.entries.insert(
            PageId(0),
            PageAnimationEntry::Ready(ActiveAnimation::new(
                synthetic_animation(&[50, 50], AnimationLoopCount::Infinite),
                larger,
                Instant::now(),
                1,
            )),
        );
        {
            let generation = app.animation_generation;
            let source = app.session.source.clone().expect("book");
            let worker = app.ensure_animation_worker().expect("animation worker");
            assert!(worker.enqueue_load(
                generation,
                PageId(0),
                smaller,
                source,
                0,
                DecodeOptions::default(),
            ));
            sync_worker(worker);
        }
        app.drain_animation_events(&ctx, true);
        let anim = ready_entry_of(&app, PageId(0));
        assert_eq!(anim.decode_key, larger);
        // Still the synthetic 2x2 frames, not the decoded 4x4 ones.
        assert_eq!(anim.data.frames[0].width, 2);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_answer_marks_only_the_request_it_answers() {
        // The book cannot read its page, so every load answers with no frames.
        let (mut app, ctx, dir) = test_app_with_pages(1, None);
        let older = test_decode_key();
        let newer = AnimationDecodeKey {
            target_long_edge: 1600,
            ..older
        };
        let answer = |app: &mut SuiSuiViewApp, key: AnimationDecodeKey| {
            let generation = app.animation_generation;
            let source = app.session.source.clone().expect("book");
            let worker = app.ensure_animation_worker().expect("animation worker");
            assert!(worker.enqueue_load(
                generation,
                PageId(0),
                key,
                source,
                0,
                DecodeOptions::default(),
            ));
            sync_worker(worker);
            app.drain_animation_events(&ctx, true);
        };

        // An upgrade answered after its page was pruned off screen: the page
        // asks again on its next visit instead of staying static.
        answer(&mut app, newer);
        assert!(!app.session.animations.entries.contains_key(&PageId(0)));

        // An older request answered while a newer one is in flight.
        app.session
            .animations
            .entries
            .insert(PageId(0), PageAnimationEntry::Loading(newer));
        answer(&mut app, older);
        assert!(matches!(
            app.session.animations.entries.get(&PageId(0)),
            Some(PageAnimationEntry::Loading(key)) if *key == newer
        ));

        // The request the entry waits for: the page is not animated.
        answer(&mut app, newer);
        assert!(matches!(
            app.session.animations.entries.get(&PageId(0)),
            Some(PageAnimationEntry::NotAnimated)
        ));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_guard_turns_a_decoder_panic_into_a_failed_restart() {
        assert!(restart_guarded(|| Ok(())));
        assert!(!restart_guarded(|| Err(PageError::DecoderPanicked)));
        assert!(!restart_guarded(|| -> Result<(), PageError> {
            panic!("synthetic restart panic")
        }));
    }

    #[test]
    fn a_replay_whose_restart_fails_finishes_so_space_can_retry() {
        let (mut app, _ctx, dir) = test_app_with_pages(1, None);
        let (mut anim, _) = synthetic_stream(&[50, 50], Instant::now());
        anim.finished = true;
        app.session
            .animations
            .entries
            .insert(PageId(0), PageAnimationEntry::Streaming(anim));

        // Space pauses, Space again replays the finished stream...
        app.toggle_animation_playback();
        app.toggle_animation_playback();
        let anim = streaming_entry(&mut app, PageId(0));
        assert!(!anim.finished);
        assert!(anim.current.is_none());
        // ...but the worker cannot restart it and reports its end.
        anim.ended = true;
        assert!(anim.tick(Instant::now()).is_none());
        assert!(anim.finished, "a failed replay left the stream unfinished");

        // Space can ask for the replay again.
        app.toggle_animation_playback();
        app.toggle_animation_playback();
        let anim = streaming_entry(&mut app, PageId(0));
        assert!(!anim.finished);
        assert!(!anim.ended);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_off_thread_stream_frame_keeps_its_show_frame_deadline() {
        let (mut app, ctx, dir) = test_app_with_pages(1, None);
        let effects = app.display_effects();
        let max_side = ctx.input(|input| input.max_texture_side);
        let shown_at = Instant::now();
        let (mut anim, frames) = synthetic_stream(&[80, 80], shown_at);
        anim.show_frame(0, frames[0].clone(), shown_at);
        let deadline = anim.next_frame_at;
        assert_eq!(deadline, shown_at + Duration::from_millis(80));
        anim.pending_render = Some((0, effects, max_side));
        app.session
            .animations
            .entries
            .insert(PageId(0), PageAnimationEntry::Streaming(anim));
        {
            let generation = app.animation_generation;
            let worker = app.ensure_animation_worker().expect("animation worker");
            let revision = worker.current_effects_revision();
            assert!(worker.enqueue_render_frame(
                generation,
                revision,
                PageId(0),
                test_decode_key(),
                0,
                frames[0].pixels.clone(),
                frames[0].width,
                frames[0].height,
                effects,
                max_side,
                CpuScaleFilter::default(),
            ));
            sync_worker(worker);
        }
        // The render took time; the frame's deadline must not move with it.
        std::thread::sleep(Duration::from_millis(2));
        app.drain_animation_events(&ctx, true);
        let anim = streaming_entry(&mut app, PageId(0));
        assert_eq!(anim.uploaded_state, Some((0, effects, max_side)));
        assert!(anim.current_credited);
        assert_eq!(
            anim.next_frame_at, deadline,
            "the off-thread render pushed the frame deadline back"
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn visible_all_frames_animation_over_cache_budget_is_not_evicted() {
        let (mut app, _ctx, dir) = test_app_with_pages(8, None);
        let now = Instant::now();
        let mut large = (*synthetic_animation(&[50, 50], AnimationLoopCount::Infinite)).clone();
        large.total_bytes = MAX_BOOK_ANIMATION_BYTES + 1;
        app.session.animations.entries.insert(
            PageId(0),
            PageAnimationEntry::Ready(ActiveAnimation::new(
                Arc::new(large),
                test_decode_key(),
                now,
                1,
            )),
        );
        for index in 1..=5u32 {
            app.session.animations.entries.insert(
                PageId(index),
                PageAnimationEntry::Ready(ActiveAnimation::new(
                    synthetic_animation(&[50, 50], AnimationLoopCount::Infinite),
                    test_decode_key(),
                    now,
                    u64::from(index),
                )),
            );
        }
        let visible = app.animation_visible_page_ids();
        app.prune_animation_cache(&visible, &[]);
        assert!(matches!(
            app.session.animations.entries.get(&PageId(0)),
            Some(PageAnimationEntry::Ready(_))
        ));
        let cached_non_visible = app
            .session
            .animations
            .entries
            .iter()
            .filter(|(&page_id, entry)| {
                page_id != PageId(0) && matches!(entry, PageAnimationEntry::Ready(_))
            })
            .count();
        assert_eq!(cached_non_visible, MAX_ACTIVE_ANIMATIONS);
        assert!(!app.session.animations.entries.contains_key(&PageId(1)));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streamed_and_all_frames_playback_match_with_and_without_cpu_effect() {
        let bytes = gif_with_frames(&[5, 8, 11, 14], gif::Repeat::Finite(0));
        let expected = all_frames_of(&bytes);
        let (stream_worker, _, stream_id, _) = load_streaming_worker(&bytes);
        assert!(stream_worker.set_stream_playback(true));
        let mut streamed = Vec::new();
        while streamed.len() < expected.frames.len() {
            match recv_animation_event(&stream_worker) {
                AnimationEvent::StreamFrame {
                    stream_id: event_stream_id,
                    sequence,
                    frame,
                    ..
                } => {
                    assert_eq!(event_stream_id, stream_id);
                    assert_eq!(sequence, streamed.len());
                    streamed.push(frame);
                    assert!(stream_worker.enqueue_stream_credit(1, stream_id));
                }
                _ => panic!("expected a stream frame"),
            }
        }
        for (actual, expected) in streamed.iter().zip(&expected.frames) {
            assert_eq!(actual.width, expected.width);
            assert_eq!(actual.height, expected.height);
            assert_eq!(actual.delay, expected.delay);
            assert_eq!(actual.pixels.as_slice(), expected.pixels.as_slice());
        }

        let all_worker = AnimationWorker::try_new(egui::Context::default(), 1, usize::MAX)
            .expect("spawn worker");
        assert!(all_worker.enqueue_load(
            1,
            PageId(0),
            test_decode_key(),
            Arc::new(OnePageBook {
                path: std::path::PathBuf::from("book.cbz"),
                page: Some(bytes),
                reads: None,
            }),
            0,
            DecodeOptions::default(),
        ));
        let all_frames = match recv_animation_event(&all_worker) {
            AnimationEvent::Loaded {
                decoded: Some(animation),
                ..
            } => animation,
            _ => panic!("expected all frames"),
        };

        let effects = ViewEffects {
            invert_colors: true,
            ..ViewEffects::default()
        };
        let max_side = 4096usize;
        let all_revision = all_worker.bump_effects_revision();
        let stream_revision = stream_worker.bump_effects_revision();
        for (index, (all_frame, stream_frame)) in
            all_frames.frames.iter().zip(&streamed).enumerate()
        {
            assert!(all_worker.enqueue_render_frame(
                1,
                all_revision,
                PageId(0),
                test_decode_key(),
                index,
                all_frame.pixels.clone(),
                all_frame.width,
                all_frame.height,
                effects,
                max_side,
                CpuScaleFilter::default(),
            ));
            let all_image = match recv_animation_event(&all_worker) {
                AnimationEvent::FrameRendered {
                    frame_index, image, ..
                } => {
                    assert_eq!(frame_index, index);
                    image
                }
                _ => panic!("expected a rendered all-frames frame"),
            };
            assert!(stream_worker.enqueue_render_frame(
                1,
                stream_revision,
                PageId(0),
                test_decode_key(),
                index,
                stream_frame.pixels.clone(),
                stream_frame.width,
                stream_frame.height,
                effects,
                max_side,
                CpuScaleFilter::default(),
            ));
            let stream_image = loop {
                match recv_animation_event(&stream_worker) {
                    AnimationEvent::FrameRendered {
                        frame_index, image, ..
                    } if frame_index == index => break image,
                    AnimationEvent::StreamEnded { .. } | AnimationEvent::StreamFrame { .. } => {}
                    _ => panic!("unexpected stream render event"),
                }
            };
            assert_eq!(all_image.size, stream_image.size);
            assert_eq!(all_image.pixels, stream_image.pixels);
        }
    }
}
