mod scoring;

use super::viewer::SPREAD_GAP_POINTS;
use super::{PageCacheKey, SuiSuiViewApp, UpscaleDecisionOrigin};
use crate::core::effects::transformed_page_size;
use crate::core::gpu_effect::output_size_for_effects;
use crate::core::source::PageId;
use crate::core::state::{
    UpscaleProbeRecord, WgpuScalePlan, WgpuUpscaleMethod, UPSCALE_PROBE_VERSION,
};
use crate::core::upscale_bench::gpu::GpuUpscaleBench;
use crate::core::upscale_quality::compare_images;
use crate::core::worker::{PagePixels, PreparedPage};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TrySendError};
use egui::{ColorImage, Vec2};
use image::{imageops::FilterType, RgbaImage};
use scoring::{
    composite_probe_score, local_ssim, plan_candidate_tiles, select_probe_tile_indices,
    should_skip_cover_page, tile_stats_in_pixels, MAX_TILES_PER_PAGE,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const PROBE_QUEUE_LIMIT: usize = 8;
/// Release the probe worker's dedicated WGPU device after this much idle time
/// so books that do not need probing do not hold a second GPU context in VRAM.
const PROBE_BENCH_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
/// Successful page probes needed before the book decision is finalized.
pub(in crate::app) const PROBE_PAGES: usize = 3;
/// Score gap below which the two candidates are a tie; FSR (cheaper, arbitrary-ratio) wins ties.
/// Calibrated on 8x8 local-SSIM + edge/ringing composite scores where comic/line-art books
/// clear FSR by ~0.025 while noisy/uncertain tiles stay near tie.
const PROBE_TIE_MARGIN: f64 = 0.005;
/// Consecutive GPU-bench unavailability results after which the book is abandoned.
const PROBE_FAILURE_LIMIT: usize = 3;
/// Cap total pages attempted (including blank/tiny pages with no usable tiles)
/// so an all-blank book cannot keep probing forever.
const PROBE_MAX_ATTEMPTED_PAGES: usize = PROBE_PAGES * 6;

/// Neural SR candidate paired with FSR1 EASU+RCAS in the AUTO v2 round-trip probe.
const PROBE_NEURAL_METHOD: WgpuUpscaleMethod = WgpuUpscaleMethod::Cunny4x12Soft;

/// The two candidates AUTO routes between: CuNNy 4x12 SOFT (drawn/line art) vs FSR EASU+RCAS.
const PROBE_METHODS: [WgpuUpscaleMethod; 2] = [
    PROBE_NEURAL_METHOD,
    WgpuUpscaleMethod::WgslFsr1EasuRcas,
];

#[derive(Debug, Clone, Copy)]
pub(in crate::app) struct PageProbeResult {
    pub(in crate::app) score_neural: f64,
    pub(in crate::app) score_fsr: f64,
}

struct UpscaleProbeRequest {
    generation: u64,
    page_id: PageId,
    page: Arc<PreparedPage>,
}

#[derive(Debug, Clone, Copy)]
enum UpscaleProbeOutcome {
    Measured(PageProbeResult),
    NoUsableTiles,
    BenchUnavailable,
}

pub(in crate::app) struct UpscaleProbeEvent {
    generation: u64,
    page_id: PageId,
    outcome: UpscaleProbeOutcome,
}

pub(in crate::app) struct UpscaleProbeWorker {
    tx: Sender<UpscaleProbeRequest>,
    rx: Receiver<UpscaleProbeEvent>,
    generation: Arc<AtomicU64>,
}

impl UpscaleProbeWorker {
    pub(in crate::app) fn new(ctx: egui::Context) -> Self {
        let (request_tx, request_rx) = bounded::<UpscaleProbeRequest>(PROBE_QUEUE_LIMIT);
        let (event_tx, event_rx) = bounded::<UpscaleProbeEvent>(PROBE_QUEUE_LIMIT);
        let generation = Arc::new(AtomicU64::new(0));
        let worker_generation = generation.clone();

        let _ = thread::Builder::new()
            .name("suisuiview-upscale-probe".to_owned())
            .spawn(move || {
                // Device/pipeline creation is tens-hundreds of ms, so build the bench lazily on
                // the FIRST request rather than at app startup, and drop it after an idle window
                // so a dedicated second WGPU device is not retained forever in VRAM.
                let mut bench: Option<GpuUpscaleBench> = None;
                let mut bench_unavailable = false;
                loop {
                    let request = if bench.is_some() {
                        match request_rx.recv_timeout(PROBE_BENCH_IDLE_TIMEOUT) {
                            Ok(request) => request,
                            Err(RecvTimeoutError::Timeout) => {
                                bench = None;
                                continue;
                            }
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match request_rx.recv() {
                            Ok(request) => request,
                            Err(_) => break,
                        }
                    };
                    if request.generation != worker_generation.load(Ordering::Acquire) {
                        continue;
                    }
                    if bench.is_none() && !bench_unavailable {
                        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            GpuUpscaleBench::new_for_methods(&PROBE_METHODS)
                        })) {
                            Ok(Ok(created)) => bench = Some(created),
                            Ok(Err(error)) => {
                                eprintln!("upscale probe bench unavailable: {error}");
                                bench_unavailable = true;
                            }
                            Err(_) => {
                                eprintln!("upscale probe bench unavailable: init panicked");
                                bench_unavailable = true;
                            }
                        }
                    }
                    let probe_result = bench
                        .as_ref()
                        .map(|active| guarded_probe(|| probe_page(active, &request.page)));
                    let outcome = match probe_result {
                        Some(Ok(outcome)) => outcome,
                        Some(Err(())) => {
                            bench = None;
                            bench_unavailable = true;
                            eprintln!("upscale probe bench unavailable: probe panicked");
                            UpscaleProbeOutcome::BenchUnavailable
                        }
                        None => UpscaleProbeOutcome::BenchUnavailable,
                    };
                    if request.generation != worker_generation.load(Ordering::Acquire) {
                        continue;
                    }
                    if event_tx
                        .send(UpscaleProbeEvent {
                            generation: request.generation,
                            page_id: request.page_id,
                            outcome,
                        })
                        .is_ok()
                    {
                        ctx.request_repaint();
                    }
                }
            });

        Self {
            tx: request_tx,
            rx: event_rx,
            generation,
        }
    }

    pub(in crate::app) fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }

    pub(in crate::app) fn enqueue(
        &self,
        generation: u64,
        page_id: PageId,
        page: Arc<PreparedPage>,
    ) -> bool {
        match self.tx.try_send(UpscaleProbeRequest {
            generation,
            page_id,
            page,
        }) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        }
    }

    pub(in crate::app) fn try_recv(&self) -> Option<UpscaleProbeEvent> {
        self.rx.try_recv().ok()
    }
}

