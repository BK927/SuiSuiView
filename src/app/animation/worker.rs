//! The decode thread for animated pages. It decodes a whole animation or, when
//! that would take too much memory, streams its frames a few ahead of the one
//! on screen, and it renders the frames that need effects or a downscale. It
//! knows nothing of the app: commands go in, events come out.

use super::{AnimationDecodeKey, STREAM_FRAMES_AHEAD};
use crate::core::effects::{apply_effects_to_image, ViewEffects};
use crate::core::source::{PageId, SharedSource};
use crate::core::state::CpuScaleFilter;
use crate::core::worker::{
    color_image_within_texture_limit, plan_animation, AnimatedFrame, AnimationLoopCount,
    AnimationPlan, AnimationStream, DecodeOptions, DecodedAnimation, PageError, PagePixels,
};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use egui::ColorImage;
use std::collections::HashMap;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Rebuild a stream's decoder. A decoder panic on a malformed file counts as
/// a failed restart: it ends that stream only, never the worker thread.
pub(super) fn restart_guarded(restart: impl FnOnce() -> Result<(), PageError>) -> bool {
    panic::catch_unwind(AssertUnwindSafe(restart)).is_ok_and(|result| result.is_ok())
}

/// What a decode request carries besides what to decode.
#[derive(Clone, Default)]
pub(super) struct LoadTicket {
    /// Raised when the page leaves the screen: the request is then dropped
    /// unanswered. Without it, flipping through animated pages made the page
    /// one stops on wait for a full decode of every page passed.
    pub(super) cancel: Arc<AtomicBool>,
    /// The frame on screen (counted over all loops) when playback is paused
    /// or over. A stream then starts there and delivers that frame at once,
    /// so zooming into a paused animation keeps the picture.
    pub(super) resume_at: Option<usize>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StreamMetadata {
    pub(super) frame_width: usize,
    pub(super) frame_height: usize,
    pub(super) original_width: usize,
    pub(super) original_height: usize,
    pub(super) loop_count: AnimationLoopCount,
    pub(super) declared_frame_count: usize,
}

pub(super) enum AnimationCommand {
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

pub(super) enum AnimationEvent {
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

pub(super) struct WorkerStream {
    pub(super) generation: u64,
    pub(super) page_id: PageId,
    pub(super) stream_id: u64,
    pub(super) stream: AnimationStream,
    pub(super) loop_count: AnimationLoopCount,
    pub(super) next_sequence: usize,
    pub(super) frames_in_pass: usize,
    pub(super) completed_loops: u32,
    pub(super) in_flight: usize,
    pub(super) finished: bool,
    pub(super) last_served: u64,
}

pub(super) enum DecodeStep {
    Event(AnimationEvent),
    Restarted,
    Idle,
}

pub(super) struct WorkerState {
    pub(super) ctx: egui::Context,
    pub(super) event_tx: Sender<AnimationEvent>,
    pub(super) generation: Arc<AtomicU64>,
    pub(super) effects_revision: Arc<AtomicU64>,
    pub(super) all_frames_allowance: usize,
    pub(super) streams: HashMap<PageId, WorkerStream>,
    pub(super) next_stream_id: u64,
    pub(super) playback_active: bool,
    pub(super) frames_served: u64,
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

    pub(super) fn decode_one_frame(&mut self) -> DecodeStep {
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
    pub(super) tx: Sender<AnimationCommand>,
    pub(super) rx: Receiver<AnimationEvent>,
    generation: Arc<AtomicU64>,
    effects_revision: Arc<AtomicU64>,
}

impl AnimationWorker {
    pub(super) fn try_new(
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

    pub(super) fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }

    pub(super) fn current_effects_revision(&self) -> u64 {
        self.effects_revision.load(Ordering::Acquire)
    }

    pub(super) fn bump_effects_revision(&self) -> u64 {
        self.effects_revision
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn request_load(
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
    pub(super) fn enqueue_render_frame(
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

    pub(super) fn enqueue_stream_credit(&self, generation: u64, stream_id: u64) -> bool {
        self.tx
            .send(AnimationCommand::StreamCredit {
                generation,
                stream_id,
            })
            .is_ok()
    }

    pub(super) fn set_stream_playback(&self, active: bool) -> bool {
        self.tx
            .send(AnimationCommand::SetStreamPlayback { active })
            .is_ok()
    }

    pub(super) fn drop_stream(&self, generation: u64, page_id: PageId, stream_id: u64) -> bool {
        self.tx
            .send(AnimationCommand::DropStream {
                generation,
                page_id,
                stream_id,
            })
            .is_ok()
    }

    pub(super) fn restart_stream(&self, generation: u64, stream_id: u64) -> bool {
        self.tx
            .send(AnimationCommand::RestartStream {
                generation,
                stream_id,
            })
            .is_ok()
    }

    pub(super) fn drop_stale_streams(&self) -> bool {
        self.tx.send(AnimationCommand::DropStaleStreams).is_ok()
    }

    pub(super) fn cancel_blocking(&self, next_generation: u64) {
        self.set_generation(next_generation);
        let (done_tx, done_rx) = bounded(1);
        if self.tx.send(AnimationCommand::Sync(done_tx)).is_ok() {
            let _ = done_rx.recv_timeout(Duration::from_millis(200));
        }
    }
}
