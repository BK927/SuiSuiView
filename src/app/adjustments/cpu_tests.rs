use super::*;
use crate::app::TextureSampling;
use crate::core::{source::PageId, worker::DecodeOptions};

fn input(page: u32) -> Input {
    Input {
        book: 1,
        key: TextureCacheKey {
            picture: None,
            page: PageCacheKey {
                page_id: PageId(page),
                target_long_edge: 4096,
                decode: DecodeOptions::default(),
            },
            effects: ViewEffects {
                gamma: true,
                ..Default::default()
            },
            sampling: TextureSampling::Linear,
        },
        pixels: PagePixels::Rgba(vec![40, 80, 120, 255].into()),
        size: [1, 1],
        max_texture_side: usize::MAX,
        downscale_filter: CpuScaleFilter::default(),
    }
}

fn mailbox() -> (CpuAdjustmentWorker, Receiver<()>, Sender<Completed>) {
    let (wake, wakes) = bounded(1);
    let (tx, completed) = bounded(2);
    (
        CpuAdjustmentWorker {
            queue: Arc::new(Mutex::new(Queue::default())),
            reserved: Arc::new(AtomicUsize::new(0)),
            wake,
            completed,
        },
        wakes,
        tx,
    )
}

fn completed(job: Job) -> Completed {
    Completed {
        book: job.input.book,
        desired: Desired {
            key: job.input.key,
            max_texture_side: job.input.max_texture_side,
            downscale_filter: job.input.downscale_filter,
            generation: job.generation,
        },
        image: job.input.pixels.to_color_image(job.input.size),
        _reservation: job.reservation,
    }
}

fn run_single(input: Input) -> Completed {
    let (mut worker, wakes, tx) = mailbox();
    assert!(worker.request(input, usize::MAX).unwrap());
    drop(worker.wake);
    run_worker(&worker.queue, &wakes, &tx, &egui::Context::default());
    worker.completed.try_recv().unwrap()
}

fn patterned_pixels(width: usize, height: usize) -> PagePixels {
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&[
                ((x * 7 + y * 3) % 256) as u8,
                ((x * 11 + y * 5 + 19) % 256) as u8,
                ((x * 13 + y * 17 + 37) % 256) as u8,
                255,
            ]);
        }
    }
    PagePixels::Rgba(rgba.into())
}

#[test]
fn cpu_adjustment_evicted_requests_are_retryable_and_bounded() {
    let (mut worker, _wakes, _tx) = mailbox();
    for page in 0..100 {
        assert!(worker.request(input(page), 1024).unwrap());
    }
    {
        let queue = worker.queue.lock().unwrap();
        assert_eq!(queue.pending.len(), MAX_PENDING);
        assert_eq!(queue.wanted.len(), MAX_PENDING);
        assert!(!queue.wanted.contains_key(&(1, input(0).key.page)));
    }
    assert_eq!(worker.reserved.load(Ordering::Acquire), 8 * MAX_PENDING);
    assert!(worker.request(input(0), 1024).unwrap());
    assert_eq!(
        worker
            .queue
            .lock()
            .unwrap()
            .pending
            .last()
            .unwrap()
            .input
            .key,
        input(0).key
    );
}

#[test]
fn cpu_adjustment_reset_releases_pending_sources_and_cancels_running_result() {
    let (mut worker, wakes, tx) = mailbox();
    worker.request(input(0), 1024).unwrap();
    let running = worker.queue.lock().unwrap().pending.pop().unwrap();
    worker.request(input(1), 1024).unwrap();
    worker.retain(1, &[]);
    assert!(worker.queue.lock().unwrap().pending.is_empty());
    assert!(worker.queue.lock().unwrap().wanted.is_empty());
    assert_eq!(worker.reserved.load(Ordering::Acquire), 8);
    assert!(publish(
        &worker.queue,
        &wakes,
        &tx,
        &egui::Context::default(),
        completed(running)
    ));
    assert!(worker.completed.is_empty());
    assert_eq!(worker.reserved.load(Ordering::Acquire), 0);
}

#[test]
fn cpu_adjustment_prunes_changed_effects_pages_and_books() {
    let (mut worker, _wakes, _tx) = mailbox();
    worker.request(input(0), 1024).unwrap();
    worker.request(input(1), 1024).unwrap();
    let mut changed = input(0);
    changed.key.effects.invert_colors = true;
    let changed_key = changed.key;
    worker.request(changed, 1024).unwrap();
    worker.retain(1, &[changed_key]);
    let queue = worker.queue.lock().unwrap();
    assert_eq!(queue.pending.len(), 1);
    assert_eq!(queue.wanted.len(), 1);
    assert_eq!(queue.pending[0].input.key, changed_key);
    drop(queue);
    worker.retain(2, &[changed_key]);
    assert!(worker.queue.lock().unwrap().wanted.is_empty());
    assert_eq!(worker.reserved.load(Ordering::Acquire), 0);
}