/// Run one probe call with panic containment so a panicking GPU probe cannot kill the worker
/// thread and leave the UI's in-flight request count stuck. `Err(())` means the probe panicked.
fn guarded_probe(
    probe: impl FnOnce() -> Option<PageProbeResult>,
) -> Result<UpscaleProbeOutcome, ()> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(probe)) {
        Ok(Some(result)) => Ok(UpscaleProbeOutcome::Measured(result)),
        Ok(None) => Ok(UpscaleProbeOutcome::NoUsableTiles),
        Err(_) => Err(()),
    }
}

/// Round-trip the edge-richest non-blank tiles of `page` (0.5x downscale then GPU upscale back)
/// with both candidates and average their local-SSIM + edge/ringing composite score against the
/// untouched tile. `None` when no tile is usable.
fn probe_page(bench: &GpuUpscaleBench, page: &PreparedPage) -> Option<PageProbeResult> {
    let width = page.display_width;
    let height = page.display_height;
    let plan = plan_candidate_tiles(width, height)?;
    let pixel_count = width.checked_mul(height)?;
    let has_pixels = match &page.pixels {
        PagePixels::Rgba(bytes) => bytes.len() >= pixel_count.saturating_mul(4),
        PagePixels::Luma(bytes) => bytes.len() >= pixel_count,
    };
    if !has_pixels {
        return None;
    }

    let stats: Vec<_> = plan
        .origins
        .iter()
        .map(|&(x, y)| tile_stats_in_pixels(&page.pixels, width, x, y, plan.size))
        .collect();

    let mut neural_sum = 0.0;
    let mut fsr_sum = 0.0;
    let mut count = 0usize;
    for index in select_probe_tile_indices(&stats, MAX_TILES_PER_PAGE) {
        let (x, y) = plan.origins[index];
        let tile = extract_tile_from_pixels(&page.pixels, width, x, y, plan.size);
        let Some((neural, fsr)) = probe_tile(bench, &tile, plan.size) else {
            continue;
        };
        neural_sum += neural;
        fsr_sum += fsr;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    Some(PageProbeResult {
        score_neural: neural_sum / count as f64,
        score_fsr: fsr_sum / count as f64,
    })
}

/// Downscale one tile 0.5x, upscale it back with each candidate, and return their composite score.
fn probe_tile(bench: &GpuUpscaleBench, tile: &RgbaImage, size: usize) -> Option<(f64, f64)> {
    let half = (size / 2).max(1);
    let downscaled = image::imageops::resize(tile, half as u32, half as u32, FilterType::Lanczos3);
    let half_image = ColorImage::from_rgba_unmultiplied([half, half], downscaled.as_raw());
    let original = ColorImage::from_rgba_unmultiplied([size, size], tile.as_raw());
    let neural = upscaled_score(
        bench,
        &half_image,
        &original,
        [size, size],
        PROBE_NEURAL_METHOD,
    )?;
    let fsr = upscaled_score(
        bench,
        &half_image,
        &original,
        [size, size],
        WgpuUpscaleMethod::WgslFsr1EasuRcas,
    )?;
    Some((neural, fsr))
}

fn upscaled_score(
    bench: &GpuUpscaleBench,
    half: &ColorImage,
    original: &ColorImage,
    output_size: [usize; 2],
    method: WgpuUpscaleMethod,
) -> Option<f64> {
    let output = bench.apply(half, output_size, method).ok()?;
    let metrics = compare_images(original, &output.image).ok()?;
    let local = local_ssim(original, &output.image);
    Some(composite_probe_score(
        local,
        metrics.edge_mae,
        metrics.ringing_score,
    ))
}

fn extract_tile_from_pixels(
    pixels: &PagePixels,
    image_width: usize,
    x: usize,
    y: usize,
    size: usize,
) -> RgbaImage {
    let mut buffer = Vec::with_capacity(size * size * 4);
    match pixels {
        PagePixels::Rgba(rgba) => {
            let row_bytes = size * 4;
            for row in 0..size {
                let start = ((y + row) * image_width + x) * 4;
                buffer.extend_from_slice(&rgba[start..start + row_bytes]);
            }
        }
        PagePixels::Luma(luma) => {
            for row in 0..size {
                let start = (y + row) * image_width + x;
                for &gray in &luma[start..start + size] {
                    buffer.extend_from_slice(&[gray, gray, gray, 255]);
                }
            }
        }
    }
    RgbaImage::from_raw(size as u32, size as u32, buffer)
        .expect("tile buffer matches its dimensions")
}

fn page_is_unscaled_original(page: &PreparedPage) -> bool {
    page.display_width == page.original_width
        && page.display_height == page.original_height
}

/// Higher mean composite score wins; within `PROBE_TIE_MARGIN` the two are a tie and FSR wins.
pub(in crate::app) fn decide(mean_neural: f64, mean_fsr: f64) -> WgpuUpscaleMethod {
    if (mean_neural - mean_fsr).abs() < PROBE_TIE_MARGIN {
        return WgpuUpscaleMethod::WgslFsr1EasuRcas;
    }
    if mean_neural > mean_fsr {
        PROBE_NEURAL_METHOD
    } else {
        WgpuUpscaleMethod::WgslFsr1EasuRcas
    }
}

/// Parse a persisted `winner` token back into a known AUTO v2 candidate; unknown tokens are ignored.
fn method_for_probe_token(token: &str) -> Option<WgpuUpscaleMethod> {
    match token {
        "cunny_4x12_soft" => Some(PROBE_NEURAL_METHOD),
        "wgsl_fsr1_easu_rcas" => Some(WgpuUpscaleMethod::WgslFsr1EasuRcas),
        _ => None,
    }
}

fn can_enqueue_more_probes(
    results_len: usize,
    in_flight: usize,
    attempted_len: usize,
    failures: usize,
) -> bool {
    failures < PROBE_FAILURE_LIMIT
        && results_len.saturating_add(in_flight) < PROBE_PAGES
        && attempted_len < PROBE_MAX_ATTEMPTED_PAGES
}

fn probe_decision_ready(
    results_len: usize,
    in_flight: usize,
    attempted_len: usize,
    page_count: usize,
    skipped_cover: bool,
) -> bool {
    if results_len >= PROBE_PAGES {
        return true;
    }
    if results_len == 0 || in_flight > 0 {
        return false;
    }
    let eligible_pages = if skipped_cover {
        page_count.saturating_sub(1)
    } else {
        page_count
    };
    page_count < PROBE_PAGES
        || attempted_len >= eligible_pages
        || attempted_len >= PROBE_MAX_ATTEMPTED_PAGES
}

fn route_book_upscale(
    fallback: WgpuUpscaleMethod,
    decision: Option<WgpuUpscaleMethod>,
) -> (WgpuUpscaleMethod, UpscaleDecisionOrigin) {
    if fallback != WgpuUpscaleMethod::Auto {
        return (fallback, UpscaleDecisionOrigin::User);
    }
    match decision {
        Some(method) => (method, UpscaleDecisionOrigin::ProbeAuto),
        None => (WgpuUpscaleMethod::Auto, UpscaleDecisionOrigin::AutoDefault),
    }
}

impl SuiSuiViewApp {
    /// Seed the decision from a persisted probe record so an already-decided book skips probing.
    pub(in crate::app) fn seed_upscale_decision_from_record(&mut self, book_id: &str) {
        let Some(record) = self.store.book_record(book_id) else {
            return;
        };
        let Some(probe) = record.upscale_probe else {
            return;
        };
        if probe.version != UPSCALE_PROBE_VERSION {
            return;
        }
        if let Some(method) = method_for_probe_token(&probe.winner) {
            self.session.book_upscale_decision = Some(method);
        }
    }

    fn page_needs_display_upscale_for_probe(&self, page: &PreparedPage) -> bool {
        if !page_is_unscaled_original(page) {
            return false;
        }
        let Some(viewport) = self.last_viewer_size_points else {
            return false;
        };
        let page_viewport = if self.view_mode.step() <= 1 {
            viewport
        } else {
            Vec2::new((viewport.x - SPREAD_GAP_POINTS).max(1.0) * 0.5, viewport.y)
        };
        let effects = self.display_effects();
        let natural = transformed_page_size(
            page.original_width as f32,
            page.original_height as f32,
            effects.transform,
        );
        let pixels_per_point = self.egui_ctx.pixels_per_point();
        let scale = self.scale_for(page_viewport, natural, pixels_per_point);
        let target_size = [
            (natural.x * scale * pixels_per_point).round().max(1.0) as u32,
            (natural.y * scale * pixels_per_point).round().max(1.0) as u32,
        ];
        let output_size = output_size_for_effects(page.image_size(), effects);
        WgpuScalePlan::resolve(
            output_size,
            target_size,
            PROBE_METHODS[0],
            self.settings.expert_downscale.gpu.method(),
            self.settings.fixed_2x_sr_min_scale(),
        )
        .effective_upscale_method
        .is_fixed_2x_sr()
    }

    pub(in crate::app) fn maybe_enqueue_upscale_probe(
        &mut self,
        index: usize,
        key: PageCacheKey,
        page: Arc<PreparedPage>,
    ) {
        if self.settings.wgpu_upscale_method != WgpuUpscaleMethod::Auto
            || self.active_wgpu_upscale_method() != WgpuUpscaleMethod::Auto
            || self.session.book_upscale_decision.is_some()
            || !can_enqueue_more_probes(
                self.session.probe_page_results.len(),
                self.session.upscale_probe_in_flight,
                self.session.probed_page_ids.len(),
                self.session.upscale_probe_failures,
            )
            || self.session.probed_page_ids.contains(&key.page_id)
        {
            return;
        }
        let page_count = self
            .session
            .source
            .as_ref()
            .map_or(0, |source| source.page_count());
        if should_skip_cover_page(index, page_count, self.settings.prefetch_enabled) {
            return;
        }
        if !self.page_needs_display_upscale_for_probe(&page) {
            return;
        }

        let page_id = key.page_id;
        self.session.probed_page_ids.insert(page_id);
        let generation = self.upscale_probe_generation;
        if self
            .ensure_upscale_probe_worker()
            .enqueue(generation, page_id, page)
        {
            self.session.upscale_probe_in_flight =
                self.session.upscale_probe_in_flight.saturating_add(1);
        } else {
            self.session.probed_page_ids.remove(&page_id);
        }
    }

    /// Kick off probing from live painting when an `AutoDefault` page actually
    /// upscales on screen (for example right after startup layout establishes
    /// `last_viewer_size_points`, or after maximizing the window on a larger
    /// monitor). Checks already-cached neighbor pages too so probing finishes
    /// without waiting for manual page turns.
    pub(in crate::app) fn maybe_enqueue_upscale_probe_for_live_paint(
        &mut self,
        index: usize,
        key: PageCacheKey,
    ) {
        if self.settings.wgpu_upscale_method != WgpuUpscaleMethod::Auto
            || self.active_wgpu_upscale_method() != WgpuUpscaleMethod::Auto
            || self.session.book_upscale_decision.is_some()
            || !can_enqueue_more_probes(
                self.session.probe_page_results.len(),
                self.session.upscale_probe_in_flight,
                self.session.probed_page_ids.len(),
                self.session.upscale_probe_failures,
            )
        {
            return;
        }
        let page_count = self
            .session
            .source
            .as_ref()
            .map_or(0, |source| source.page_count());
        let start = if should_skip_cover_page(index, page_count, self.settings.prefetch_enabled) {
            1
        } else {
            index
        };
        let end = start.saturating_add(PROBE_MAX_ATTEMPTED_PAGES).min(page_count);
        for candidate_index in start..end {
            if !can_enqueue_more_probes(
                self.session.probe_page_results.len(),
                self.session.upscale_probe_in_flight,
                self.session.probed_page_ids.len(),
                self.session.upscale_probe_failures,
            ) {
                break;
            }
            let Some(candidate_key) = self.page_key_at(candidate_index, key.target_long_edge)
            else {
                continue;
            };
            let Some(page) = self.session.decoded_pages.peek(&candidate_key).cloned() else {
                continue;
            };
            self.maybe_enqueue_upscale_probe(candidate_index, candidate_key, page);
        }
    }

    pub(in crate::app) fn drain_upscale_probe_events(&mut self) {
        let events = self
            .upscale_probe_worker
            .as_ref()
            .map(|worker| {
                let mut events = Vec::new();
                while let Some(event) = worker.try_recv() {
                    events.push(event);
                }
                events
            })
            .unwrap_or_default();
        if events.is_empty() {
            return;
        }

        let mut changed = false;
        for event in events {
            if event.generation != self.upscale_probe_generation {
                continue;
            }
            // page_id stays in `probed_page_ids` so the page is never re-probed.
            let _ = event.page_id;
            self.session.upscale_probe_in_flight =
                self.session.upscale_probe_in_flight.saturating_sub(1);
            match event.outcome {
                UpscaleProbeOutcome::Measured(result) => {
                    self.session.upscale_probe_failures = 0;
                    self.session.probe_page_results.push(result);
                }
                UpscaleProbeOutcome::NoUsableTiles => {
                    // Blank/tiny pages are not GPU failures and do not consume
                    // the 3-measured-page quota; subsequent pages fill the slot.
                }
                UpscaleProbeOutcome::BenchUnavailable => {
                    self.session.upscale_probe_failures =
                        self.session.upscale_probe_failures.saturating_add(1);
                }
            }
            changed = true;
        }

        if changed && self.session.book_upscale_decision.is_none() {
            self.maybe_finalize_upscale_decision();
        }
    }

    fn maybe_finalize_upscale_decision(&mut self) {
        let page_count = self
            .session
            .source
            .as_ref()
            .map_or(0, |source| source.page_count());
        let skipped_cover = should_skip_cover_page(0, page_count, self.settings.prefetch_enabled);
        let ready = probe_decision_ready(
            self.session.probe_page_results.len(),
            self.session.upscale_probe_in_flight,
            self.session.probed_page_ids.len(),
            page_count,
            skipped_cover,
        );
        if !ready {
            return;
        }

        let count = self.session.probe_page_results.len() as f64;
        let mean_neural = self
            .session
            .probe_page_results
            .iter()
            .map(|result| result.score_neural)
            .sum::<f64>()
            / count;
        let mean_fsr = self
            .session
            .probe_page_results
            .iter()
            .map(|result| result.score_fsr)
            .sum::<f64>()
            / count;
        let winner = decide(mean_neural, mean_fsr);
        self.session.book_upscale_decision = Some(winner);
        self.egui_ctx.request_repaint();
        self.persist_upscale_decision(winner, mean_neural, mean_fsr);
    }

    fn persist_upscale_decision(
        &mut self,
        winner: WgpuUpscaleMethod,
        mean_neural: f64,
        mean_fsr: f64,
    ) {
        let Some(book_id) = self
            .session
            .source
            .as_ref()
            .map(|source| source.book_id().to_owned())
        else {
            return;
        };
        let record = UpscaleProbeRecord {
            winner: winner.token().to_owned(),
            neural_score: mean_neural as f32,
            fsr_score: mean_fsr as f32,
            pages: self.session.probe_page_results.len().min(u8::MAX as usize) as u8,
            version: UPSCALE_PROBE_VERSION,
        };
        let Some((title, total_pages)) = self
            .session
            .source
            .as_ref()
            .map(|source| (source.title().to_owned(), source.page_count()))
        else {
            return;
        };
        // Probe metadata is independent from automatic resume. Ensure only a
        // non-reading shell when auto-save is disabled or has not run yet.
        if let Err(error) = self
            .store
            .ensure_book_record_shell(&book_id, &title, total_pages)
        {
            self.notify_state_save_failed(&error);
            return;
        }
        if let Err(error) = self.store.set_book_upscale_probe(&book_id, record) {
            self.notify_state_save_failed(&error);
        }
    }

    pub(in crate::app) fn book_aware_wgpu_upscale_method(
        &self,
        fallback: WgpuUpscaleMethod,
    ) -> (WgpuUpscaleMethod, UpscaleDecisionOrigin) {
        route_book_upscale(fallback, self.session.book_upscale_decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEURAL: WgpuUpscaleMethod = PROBE_NEURAL_METHOD;
    const FSR: WgpuUpscaleMethod = WgpuUpscaleMethod::WgslFsr1EasuRcas;

    #[test]
    fn decide_prefers_higher_mean() {
        assert_eq!(decide(0.6, 0.5), NEURAL);
        assert_eq!(decide(0.5, 0.6), FSR);
    }

    #[test]
    fn decide_breaks_ties_toward_fsr() {
        assert_eq!(decide(0.5, 0.5), FSR);
        // Gap under PROBE_TIE_MARGIN is treated as a tie, so FSR wins.
        assert_eq!(decide(0.5 + PROBE_TIE_MARGIN * 0.5, 0.5), FSR);
    }

    #[test]
    fn decide_at_exact_margin_is_not_a_tie() {
        // Subtracting from 0.0 is exact, so the gap is exactly PROBE_TIE_MARGIN, which is not
        // strictly less than the margin: the higher mean wins.
        assert_eq!(decide(PROBE_TIE_MARGIN, 0.0), NEURAL);
        assert_eq!(decide(0.0, PROBE_TIE_MARGIN), FSR);
    }

    #[test]
    fn probe_tokens_round_trip_to_methods() {
        assert_eq!(method_for_probe_token(NEURAL.token()), Some(NEURAL));
        assert_eq!(method_for_probe_token(FSR.token()), Some(FSR));
        assert_eq!(method_for_probe_token("anime4k_v32_cnn_x2_m"), None);
        assert_eq!(method_for_probe_token("something_else"), None);
    }

    #[test]
    fn routing_passes_through_non_auto_fallbacks() {
        assert_eq!(
            route_book_upscale(FSR, Some(NEURAL)),
            (FSR, UpscaleDecisionOrigin::User)
        );
        assert_eq!(
            route_book_upscale(WgpuUpscaleMethod::None, Some(NEURAL)),
            (WgpuUpscaleMethod::None, UpscaleDecisionOrigin::User)
        );
    }

    #[test]
    fn routing_uses_decision_only_for_auto() {
        assert_eq!(
            route_book_upscale(WgpuUpscaleMethod::Auto, Some(NEURAL)),
            (NEURAL, UpscaleDecisionOrigin::ProbeAuto)
        );
        assert_eq!(
            route_book_upscale(WgpuUpscaleMethod::Auto, None),
            (WgpuUpscaleMethod::Auto, UpscaleDecisionOrigin::AutoDefault)
        );
    }

    #[test]
    fn blank_early_pages_do_not_stall_probe_enqueue_or_finalization() {
        // 3 pages attempted: 1 blank (NoUsableTiles), 2 measured, 0 in flight.
        // Previously `probed_page_ids.len() == 3` permanently blocked page 4!
        assert!(can_enqueue_more_probes(2, 0, 3, 0));
        assert!(!probe_decision_ready(2, 0, 3, 20, true));

        // While page 4 is in flight (2 + 1 == 3), pause extra enqueues.
        assert!(!can_enqueue_more_probes(2, 1, 4, 0));
        // Once page 4 returns a measurement (3 results), decision finalizes.
        assert!(probe_decision_ready(3, 0, 4, 20, true));

        // A short 4-page book with 2 blank pages and 2 measured pages finalizes
        // once all 4 eligible pages have been attempted and nothing is in flight.
        assert!(probe_decision_ready(2, 0, 4, 4, false));
        // A 2-page book waits while page 2 is still in flight so both pages average.
        assert!(!probe_decision_ready(1, 1, 2, 2, false));
        assert!(probe_decision_ready(2, 0, 2, 2, false));

        // GPU bench unavailability still abandons after PROBE_FAILURE_LIMIT.
        assert!(!can_enqueue_more_probes(0, 0, 3, PROBE_FAILURE_LIMIT));
        // All-blank books stop attempting once PROBE_MAX_ATTEMPTED_PAGES is reached.
        assert!(!can_enqueue_more_probes(0, 0, PROBE_MAX_ATTEMPTED_PAGES, 0));
    }

    #[test]
    fn guarded_probe_catches_panics() {
        let result = guarded_probe(|| panic!("simulated GPU probe panic"));
        assert!(result.is_err());
    }
}
