use crate::app::{PageCacheKey, SuiSuiViewApp, TextureCacheKey, TextureEntry, ViewMode};
use crate::core::effects::{apply_effects_to_owned_image, ImageFilter, ViewEffects};
use crate::core::state::CpuScaleFilter;
use crate::core::worker::{
    color_image_within_texture_limit, fit_size_within_limit, PagePixels, PreparedPage,
};
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const MAX_PENDING: usize = 8;
type RequestId = (u64, PageCacheKey);

struct Input {
    book: u64,
    key: TextureCacheKey,
    pixels: PagePixels,
    size: [usize; 2],
    max_texture_side: usize,
    downscale_filter: CpuScaleFilter,
}

impl Input {
    fn fitted_size(&self) -> Option<[usize; 2]> {
        let within_limit = self.max_texture_side == 0
            || (self.size[0] <= self.max_texture_side && self.size[1] <= self.max_texture_side);
        if within_limit {
            return Some(self.size);
        }
        let long_edge = self.size[0].max(self.size[1]).max(1) as u64;
        let limit = self.max_texture_side as u64;
        let half = long_edge / 2;
        let fits_u64 = |side: usize| {
            (side as u64)
                .checked_mul(limit)
                .and_then(|scaled| scaled.checked_add(half))
                .is_some()
        };
        if !fits_u64(self.size[0]) || !fits_u64(self.size[1]) {
            return None;
        }
        Some(fit_size_within_limit(self.size, self.max_texture_side))
    }

    fn reservation_bytes(&self) -> Option<usize> {
        let fitted = self.fitted_size()?;
        let rgba = fitted[0].checked_mul(fitted[1])?.checked_mul(4)?;
        let transform = self.key.effects.transform;
        // The worker expands the fitted image to one RGBA buffer and needs one
        // more full buffer only for a non-identity transform or a filter pass.
        let extra_buffer = self.key.effects.filter != ImageFilter::None
            || !transform.rotation_quadrants.is_multiple_of(4)
            || transform.flip_horizontal
            || transform.flip_vertical;
        let buffers = if extra_buffer { 2 } else { 1 };
        let effects_peak = rgba.checked_mul(buffers)?;
        // Fitting an oversized page first expands it to one full-size RGBA
        // buffer (`to_rgba_vec`, four bytes per pixel even for a Luma page),
        // which lives beside the resized output and its `ColorImage` copy
        // until the resize returns.
        let fit_peak = if fitted == self.size {
            0
        } else {
            self.size[0]
                .checked_mul(self.size[1])?
                .checked_mul(4)?
                .checked_add(rgba.checked_mul(2)?)?
        };
        self.pixels
            .byte_len()
            .checked_add(effects_peak.max(fit_peak))
    }
}

/// Keep accounting alive through the completed channel, including stale results.
struct Reservation {
    bytes: usize,
    used: Arc<AtomicUsize>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Desired {
    key: TextureCacheKey,
    max_texture_side: usize,
    downscale_filter: CpuScaleFilter,
    generation: u64,
}

struct Job {
    input: Input,
    generation: u64,
    reservation: Reservation,
}

struct Completed {
    book: u64,
    desired: Desired,
    image: egui::ColorImage,
    _reservation: Reservation,
}

#[derive(Default)]
struct Queue {
    pending: Vec<Job>,
    wanted: HashMap<RequestId, Desired>,
    generation: u64,
}

impl Queue {
    fn is_current(&self, book: u64, desired: Desired) -> bool {
        self.wanted.get(&(book, desired.key.page)) == Some(&desired)
    }

    fn remove(&mut self, book: u64, desired: Desired) {
        if self.is_current(book, desired) {
            self.wanted.remove(&(book, desired.key.page));
        }
    }

