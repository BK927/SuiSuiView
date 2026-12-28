use super::worker::{restart_guarded, AnimationCommand, DecodeStep, WorkerState, WorkerStream};
use super::*;
use crate::core::source::SharedSource;
use crate::core::state::CpuScaleFilter;
use crate::core::worker::{
    plan_animation, AnimatedFormat, AnimatedFrame, AnimationPlan, PageError, PagePixels,
};
use crossbeam_channel::{bounded, unbounded, Sender};
use std::sync::atomic::AtomicU64;
use std::thread;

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

fn synthetic_stream(delays_ms: &[u64], now: Instant) -> (StreamingAnimation, Vec<AnimatedFrame>) {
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
    let worker = AnimationWorker::try_new(egui::Context::default(), 1, 0).expect("spawn worker");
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

fn wait_for_stream_readahead(app: &mut SuiSuiViewApp, ctx: &egui::Context, page_id: PageId) -> u64 {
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
        from_pan: egui::Vec2::ZERO,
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
    let worker =
        AnimationWorker::try_new(egui::Context::default(), 1, usize::MAX).expect("spawn worker");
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
    let worker =
        AnimationWorker::try_new(egui::Context::default(), 1, usize::MAX).expect("spawn worker");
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

    let all_worker =
        AnimationWorker::try_new(egui::Context::default(), 1, usize::MAX).expect("spawn worker");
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
    for (index, (all_frame, stream_frame)) in all_frames.frames.iter().zip(&streamed).enumerate() {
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
