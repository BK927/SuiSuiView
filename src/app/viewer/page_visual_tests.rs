//! How `page_visual` picks a page's texture path, without a GPU or a window.
use crate::app::runtime::{AppRuntime, StartupReveal};
use crate::app::viewer::PageVisual;
use crate::app::{SuiSuiViewApp, TextureCacheKey};
use crate::core::source::{BookSource, SourceError};
use crate::core::state::StateStore;
use crate::core::worker::{DecodeBackend, PagePixels, PreparedPage};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct OneGifBook {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl BookSource for OneGifBook {
    fn title(&self) -> &str {
        "animated"
    }
    fn source_path(&self) -> &Path {
        &self.path
    }
    fn book_id(&self) -> &str {
        "animated-texture-reuse"
    }
    fn page_count(&self) -> usize {
        1
    }
    fn page_name(&self, index: usize) -> Option<&str> {
        (index == 0).then_some("page.gif")
    }
    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(self.bytes.clone())
    }
}

/// A two-frame GIF cut inside its second frame: the header walk calls it
/// animated, but its frames never decode.
fn truncated_animated_gif() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let palette = [255, 0, 0, 0, 0, 255];
        let mut encoder = gif::Encoder::new(&mut bytes, 8, 8, &palette).unwrap();
        for i in 0..2u8 {
            let frame = gif::Frame::from_indexed_pixels(8, 8, vec![i; 64], None);
            encoder.write_frame(&frame).unwrap();
        }
    }
    bytes.truncate(bytes.len() - 4);
    assert!(crate::core::worker::detect_animated_format(&bytes).is_some());
    let plan = crate::core::worker::plan_animation(
        Arc::from(bytes.as_slice()),
        1024,
        crate::core::worker::DecodeOptions::default(),
        usize::MAX,
        &|| false,
    );
    assert!(!matches!(
        plan,
        Ok(crate::core::worker::AnimationPlan::AllFrames(_)
            | crate::core::worker::AnimationPlan::Stream(_))
    ));
    bytes
}

fn ready_texture_id(visual: PageVisual) -> egui::TextureId {
    match visual {
        PageVisual::Ready { texture, .. } => texture.id(),
        _ => panic!("expected the page's static texture"),
    }
}

/// An animated page whose frames are not playing must behave like a static
/// page: one texture upload, then texture-cache hits.
#[test]
fn animated_page_without_playable_frames_reuses_its_static_texture() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("suisuiview-app-anim-texture-{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = egui::Context::default();
    let mut app = SuiSuiViewApp::new(
        AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
        StateStore::open_in(&dir),
        None,
        None,
        None,
    );
    app.session.source = Some(Arc::new(OneGifBook {
        path: dir.join("animated.cbz"),
        bytes: truncated_animated_gif(),
    }));
    app.session.book_id = Some("animated-texture-reuse".to_owned());
    let target = app.session.target_long_edge;
    let key = app.page_key_at(0, target).expect("page key");
    app.session.decoded_pages.put(
        key,
        Arc::new(PreparedPage {
            pixels: PagePixels::Rgba(Arc::new(vec![255; 8 * 8 * 4])),
            original_width: 8,
            original_height: 8,
            display_width: 8,
            display_height: 8,
            byte_size: 8 * 8 * 4,
            target_long_edge: target,
            decode_backend: DecodeBackend::ImageCrate,
            notice: None,
            is_animated: true,
        }),
    );

    // Frames loading: the first frame is uploaded once, then reused.
    let first = ready_texture_id(app.page_visual(&ctx, 0, target));
    assert!(app.session.animations.is_tracked(key.page_id));
    assert_eq!(ready_texture_id(app.page_visual(&ctx, 0, target)), first);

    // Frames failed to decode: still the same static texture.
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.session.animations.is_tracked(key.page_id) {
        assert!(Instant::now() < deadline, "animation worker did not report");
        std::thread::sleep(Duration::from_millis(5));
        app.drive_animations(&ctx);
    }
    assert_eq!(ready_texture_id(app.page_visual(&ctx, 0, target)), first);
    assert_eq!(ready_texture_id(app.page_visual(&ctx, 0, target)), first);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

struct OneStaticBook {
    path: PathBuf,
}

impl BookSource for OneStaticBook {
    fn title(&self) -> &str {
        "static"
    }
    fn source_path(&self) -> &Path {
        &self.path
    }
    fn book_id(&self) -> &str {
        "oversized-static"
    }
    fn page_count(&self) -> usize {
        1
    }
    fn page_name(&self, index: usize) -> Option<&str> {
        (index == 0).then_some("page.png")
    }
    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        unreachable!("the decoded page is inserted directly")
    }
}