    fn retain(&mut self, book: u64, keys: &[TextureCacheKey]) {
        self.wanted
            .retain(|(old_book, _), wanted| *old_book == book && keys.contains(&wanted.key));
        self.pending.retain(|job| {
            self.wanted.get(&(job.input.book, job.input.key.page))
                == Some(&Desired {
                    key: job.input.key,
                    max_texture_side: job.input.max_texture_side,
                    downscale_filter: job.input.downscale_filter,
                    generation: job.generation,
                })
        });
    }
}

#[derive(Debug)]
enum RequestError {
    PageTooLarge,
    Unavailable(String),
}

/// A latest-value mailbox per visible page; dragging a control never queues every value.
pub(super) struct CpuAdjustmentWorker {
    queue: Arc<Mutex<Queue>>,
    reserved: Arc<AtomicUsize>,
    wake: Sender<()>,
    completed: Receiver<Completed>,
}

struct WakeOnExit(egui::Context);

impl Drop for WakeOnExit {
    fn drop(&mut self) {
        self.0.request_repaint();
    }
}

impl CpuAdjustmentWorker {
    fn new(ctx: egui::Context) -> Result<Self, String> {
        let queue = Arc::new(Mutex::new(Queue::default()));
        let worker_queue = queue.clone();
        let (wake, wakes) = bounded(1);
        let (tx, completed) = bounded(2);
        std::thread::Builder::new()
            .name("suisuiview-cpu-adjustment".into())
            .spawn(move || {
                let _wake_on_exit = WakeOnExit(ctx.clone());
                run_worker(&worker_queue, &wakes, &tx, &ctx);
            })
            .map_err(|error| format!("CPU adjustment worker could not start: {error}"))?;
        Ok(Self {
            queue,
            reserved: Arc::new(AtomicUsize::new(0)),
            wake,
            completed,
        })
    }

    /// False means temporary pressure from other jobs, not a permanent failure.
    fn request(&mut self, input: Input, budget: usize) -> Result<bool, RequestError> {
        let bytes = input
            .reservation_bytes()
            .ok_or(RequestError::PageTooLarge)?;
        let mut queue = self.queue.lock().map_err(|_| {
            RequestError::Unavailable("CPU adjustment queue is unavailable".to_owned())
        })?;
        let id = (input.book, input.key.page);
        if queue.wanted.get(&id).is_some_and(|wanted| {
            wanted.key == input.key
                && wanted.max_texture_side == input.max_texture_side
                && wanted.downscale_filter == input.downscale_filter
        }) {
            return Ok(true);
        }
        queue.wanted.remove(&id);
        queue
            .pending
            .retain(|old| (old.input.book, old.input.key.page) != id);
        if queue.pending.len() == MAX_PENDING {
            let old = queue.pending.remove(0);
            queue.remove(
                old.input.book,
                Desired {
                    key: old.input.key,
                    max_texture_side: old.input.max_texture_side,
                    downscale_filter: old.input.downscale_filter,
                    generation: old.generation,
                },
            );
        }
        let used = self.reserved.load(Ordering::Acquire);
        // Oversized jobs run alone; smaller jobs share whatever budget remains.
        let fits = if bytes <= budget {
            bytes <= budget.saturating_sub(used)
        } else {
            used == 0
        };
        if !fits {
            return Ok(false);
        }
        self.reserved.fetch_add(bytes, Ordering::AcqRel);
        let reservation = Reservation {
            bytes,
            used: self.reserved.clone(),
        };
        queue.generation = queue.generation.wrapping_add(1);
        let generation = queue.generation;
        queue.wanted.insert(
            id,
            Desired {
                key: input.key,
                max_texture_side: input.max_texture_side,
                downscale_filter: input.downscale_filter,
                generation,
            },
        );
        queue.pending.push(Job {
            input,
            generation,
            reservation,
        });
        drop(queue);
        match self.wake.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => Ok(true),
            Err(TrySendError::Disconnected(())) => Err(RequestError::Unavailable(
                "CPU adjustment worker stopped".to_owned(),
            )),
        }
    }

    fn retain(&self, book: u64, keys: &[TextureCacheKey]) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.retain(book, keys);
        }
        // A full completion channel can leave the worker waiting. Wake it only
        // if it may need to discard its now-stale completed image.
        if self.completed.is_full() {
            let _ = self.wake.try_send(());
        }
    }
}

fn run_worker(
    queue: &Mutex<Queue>,
    wakes: &Receiver<()>,
    tx: &Sender<Completed>,
    ctx: &egui::Context,
) {
    while wakes.recv().is_ok() {
        loop {
            let job = {
                let Ok(mut queue) = queue.lock() else { return };
                queue.pending.pop()
            };
            let Some(job) = job else { break };
            let desired = Desired {
                key: job.input.key,
                max_texture_side: job.input.max_texture_side,
                downscale_filter: job.input.downscale_filter,
                generation: job.generation,
            };
            if !queue
                .lock()
                .is_ok_and(|queue| queue.is_current(job.input.book, desired))
            {
                continue;
            }
            let image = color_image_within_texture_limit(
                &job.input.pixels,
                job.input.size,
                job.input.max_texture_side,
                job.input.downscale_filter,
            );
            let image = apply_effects_to_owned_image(image, job.input.key.effects);
            let completed = Completed {
                book: job.input.book,
                desired,
                image,
                _reservation: job.reservation,
            };
            // Release the pinned source before handing over its complete result;
            // the conservative reservation stays until upload or rejection.
            drop(job.input);
            if !publish(queue, wakes, tx, ctx, completed) {
                return;
            }
        }
    }
}