#[test]
fn cpu_adjustment_same_values_after_reset_do_not_accept_old_generation() {
    let (mut worker, wakes, tx) = mailbox();
    worker.request(input(0), 1024).unwrap();
    let old = worker.queue.lock().unwrap().pending.pop().unwrap();
    worker.retain(1, &[]);
    worker.request(input(0), 1024).unwrap();
    assert!(publish(
        &worker.queue,
        &wakes,
        &tx,
        &egui::Context::default(),
        completed(old)
    ));
    assert!(worker.completed.is_empty());
    assert_eq!(worker.reserved.load(Ordering::Acquire), 8);
}

#[test]
fn cpu_adjustment_reservation_survives_completion_transfer_and_pressure_recovers() {
    let (mut worker, wakes, tx) = mailbox();
    worker.request(input(0), 12).unwrap();
    let job = worker.queue.lock().unwrap().pending.pop().unwrap();
    assert!(publish(
        &worker.queue,
        &wakes,
        &tx,
        &egui::Context::default(),
        completed(job)
    ));
    assert_eq!(worker.reserved.load(Ordering::Acquire), 8);
    assert!(!worker.request(input(1), 12).unwrap());
    assert!(!worker
        .queue
        .lock()
        .unwrap()
        .wanted
        .contains_key(&(1, input(1).key.page)));
    let ready = worker.completed.try_recv().unwrap();
    assert_eq!(worker.reserved.load(Ordering::Acquire), 8);
    drop(ready);
    assert_eq!(worker.reserved.load(Ordering::Acquire), 0);
    assert!(worker.request(input(1), 12).unwrap());
}

#[test]
fn cpu_adjustment_job_larger_than_budget_runs_only_when_uncontended() {
    let (mut worker, wakes, tx) = mailbox();
    let budget = 7;
    assert_eq!(input(0).reservation_bytes(), Some(8));
    assert!(worker.request(input(0), budget).unwrap());
    let job = worker.queue.lock().unwrap().pending.pop().unwrap();
    assert!(publish(
        &worker.queue,
        &wakes,
        &tx,
        &egui::Context::default(),
        completed(job)
    ));
    assert_eq!(worker.reserved.load(Ordering::Acquire), 8);
    assert!(!worker.request(input(1), budget).unwrap());
    assert!(!worker
        .queue
        .lock()
        .unwrap()
        .wanted
        .contains_key(&(1, input(1).key.page)));
    let ready = worker.completed.try_recv().unwrap();
    drop(ready);
    assert_eq!(worker.reserved.load(Ordering::Acquire), 0);
    assert!(worker.request(input(1), budget).unwrap());
}

#[test]
fn cpu_adjustment_reservation_matches_peak_buffers() {
    let tone_only = input(0);
    assert_eq!(tone_only.reservation_bytes(), Some(8));

    let mut transform_only = input(0);
    transform_only.key.effects.transform.rotation_quadrants = 1;
    assert_eq!(transform_only.reservation_bytes(), Some(12));

    let mut flip_only = input(0);
    flip_only.key.effects.transform.flip_vertical = true;
    assert_eq!(flip_only.reservation_bytes(), Some(12));

    let mut filtered = input(0);
    filtered.key.effects.filter = ImageFilter::Smooth;
    assert_eq!(filtered.reservation_bytes(), Some(12));

    let mut transformed_and_filtered = input(0);
    transformed_and_filtered
        .key
        .effects
        .transform
        .rotation_quadrants = 3;
    transformed_and_filtered.key.effects.filter = ImageFilter::RcasSharpen;
    assert_eq!(transformed_and_filtered.reservation_bytes(), Some(12));

    let mut overflowing = input(0);
    overflowing.size = [usize::MAX, usize::MAX];
    overflowing.max_texture_side = 64;
    assert_eq!(overflowing.reservation_bytes(), None);
}

#[test]
fn cpu_adjustment_fits_page_to_texture_limit_before_effects() {
    let size = [32, 200];
    let max_texture_side = 64;
    let effects = ViewEffects {
        gamma: true,
        invert_colors: true,
        ..Default::default()
    };
    let pixels = patterned_pixels(size[0], size[1]);
    let expected = apply_effects_to_owned_image(
        color_image_within_texture_limit(&pixels, size, max_texture_side, CpuScaleFilter::Hamming),
        effects,
    );
    let mut request = input(0);
    request.key.effects = effects;
    request.pixels = pixels;
    request.size = size;
    request.max_texture_side = max_texture_side;
    request.downscale_filter = CpuScaleFilter::Hamming;

    let completed = run_single(request);
    assert!(completed.image.size[0] <= max_texture_side);
    assert!(completed.image.size[1] <= max_texture_side);
    assert_eq!(completed.image.size, expected.size);
    assert_eq!(completed.image.pixels, expected.pixels);
}

#[test]
fn cpu_adjustment_within_texture_limit_matches_existing_output() {
    let size = [32, 200];
    let effects = ViewEffects {
        gamma: true,
        invert_colors: true,
        ..Default::default()
    };
    let pixels = patterned_pixels(size[0], size[1]);
    let expected = apply_effects_to_owned_image(pixels.to_color_image(size), effects);
    let mut request = input(0);
    request.key.effects = effects;
    request.pixels = pixels;
    request.size = size;
    request.max_texture_side = 4096;
    request.downscale_filter = CpuScaleFilter::Hamming;

    let completed = run_single(request);
    assert_eq!(completed.image.size, size);
    assert_eq!(completed.image.pixels, expected.pixels);
}

