use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use egui::Context;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use suisuiview_foundation::perf_trace::{self, PerfField};
use suisuiview_source::source::SharedSource;

mod animation;
mod api;
mod band_resize;
mod bmp;
mod cache;
mod clip;
mod crop;
mod decode_ahead;
mod decode_policy;
#[cfg(test)]
mod decoder_tests;
mod delivery;
mod gif;
mod image_crate;
mod jpeg;
#[cfg(feature = "format-jxl")]
mod jxl;
mod metadata;
mod png;
mod prepare;
mod raw_preview;
mod read_ahead;
mod region;
mod resize;
mod run_loop;
mod scheduler;
mod selection;
mod session;
mod source_bytes;
#[cfg(feature = "format-svg")]
mod svg;
#[cfg(feature = "native-webp")]
mod webp;
#[cfg(all(windows, feature = "format-wic"))]
mod wic;

pub use animation::{
    decode_animation_frames, decode_animation_frames_until, decode_animation_frames_with_options,
    detect_animated_format, normalize_frame_delay, AnimatedFormat, AnimatedFrame,
    AnimationLoopCount, DecodedAnimation, MAX_ANIMATION_FRAMES, MAX_ANIMATION_LONG_EDGE,
    MAX_ANIMATION_MEMORY_BYTES,
};
pub use api::*;
pub use crop::{apply_auto_crop_to_page, detect_auto_crop_rect, CropRect};
pub use delivery::PendingWorkerEvent;
#[cfg(test)]
pub use prepare::prepare_image;
pub use prepare::{
    clamp_navigation_target_long_edge, clamp_target_long_edge, display_dimensions,
    display_dimensions_with_upscale, prepare_image_with_options, prepare_image_with_strategy,
};
pub use prepare::is_original_inspection_target;
pub use region::{prepare_original_region_with_options, OriginalRegion, PreparedRegion};
pub use resize::{color_image_within_texture_limit, fit_size_within_limit};
#[cfg(all(windows, feature = "format-wic"))]
pub use wic::installed_system_codec_extensions;

#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use prepare::record_prepare_stage;
use prepare::{
    decoded_byte_size, image_reader, prepared_page_from_luma, prepared_page_from_rgba,
    reject_oversized_dimensions, reject_oversized_original, retained_page_byte_size,
};

use image_crate::prepare_image_with_image_crate;
use resize::{image_filter_type, resize_luma, resize_rgba};

#[cfg(test)]
use selection::prepare_unavailable_or_image_fallback;

use run_loop::run_worker;

const JPEG_SCALED_MIN_RATIO: u32 = 2;
/// PNG/GIF/BMP sampled paths stream rows through a banded resize with the
/// configured filter when the source long edge is at least 2x the target,
/// keeping a `display_width x source_height` intermediate instead of the full
/// image. Smaller sources take the full decode path, which gives the same
/// result.
const BMP_SAMPLED_MIN_RATIO: u32 = 2;
const GIF_SAMPLED_MIN_RATIO: u32 = 2;
const PNG_SAMPLED_MIN_RATIO: u32 = 2;

pub struct PageWorker {
    command_tx: Sender<WorkerCommand>,
    event_rx: Receiver<PendingWorkerEvent>,
    delivery_usage: Arc<delivery::DeliveryUsage>,
    shutdown_requested: Arc<AtomicBool>,
    stopped_rx: Receiver<()>,
    join: Option<JoinHandle<()>>,
}

impl PageWorker {
    pub fn new(ctx: Context) -> Self {
        let (command_tx, command_rx) = unbounded();
        let (event_tx, event_rx) = delivery::event_channel();
        let delivery_usage = event_tx.usage.clone();
        let (stopped_tx, stopped_rx) = bounded(1);
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let worker_shutdown_requested = shutdown_requested.clone();
        let join = thread::Builder::new()
            .name("suisuiview-page-worker".to_owned())
            .spawn(move || {
                run_worker(command_rx, event_tx, ctx, worker_shutdown_requested);
                let _ = stopped_tx.send(());
            })
            .expect("page worker thread should start");

        Self {
            command_tx,
            event_rx,
            delivery_usage,
            shutdown_requested,
            stopped_rx,
            join: Some(join),
        }
    }

    pub fn load_book(
        &self,
        source: SharedSource,
        center: usize,
        direction: NavigationDirection,
        target_long_edge: u32,
        visible_pages: usize,
        options: WorkerOptions,
    ) {
        let _ = self.command_tx.send(WorkerCommand::LoadBook {
            source,
            center,
            direction,
            target_long_edge: clamp_target_long_edge(target_long_edge),
            visible_pages: visible_pages.max(1),
            options: options.normalized(),
        });
    }

    pub fn set_page(
        &self,
        center: usize,
        direction: NavigationDirection,
        target_long_edge: u32,
        visible_pages: usize,
        options: WorkerOptions,
    ) {
        let _ = self.command_tx.send(WorkerCommand::SetPage {
            center,
            direction,
            target_long_edge: clamp_target_long_edge(target_long_edge),
            visible_pages: visible_pages.max(1),
            options: options.normalized(),
        });
    }

    pub fn try_recv(&self) -> Option<WorkerEvent> {
        self.try_recv_pending().map(PendingWorkerEvent::into_event)
    }

    pub fn try_recv_pending(&self) -> Option<PendingWorkerEvent> {
        self.event_rx.try_recv().ok()
    }

    /// Outstanding result payload, including deferred UI events. This can share
    /// allocations with caches; it is not an additional process-memory counter.
    pub fn pending_result_bytes(&self) -> usize {
        self.delivery_usage.bytes()
    }

    pub fn clear_book_blocking(&self) -> bool {
        let (ack, done) = bounded(1);
        if self
            .command_tx
            .send(WorkerCommand::ClearBook { ack })
            .is_err()
        {
            return false;
        }
        done.recv_timeout(Duration::from_millis(1500)).is_ok()
    }

    pub fn request_shutdown(&mut self) -> bool {
        // Bounds how long app exit waits for the worker thread.
        self.request_shutdown_within(Duration::from_millis(30))
    }

    /// Tests share the CPU with hundreds of parallel cases, so they wait
    /// longer for the stop signal than app exit may.
    fn request_shutdown_within(&mut self, wait: Duration) -> bool {
        if self.shutdown_requested.swap(true, Ordering::AcqRel) {
            return self.join.is_none();
        }
        let started = Instant::now();
        let sent = self.command_tx.send(WorkerCommand::Shutdown).is_ok();
        let had_thread = self.join.take().is_some();
        let stopped = self.stopped_rx.recv_timeout(wait).is_ok();
        perf_trace::record_duration(
            "shutdown_request",
            started.elapsed(),
            &[
                PerfField::Str("component", "page_worker"),
                PerfField::Bool("command_sent", sent),
                PerfField::Bool("thread_detached", had_thread && !stopped),
                PerfField::Bool("thread_stopped", stopped),
            ],
        );
        stopped
    }
}

impl Drop for PageWorker {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

#[cfg(test)]
mod core_tests;

#[cfg(test)]
mod lifecycle_tests;

#[cfg(test)]
mod luma_tests;