fn publish(
    queue: &Mutex<Queue>,
    wakes: &Receiver<()>,
    tx: &Sender<Completed>,
    ctx: &egui::Context,
    mut completed: Completed,
) -> bool {
    loop {
        {
            let Ok(queue) = queue.lock() else {
                return false;
            };
            if !queue.is_current(completed.book, completed.desired) {
                return true;
            }
            match tx.try_send(completed) {
                Ok(()) => {
                    ctx.request_repaint();
                    return true;
                }
                Err(TrySendError::Disconnected(_)) => return false,
                Err(TrySendError::Full(result)) => completed = result,
            }
        }
        // The UI wakes us when it drains or cancels; no completion polling loop.
        if wakes.recv().is_err() {
            return false;
        }
    }
}

/// The correction the next book's first page will need, captured on the UI
/// thread. The thread that decodes that page applies it, so the outgoing book
/// stays on screen until the new one can be shown finished.
#[derive(Clone, Copy)]
pub(in crate::app) struct SeedAdjustment {
    effects: ViewEffects,
    max_texture_side: usize,
}

/// A first page corrected before its book was installed.
#[derive(Clone)]
pub(in crate::app) struct AdjustedSeed {
    effects: ViewEffects,
    image: Arc<egui::ColorImage>,
}

impl SeedAdjustment {
    /// `None` leaves the page to the correction worker: one over the texture
    /// limit needs the worker's memory accounting, and a panic must not turn
    /// into a book that does not open.
    pub(in crate::app) fn apply(self, page: &PreparedPage) -> Option<AdjustedSeed> {
        let size = page.image_size();
        if size[0].max(size[1]) > self.max_texture_side {
            return None;
        }
        let image = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let image =
                color_image_within_texture_limit(&page.pixels, size, 0, CpuScaleFilter::default());
            apply_effects_to_owned_image(image, self.effects)
        }))
        .ok()?;
        Some(AdjustedSeed {
            effects: self.effects,
            image: Arc::new(image),
        })
    }
}

impl SuiSuiViewApp {
    /// `None` when no correction is on, or the GPU applies it while painting.
    /// Tone and filter carry over to the next book; rotation and flips do not.
    pub(in crate::app) fn seed_adjustment(&self) -> Option<SeedAdjustment> {
        let effects =
            self.effects_as_displayed(self.settings.view_adjustments.effects(Default::default()));
        (effects != ViewEffects::default() && !self.can_paint_wgsl_effects()).then(|| {
            SeedAdjustment {
                effects,
                max_texture_side: self.egui_ctx.input(|input| input.max_texture_side),
            }
        })
    }

    /// Upload a corrected first page, unless the corrections changed since.
    pub(in crate::app) fn insert_adjusted_seed(&mut self, page: PageCacheKey, seed: AdjustedSeed) {
        let Some(key) = self
            .adjusted_texture_key(page)
            .filter(|key| key.effects == seed.effects)
        else {
            return;
        };
        let byte_size = seed.image.pixels.len().saturating_mul(4);
        let texture = self.egui_ctx.load_texture(
            "adjusted-page",
            seed.image,
            crate::app::texture_options_for_sampling(key.sampling),
        );
        self.session
            .textures
            .put(key, TextureEntry { texture, byte_size });
    }