#[test]
fn cpu_adjustment_reservation_uses_texture_limit_fitted_size() {
    let size = [32, 200];
    let fitted = fit_size_within_limit(size, 64);
    let source_bytes = size[0] * size[1] * 4;
    let fitted_bytes = fitted[0] * fitted[1] * 4;
    // The pinned source, its full-size RGBA expansion, and the resized output
    // beside its ColorImage copy, all alive while the page is fitted.
    let fitting_peak = source_bytes + source_bytes + fitted_bytes * 2;
    let mut request = input(0);
    request.pixels = patterned_pixels(size[0], size[1]);
    request.size = size;
    request.max_texture_side = 64;
    request.key.effects = ViewEffects {
        gamma: true,
        ..Default::default()
    };
    assert_eq!(request.reservation_bytes(), Some(fitting_peak));

    request.key.effects.transform.rotation_quadrants = 1;
    assert_eq!(request.reservation_bytes(), Some(fitting_peak));

    // A Luma page is pinned at one byte per pixel but still expands to RGBA.
    let luma_bytes = size[0] * size[1];
    request.pixels = PagePixels::Luma(vec![128; luma_bytes].into());
    assert_eq!(
        request.reservation_bytes(),
        Some(luma_bytes + source_bytes + fitted_bytes * 2)
    );

    // Within the limit the page converts straight to its output.
    request.max_texture_side = 4096;
    request.key.effects.transform.rotation_quadrants = 0;
    assert_eq!(request.reservation_bytes(), Some(luma_bytes + source_bytes));
}

#[test]
fn cpu_adjustment_changed_texture_limit_replaces_pending_page() {
    let (mut worker, _wakes, _tx) = mailbox();
    worker.request(input(0), 1024).unwrap();
    let mut changed = input(0);
    changed.max_texture_side = 64;
    worker.request(changed, 1024).unwrap();
    let queue = worker.queue.lock().unwrap();
    assert_eq!(queue.pending.len(), 1);
    assert_eq!(queue.pending[0].input.max_texture_side, 64);
}

#[test]
fn cpu_adjustment_overflowing_page_does_not_poison_worker() {
    let (mut worker, _wakes, _tx) = mailbox();
    let mut overflowing = input(0);
    overflowing.size = [usize::MAX, usize::MAX];
    assert!(matches!(
        worker.request(overflowing, 1024),
        Err(RequestError::PageTooLarge)
    ));
    assert!(worker.queue.lock().unwrap().wanted.is_empty());
    assert_eq!(worker.reserved.load(Ordering::Acquire), 0);
    assert!(worker.request(input(0), 1024).unwrap());
}

#[test]
fn cpu_adjustment_worker_checks_cancellation_before_expanding_pixels() {
    let (mut worker, wakes, tx) = mailbox();
    let mut invalid_if_computed = input(0);
    invalid_if_computed.size = [2, 2];
    worker.request(invalid_if_computed, 1024).unwrap();
    // Deliberately retain the old pending allocation to exercise the worker's
    // independent generation check, rather than the UI's normal queue pruning.
    worker.queue.lock().unwrap().wanted.clear();
    drop(worker.wake);
    run_worker(&worker.queue, &wakes, &tx, &egui::Context::default());
    assert!(worker.completed.is_empty());
    assert_eq!(worker.reserved.load(Ordering::Acquire), 0);
}

#[test]
fn cpu_adjustment_completed_channel_is_bounded_and_cancel_wakes_blocked_publish() {
    let (mut worker, wakes, tx) = mailbox();
    let ctx = egui::Context::default();
    for page in 0..2 {
        worker.request(input(page), 1024).unwrap();
        let job = worker.queue.lock().unwrap().pending.pop().unwrap();
        assert!(publish(&worker.queue, &wakes, &tx, &ctx, completed(job)));
    }
    assert!(worker.completed.is_full());
    worker.request(input(2), 1024).unwrap();
    let job = worker.queue.lock().unwrap().pending.pop().unwrap();
    let queue = worker.queue.clone();
    let thread = std::thread::spawn(move || publish(&queue, &wakes, &tx, &ctx, completed(job)));
    worker.retain(1, &[]);
    assert!(thread.join().unwrap());
    assert_eq!(worker.completed.len(), 2);
    while let Ok(ready) = worker.completed.try_recv() {
        drop(ready);
    }
    assert_eq!(worker.reserved.load(Ordering::Acquire), 0);
}

#[test]
fn cpu_adjustment_disconnected_worker_reports_failure() {
    let (mut worker, wakes, _tx) = mailbox();
    drop(wakes);
    assert!(matches!(
        worker.request(input(0), 1024),
        Err(RequestError::Unavailable(_))
    ));
}