fn static_page(size: [usize; 2], target_long_edge: u32) -> Arc<PreparedPage> {
    let byte_size = size[0] * size[1] * 4;
    Arc::new(PreparedPage {
        pixels: PagePixels::Rgba(Arc::new(vec![200; byte_size])),
        original_width: size[0],
        original_height: size[1],
        display_width: size[0],
        display_height: size[1],
        byte_size,
        target_long_edge,
        decode_backend: DecodeBackend::ImageCrate,
        notice: None,
        is_animated: false,
    })
}

/// On the default WGPU renderer a page over the texture limit cannot be a WGSL
/// source, and its adjustments must not run on the UI thread at paint time:
/// they go to the CPU worker, and a control drag keeps the last rendering.
#[test]
fn oversized_page_with_wgsl_effects_adjusts_on_the_cpu_worker() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("suisuiview-app-oversized-{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = egui::Context::default();
    let mut app = SuiSuiViewApp::new(
        AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
        StateStore::open_in(&dir),
        None,
        None,
        None,
    );
    app.gpu_effects_available = true;
    app.gpu_target_format = Some(wgpu::TextureFormat::Bgra8Unorm);
    assert!(app.can_paint_wgsl_effects());
    app.session.source = Some(Arc::new(OneStaticBook {
        path: dir.join("book.cbz"),
    }));
    app.session.book_id = Some("oversized-static".to_owned());
    app.session.effects.invert_colors = true;
    let target = app.session.target_long_edge;
    let key = app.page_key_at(0, target).expect("page key");
    let texture_key = |app: &SuiSuiViewApp| TextureCacheKey {
        picture: None,
        page: key,
        effects: app.display_effects(),
        sampling: app.texture_sampling_for_page_key(key),
    };
    let max_side = ctx.input(|input| input.max_texture_side);

    // A page at the limit is a WGSL source, effects and all.
    app.session
        .decoded_pages
        .put(key, static_page([4, max_side], target));
    assert!(matches!(
        app.page_visual(&ctx, 0, target),
        PageVisual::ReadyGpu { .. }
    ));

    // One row more: the worker is asked, and nothing was adjusted here.
    let size = [4, max_side + 1];
    app.session
        .decoded_pages
        .put(key, static_page(size, target));
    assert!(matches!(
        app.page_visual(&ctx, 0, target),
        PageVisual::Loading { .. }
    ));
    assert!(app.cpu_adjustment_wanted(texture_key(&app)));
    assert_eq!(app.session.textures.len(), 0);

    let deadline = Instant::now() + Duration::from_secs(20);
    let adjusted = loop {
        app.drain_cpu_adjustments(&ctx);
        if let PageVisual::Ready { texture, .. } = app.page_visual(&ctx, 0, target) {
            break texture;
        }
        assert!(Instant::now() < deadline, "CPU adjustment did not finish");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        adjusted.size(),
        crate::core::worker::fit_size_within_limit(size, max_side)
    );

    // A slider drag: the last rendering stays while the worker takes the
    // new value.
    app.session.effects.tone.brightness_pct = 10;
    assert_eq!(
        ready_texture_id(app.page_visual(&ctx, 0, target)),
        adjusted.id()
    );
    assert!(app.cpu_adjustment_wanted(texture_key(&app)));

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A book on the Glow renderer, where the CPU worker applies corrections.
fn corrected_book_app(name: &str, pages: usize) -> (SuiSuiViewApp, egui::Context, PathBuf) {
    struct Book {
        path: PathBuf,
        pages: usize,
    }
    impl BookSource for Book {
        fn title(&self) -> &str {
            "corrected"
        }
        fn source_path(&self) -> &Path {
            &self.path
        }
        fn book_id(&self) -> &str {
            "corrected-book"
        }
        fn page_count(&self) -> usize {
            self.pages
        }
        fn page_name(&self, index: usize) -> Option<&str> {
            (index < self.pages).then_some("page.png")
        }
        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            unreachable!("the decoded pages are inserted directly")
        }
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("suisuiview-app-{name}-{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = egui::Context::default();
    let mut app = SuiSuiViewApp::new(
        AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
        StateStore::open_in(&dir),
        None,
        None,
        None,
    );
    assert!(!app.can_paint_wgsl_effects());
    app.session.source = Some(Arc::new(Book {
        path: dir.join("book.cbz"),
        pages,
    }));
    app.session.book_id = Some("corrected-book".to_owned());
    app.view_mode = crate::app::viewer::ViewMode::Single;
    app.session.effects.invert_colors = true;
    let target = app.session.target_long_edge;
    for index in 0..pages {
        let key = app.page_key_at(index, target).expect("page key");
        app.session
            .decoded_pages
            .put(key, static_page([16, 16], target));
    }
    (app, ctx, dir)
}

/// The parts of a frame that matter here, in the order of `update_frame`.
/// Returns whether the page on screen was painted from a finished texture.
fn corrected_frame(app: &mut SuiSuiViewApp, ctx: &egui::Context) -> bool {
    app.drain_cpu_adjustments(ctx);
    app.commit_pending_page_turn_if_ready();
    let target = app.session.target_long_edge;
    let visual = app.page_visual(ctx, app.session.current_page, target);
    app.prune_cpu_adjustments();
    app.drive_queued_page_turn_after_paint(ctx);
    app.request_upcoming_cpu_adjustments();
    matches!(visual, PageVisual::Ready { .. })
}

fn corrected_texture(app: &SuiSuiViewApp, index: usize) -> bool {
    let page = app
        .page_key_at(index, app.session.target_long_edge)
        .unwrap();
    let key = TextureCacheKey {
        picture: None,
        page,
        effects: app.display_effects(),
        sampling: app.texture_sampling_for_page_key(page),
    };
    app.session.textures.peek(&key).is_some()
}

fn run_until(
    app: &mut SuiSuiViewApp,
    ctx: &egui::Context,
    mut done: impl FnMut(&SuiSuiViewApp, bool) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let painted = corrected_frame(app, ctx);
        if done(app, painted) {
            return;
        }
        assert!(Instant::now() < deadline, "the correction did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_corrected_page_turn_never_shows_the_placeholder() {
    let (mut app, ctx, dir) = corrected_book_app("corrected-turn", 5);
    run_until(&mut app, &ctx, |_, painted| painted);

    // A jump nothing was prepared for: the old page stays until the new one
    // is corrected.
    app.jump_to_page(3, crate::core::worker::NavigationDirection::Forward);
    assert_eq!(app.session.current_page, 0);
    run_until(&mut app, &ctx, |app, painted| {
        assert!(painted, "placeholder on page {}", app.session.current_page);
        app.session.current_page == 3
    });

    // Turning the correction off releases a turn that waits for one.
    app.jump_to_page(1, crate::core::worker::NavigationDirection::Backward);
    assert!(app.session.pending_page_turn.is_some());
    app.session.effects.invert_colors = false;
    assert!(corrected_frame(&mut app, &ctx));
    assert_eq!(app.session.current_page, 1);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_the_next_turn_is_corrected_ahead_and_it_turns_at_once() {
    let (mut app, ctx, dir) = corrected_book_app("corrected-ahead", 5);
    run_until(&mut app, &ctx, |app, _| corrected_texture(app, 1));
    // Settled: nothing further ahead, and nothing done twice.
    for _ in 0..20 {
        corrected_frame(&mut app, &ctx);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!((2..5).all(|index| !corrected_texture(&app, index)));
    assert_eq!(app.session.textures.len(), 2);

    app.next_page();
    assert_eq!(app.session.current_page, 1);
    assert!(app.session.pending_page_turn.is_none());
    assert!(corrected_frame(&mut app, &ctx));

    // While a control is dragged, the page on screen has the worker to itself.
    ctx.input_mut(|input| {
        input.pointer = {
            let mut down = egui::RawInput::default();
            down.events.push(egui::Event::PointerButton {
                pos: egui::pos2(1.0, 1.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            });
            let held = egui::Context::default();
            let _ = held.run(down, |_| {});
            held.input(|input| input.pointer.clone())
        }
    });
    app.session.effects.tone.brightness_pct = 10;
    run_until(&mut app, &ctx, |app, _| corrected_texture(app, 1));
    for _ in 0..20 {
        corrected_frame(&mut app, &ctx);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!corrected_texture(&app, 2));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_turn_does_not_wait_for_a_correction_that_cannot_come() {
    let (mut app, ctx, dir) = corrected_book_app("corrected-unavailable", 3);
    app.fail_cpu_adjustments();
    app.next_page();
    assert_eq!(app.session.current_page, 1);
    assert!(!corrected_frame(&mut app, &ctx));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_page_decoded_again_at_another_size_keeps_its_corrected_picture() {
    let (mut app, ctx, dir) = corrected_book_app("corrected-resize", 1);
    run_until(&mut app, &ctx, |_, painted| painted);

    // The window grew, then shrank below the first size.
    let first = app.session.target_long_edge;
    for (target, side) in [(first + 400, 24), (first - 400, 12)] {
        app.session.target_long_edge = target;
        assert!(corrected_frame(&mut app, &ctx), "waiting for the decode");
        let key = app.page_key_at(0, target).unwrap();
        app.insert_prepared_page(key, static_page([side, side], target));
        run_until(&mut app, &ctx, |app, painted| {
            assert!(painted, "placeholder at {target}");
            corrected_texture(app, 0)
        });
        let shown = app.page_visual(&ctx, 0, target);
        assert!(
            matches!(shown, PageVisual::Ready { texture, .. } if texture.size() == [side, side])
        );
    }

    // Not across a rotation: the shape would be wrong.
    app.session.effects.transform.rotation_quadrants = 1;
    assert!(!corrected_frame(&mut app, &ctx));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Real files through the real loader threads, up to the first frame of the
/// new book.
#[test]
fn a_new_book_first_appears_with_its_corrections() {
    use crate::app::adjacent_seed::prepare_adjacent_seed_cache;
    use crate::app::opening::{OpenFailureAction, OpenOrigin};
    use crate::core::worker::NavigationDirection;

    let (mut app, ctx, dir) = corrected_book_app("corrected-open", 1);
    app.settings.view_adjustments = app.session.effects.saved();
    app.last_viewer_size_points = Some(egui::vec2(800.0, 600.0));
    let books = ["a", "b"].map(|name| {
        let book = dir.join("books").join(name);
        std::fs::create_dir_all(&book).unwrap();
        for page in 1..=2u8 {
            image::RgbImage::from_pixel(64, 96, image::Rgb([page * 40, 90, 200]))
                .save(book.join(format!("{page}.png")))
                .unwrap();
        }
        book
    });
    let wait_for = |app: &mut SuiSuiViewApp, book: &Path| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while app.session.opened_path.as_deref() != Some(book) {
            assert!(Instant::now() < deadline, "the book did not open");
            std::thread::sleep(Duration::from_millis(2));
            app.drain_source_task();
            app.drain_loader_events();
        }
        assert_eq!(app.session.current_page, 0);
        assert!(app.display_effects().invert_colors);
        assert!(corrected_frame(app, &ctx), "placeholder in {book:?}");
    };

    app.open_path(books[0].clone());
    wait_for(&mut app, &books[0]);

    // The way a prefetched neighbour opens.
    let decode = app.decode_options();
    let cache = prepare_adjacent_seed_cache(
        books[0].clone(),
        books[1].clone(),
        1,
        OpenOrigin::Folder,
        app.session.target_long_edge,
        decode,
        &app.store.fork_for_background(),
        true,
        &std::sync::atomic::AtomicU64::new(1),
        1,
        false,
        None,
    )
    .expect("neighbour seed");
    assert!(cache.seeded_page.adjusted.is_none());
    let fallback = app.open_view_fallback();
    app.install_adjacent_seed_cache(
        cache,
        NavigationDirection::Forward,
        fallback,
        None,
        OpenFailureAction::KeepCurrent,
    );
    wait_for(&mut app, &books[1]);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