    pub(in crate::app) fn request_cpu_adjustment(
        &mut self,
        key: TextureCacheKey,
        pixels: PagePixels,
        size: [usize; 2],
        max_texture_side: usize,
        downscale_filter: CpuScaleFilter,
    ) -> Result<(), String> {
        if let Some(error) = &self.adjustments.cpu_error {
            return Err(error.clone());
        }
        let input = Input {
            book: self.gpu_paint_book_key(),
            key,
            pixels,
            size,
            max_texture_side,
            downscale_filter,
        };
        let budget = self.texture_cache_budget_bytes();
        if input.reservation_bytes().is_none() {
            return Err(self.i18n().text("adjust.cpu_page_too_large"));
        }
        if self.adjustments.cpu.is_none() {
            match CpuAdjustmentWorker::new(self.egui_ctx.clone()) {
                Ok(worker) => self.adjustments.cpu = Some(worker),
                Err(error) => {
                    self.adjustments.cpu_error = Some(error.clone());
                    return Err(error);
                }
            }
        }
        match self
            .adjustments
            .cpu
            .as_mut()
            .unwrap()
            .request(input, budget)
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                // The old running operation is allowed to finish. Retry only
                // while this page is still requesting a correction.
                self.egui_ctx
                    .request_repaint_after(std::time::Duration::from_millis(25));
                Ok(())
            }
            Err(RequestError::PageTooLarge) => Err(self.i18n().text("adjust.cpu_page_too_large")),
            Err(RequestError::Unavailable(error)) => {
                self.adjustments.cpu = None;
                self.adjustments.cpu_error = Some(error.clone());
                Err(error)
            }
        }
    }

    pub(in crate::app) fn prune_cpu_adjustments(&mut self) {
        if !self.session.adjusted_on_screen.is_empty() {
            let visible = self.visible_page_indices();
            let on = self.display_effects() != ViewEffects::default();
            let source = self.session.source.as_ref();
            self.session.adjusted_on_screen.retain(|page, _| {
                on && source
                    .and_then(|source| source.page_index_for_id(*page))
                    .is_some_and(|index| visible.contains(&index))
            });
        }
        let Some(worker) = self.adjustments.cpu.as_ref() else {
            return;
        };
        let book = self.gpu_paint_book_key();
        let effects = self.display_effects();
        if self.session.source.is_none() || effects == ViewEffects::default() {
            worker.retain(book, &[]);
            return;
        }
        let mut keys = Vec::new();
        let max_texture_side = self.egui_ctx.input(|input| input.max_texture_side);
        let downscale_filter = self.settings.expert_downscale.cpu.filter();
        let mut add_page = |index, target| {
            if let Some(page) = self
                .page_key_at(index, target)
                .and_then(|key| self.best_page_key(key))
            {
                let key = TextureCacheKey {
                    picture: None,
                    page,
                    effects,
                    sampling: self.texture_sampling_for_page_key(page),
                };
                if self
                    .session
                    .decoded_pages
                    .peek(&page)
                    .is_some_and(|decoded| {
                        // WGSL-painted pages adjust on the GPU and never ask.
                        !self.page_uses_wgsl_paint(decoded.image_size(), max_texture_side)
                            && Input {
                                book,
                                key,
                                pixels: decoded.pixels.clone(),
                                size: decoded.image_size(),
                                max_texture_side,
                                downscale_filter,
                            }
                            .reservation_bytes()
                            .is_some()
                    })
                {
                    keys.push(key);
                }
            }
        };
        for index in self.visible_page_indices() {
            add_page(index, self.session.target_long_edge);
        }
        for index in self.upcoming_turn_indices() {
            add_page(index, self.session.target_long_edge);
        }
        if let Some(transition) = &self.session.transition {
            for &index in &transition.from_indices {
                add_page(index, transition.target_long_edge);
            }
        }
        worker.retain(book, &keys);
    }

    /// The corrected texture a decoded page is painted from, or `None` when it
    /// needs none: no correction is on, or the GPU applies it while painting.
    fn adjusted_texture_key(&self, page: PageCacheKey) -> Option<TextureCacheKey> {
        let effects = self.display_effects();
        if effects == ViewEffects::default() {
            return None;
        }
        let size = self.session.decoded_pages.peek(&page)?.image_size();
        let max_texture_side = self.egui_ctx.input(|input| input.max_texture_side);
        (!self.page_uses_wgsl_paint(size, max_texture_side)).then(|| TextureCacheKey {
            picture: None,
            page,
            effects,
            sampling: self.texture_sampling_for_page_key(page),
        })
    }

    /// Whether showing this decoded page would not have to wait for its
    /// correction. A page that cannot be corrected counts as settled: waiting
    /// would never end, and painting it says what is wrong.
    pub(in crate::app) fn page_adjustment_settled(&self, page: PageCacheKey) -> bool {
        let Some(key) = self.adjusted_texture_key(page) else {
            return true;
        };
        if self.session.textures.peek(&key).is_some() || self.adjustments.cpu_error.is_some() {
            return true;
        }
        self.session
            .decoded_pages
            .peek(&page)
            .is_some_and(|decoded| {
                Input {
                    book: self.gpu_paint_book_key(),
                    key,
                    pixels: decoded.pixels.clone(),
                    size: decoded.image_size(),
                    max_texture_side: self.egui_ctx.input(|input| input.max_texture_side),
                    downscale_filter: self.settings.expert_downscale.cpu.filter(),
                }
                .reservation_bytes()
                .is_none()
            })
    }

    /// Pages of the turn being made, or else of the next one in the reading
    /// direction. Empty in the strip, which has no turns.
    pub(in crate::app) fn upcoming_turn_indices(&self) -> Vec<usize> {
        if self.view_mode == ViewMode::VerticalStrip {
            return Vec::new();
        }
        let target = match self.session.pending_page_turn {
            Some(pending) => Some(pending.target),
            None if self.settings.prefetch_enabled => self
                .page_turn_target_from(self.session.current_page, self.session.last_nav_direction),
            None => None,
        };
        target.map_or_else(Vec::new, |page| self.spread_indices_for(page))
    }

    /// Correct the upcoming pages before they are shown. A page turn waits for
    /// the corrected picture (`page_turn_target_ready`), so without this every
    /// turn would take that long; it costs one more corrected turn in memory.
    pub(in crate::app) fn request_upcoming_cpu_adjustments(&mut self) {
        if self.display_effects() == ViewEffects::default() || self.adjustments.cpu_error.is_some()
        {
            return;
        }
        let target_long_edge = self.session.target_long_edge;
        let final_key = |app: &Self, index| {
            app.page_key_at(index, target_long_edge)
                .and_then(|key| app.final_quality_page_key(key))
        };
        // The pages on screen come first, and while a slider is dragged they
        // change with every step: a neighbour would only delay them.
        if self.session.pending_page_turn.is_none()
            && (self.egui_ctx.input(|input| input.pointer.any_down())
                || !self.visible_page_indices().into_iter().all(|index| {
                    final_key(self, index).is_some_and(|key| self.page_adjustment_settled(key))
                }))
        {
            return;
        }
        let max_texture_side = self.egui_ctx.input(|input| input.max_texture_side);
        let downscale_filter = self.settings.expert_downscale.cpu.filter();
        for index in self.upcoming_turn_indices() {
            let Some(page) = final_key(self, index) else {
                continue;
            };
            if self.page_adjustment_settled(page) {
                continue;
            }
            let (Some(key), Some(decoded)) = (
                self.adjusted_texture_key(page),
                self.session.decoded_pages.peek(&page).cloned(),
            ) else {
                continue;
            };
            // A failure is reported when the page itself is painted.
            let _ = self.request_cpu_adjustment(
                key,
                decoded.pixels.clone(),
                decoded.image_size(),
                max_texture_side,
                downscale_filter,
            );
        }
    }

    pub(in crate::app) fn drain_cpu_adjustments(&mut self, ctx: &egui::Context) {
        self.prune_cpu_adjustments();
        let Some(worker) = self.adjustments.cpu.as_mut() else {
            return;
        };
        let mut uploaded = false;
        let mut stopped = false;
        loop {
            let result = match worker.completed.try_recv() {
                Ok(result) => result,
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    stopped = true;
                    break;
                }
            };
            let _ = worker.wake.try_send(());
            let valid = worker.queue.lock().is_ok_and(|mut queue| {
                let valid = queue.is_current(result.book, result.desired);
                queue.remove(result.book, result.desired);
                valid
            });
            if !valid {
                continue;
            }
            let key = result.desired.key;
            let byte_size = result.image.pixels.len().saturating_mul(4);
            let texture = ctx.load_texture(
                "adjusted-page",
                result.image,
                crate::app::texture_options_for_sampling(key.sampling),
            );
            self.session
                .textures
                .put(key, TextureEntry { texture, byte_size });
            uploaded = true;
            break;
        }
        if !worker.completed.is_empty() {
            ctx.request_repaint();
        }
        if stopped {
            self.adjustments.cpu = None;
            self.adjustments.cpu_error = Some("CPU adjustment worker stopped".to_owned());
            ctx.request_repaint();
        }
        if uploaded {
            self.prune_texture_cache();
        }
    }

    /// As after the worker stopped for good.
    #[cfg(test)]
    pub(in crate::app) fn fail_cpu_adjustments(&mut self) {
        self.adjustments.cpu = None;
        self.adjustments.cpu_error = Some("CPU adjustment worker stopped".to_owned());
    }

    /// Whether the worker has this exact request queued or running.
    #[cfg(test)]
    pub(in crate::app) fn cpu_adjustment_wanted(&self, key: TextureCacheKey) -> bool {
        let book = self.gpu_paint_book_key();
        self.adjustments.cpu.as_ref().is_some_and(|worker| {
            worker.queue.lock().is_ok_and(|queue| {
                queue
                    .wanted
                    .get(&(book, key.page))
                    .is_some_and(|wanted| wanted.key == key)
            })
        })
    }
}

#[cfg(test)]
#[path = "cpu_tests.rs"]
mod tests;
