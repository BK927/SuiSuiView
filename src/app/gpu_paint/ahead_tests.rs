//! Which page is upscaled ahead, and that its turn shows the same picture as a
//! turn that upscales by itself.
use super::ahead::PageAhead;
use super::passes::realtime_sr_final_texture_key;
use super::tests::{capture_gpu_frame, smoke_rgba, DownscaleSmokeFixture};
use super::*;
use crate::app::test_app::{strip_test_app, temp_test_dir};
use crate::app::{SuiSuiViewApp, ViewMode};
use crate::core::source::PageId;
use crate::core::worker::{DecodeBackend, NavigationDirection, PreparedPage};
use std::time::{Duration, Instant};

/// A five-page book of 600x850 pages, page 2 on screen in a 1000x800 window.
fn reading_app(name: &str) -> (SuiSuiViewApp, egui::Context) {
    let (mut app, ctx, _) = strip_test_app(&temp_test_dir(name), name, 5, false);
    app.view_mode = ViewMode::Single;
    app.gpu_effects_available = true;
    app.gpu_target_format = Some(wgpu::TextureFormat::Bgra8Unorm);
    app.gpu_is_integrated = true;
    app.session.current_page = 2;
    app.session.last_nav_direction = NavigationDirection::Forward;
    let target = app.session.target_long_edge;
    for index in 0..5 {
        let key = app.page_key_at(index, target).expect("page key");
        let page = PreparedPage {
            pixels: PagePixels::Rgba(Arc::new(vec![255; 600 * 850 * 4])),
            original_width: 600,
            original_height: 850,
            display_width: 600,
            display_height: 850,
            byte_size: 600 * 850 * 4,
            target_long_edge: target,
            decode_backend: DecodeBackend::ImageCrate,
            notice: None,
            is_animated: false,
        };
        app.session.decoded_pages.put(key, Arc::new(page));
    }
    (app, ctx)
}

fn page_ahead(app: &SuiSuiViewApp, ctx: &egui::Context) -> Option<u32> {
    app.page_to_upscale_ahead(ctx)
        .map(|page| page.source_key.page.page_id.0)
}

#[test]
fn the_page_of_the_next_turn_is_upscaled_as_its_turn_will_show_it() {
    let (mut app, ctx) = reading_app("ahead-next");
    let page = app.page_to_upscale_ahead(&ctx).expect("the next page");
    assert_eq!(page.source_key.page.page_id, PageId(3));
    assert_eq!(page.source_key.book, app.gpu_paint_book_key());
    assert_eq!(page.image_size, [600, 850]);
    assert_eq!(page.upscaler, app.active_wgpu_upscale_method());
    assert!((page.size_on_screen.x - 1000.0).abs() < 0.5);
    assert!((page.size_on_screen.y - 1416.7).abs() < 0.5);

    app.session.last_nav_direction = NavigationDirection::Backward;
    assert_eq!(page_ahead(&app, &ctx), Some(1));
    app.session.current_page = 0;
    assert_eq!(page_ahead(&app, &ctx), None, "before the first page");
    app.session.last_nav_direction = NavigationDirection::Forward;
    app.session.current_page = 4;
    assert_eq!(page_ahead(&app, &ctx), None, "after the last page");

    app.session.current_page = 2;
    app.session.decoded_pages.clear();
    assert_eq!(page_ahead(&app, &ctx), None, "not decoded yet");
}

#[test]
fn only_single_pages_on_an_integrated_gpu_are_upscaled_ahead() {
    let (mut app, ctx) = reading_app("ahead-only");
    assert!(app.upscales_ahead());

    app.gpu_is_integrated = false;
    assert_eq!(page_ahead(&app, &ctx), None, "a discrete GPU");
    app.gpu_is_integrated = true;

    for mode in [
        ViewMode::VerticalStrip,
        ViewMode::DoubleRightToLeft,
        ViewMode::SmartDoubleLeftToRight,
    ] {
        app.view_mode = mode;
        assert_eq!(page_ahead(&app, &ctx), None, "{mode:?}");
    }
    app.view_mode = ViewMode::Single;

    app.settings.prefetch_enabled = false;
    assert_eq!(page_ahead(&app, &ctx), None, "prefetching is off");
    app.settings.prefetch_enabled = true;

    // The reader asked for the fast picture first; nothing to hide then.
    app.settings.background_refine = true;
    assert_eq!(page_ahead(&app, &ctx), None, "refining on screen");
    app.settings.background_refine = false;

    for method in [WgpuUpscaleMethod::None, WgpuUpscaleMethod::WgslArtcnnC4F16] {
        app.settings.wgpu_upscale_method = method;
        assert_eq!(page_ahead(&app, &ctx), None, "{method:?}");
    }
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::Recommended;
    assert_eq!(page_ahead(&app, &ctx), Some(3));
}

/// Like the app's device: the models are compute shaders.
async fn compute_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let options = wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    };
    let instance = wgpu::Instance::default();
    let adapter = instance.request_adapter(&options).await.ok()?;
    let limits = wgpu::Limits::default().using_resolution(adapter.limits());
    let descriptor = wgpu::DeviceDescriptor {
        required_limits: limits,
        ..Default::default()
    };
    adapter.request_device(&descriptor).await.ok()
}

const SOURCE: [usize; 2] = [150, 212];
/// 3.2 times the page: the model runs twice.
const ON_SCREEN: [u32; 2] = [480, 678];
const MODEL: WgpuUpscaleMethod = WgpuUpscaleMethod::Cunny4x12Soft;

fn page_from(fixture: &DownscaleSmokeFixture, page_id: u32) -> PageAhead {
    let mut source_key = fixture.source_key;
    source_key.page.page_id = PageId(page_id);
    PageAhead {
        source_key,
        image_size: SOURCE,
        pixels: PagePixels::Rgba(smoke_rgba(SOURCE).into()),
        effects: ViewEffects::default(),
        upscaler: MODEL,
        downscaler: WgpuDownscaleMethod::PyramidLanczos3,
        fixed_2x_sr_min_scale: 1.10,
        deband: ResolvedDeband::Off,
        size_on_screen: egui::vec2(ON_SCREEN[0] as f32, ON_SCREEN[1] as f32),
    }
}

/// One frame that asks for `page`, as `update_frame` does after the viewer.
fn frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    resources: &mut GpuPaintResources,
    ctx: &egui::Context,
    page: &PageAhead,
) {
    let _ = ctx.run(egui::RawInput::default(), refine::note_input);
    resources.current_pass = ctx.cumulative_pass_nr();
    resources.upscale_ahead(device, queue, page, ON_SCREEN, ctx);
    let mut encoder = device.create_command_encoder(&Default::default());
    resources.finish_refine_frame(device, queue, &mut encoder, ctx, false, true);
    queue.submit(Some(encoder.finish()));
}

fn turn(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    fixture: &mut DownscaleSmokeFixture,
) -> Vec<u8> {
    capture_gpu_frame(
        device,
        queue,
        fixture,
        SOURCE,
        ON_SCREEN,
        MODEL,
        WgpuDownscaleMethod::PyramidLanczos3,
        false,
    )
}

#[test]
#[ignore = "requires a local WGPU adapter; upscales a generated page in the background"]
fn a_page_made_ahead_looks_like_one_upscaled_in_its_turn() {
    let Some((device, queue)) = pollster::block_on(compute_device()) else {
        eprintln!("Skipping upscale-ahead test: no adapter available");
        return;
    };
    let mut fixture = DownscaleSmokeFixture::new(&device, &queue, [16, 16]);
    let page = page_from(&fixture, 7);
    let stage_key =
        realtime_sr_final_texture_key(page.source_key, SOURCE, MODEL, 2, ResolvedDeband::Off)
            .unwrap();
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(120);
    while fixture
        .resources
        .intermediate_textures
        .peek(&stage_key)
        .is_none()
    {
        assert!(Instant::now() < deadline, "the page was never made ahead");
        frame(&device, &queue, &mut fixture.resources, &ctx, &page);
        std::thread::sleep(Duration::from_millis(5));
    }

    // Asked for again and again, it stays the same picture.
    let made = fixture
        .resources
        .intermediate_textures
        .peek(&stage_key)
        .unwrap()
        .clone();
    for _ in 0..60 {
        frame(&device, &queue, &mut fixture.resources, &ctx, &page);
        std::thread::sleep(Duration::from_millis(5));
    }
    let kept = fixture
        .resources
        .intermediate_textures
        .peek(&stage_key)
        .unwrap();
    assert!(Arc::ptr_eq(&made, kept), "the page was made twice");

    fixture.source_key = page.source_key;
    fixture.source_size = SOURCE;
    let ahead = turn(&device, &queue, &mut fixture);
    assert!(
        !fixture.resources.realtime_sr.is_compiled(MODEL)
            && !fixture.resources.realtime_sr.has_pending_async_work(MODEL),
        "the turn must not touch the model"
    );

    let mut by_itself =
        DownscaleSmokeFixture::with_rgba(&device, &queue, SOURCE, smoke_rgba(SOURCE));
    while !by_itself.resources.realtime_sr.is_compiled(MODEL) {
        assert!(Instant::now() < deadline, "pipelines never compiled");
        by_itself
            .resources
            .realtime_sr
            .warm_up_async(MODEL, &device);
        std::thread::sleep(Duration::from_millis(5));
    }
    let expected = turn(&device, &queue, &mut by_itself);
    let difference = ahead
        .iter()
        .zip(&expected)
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(
        ahead.iter().any(|value| *value > 0 && *value < 255),
        "a blank page"
    );
    assert!(difference <= Some(3), "largest difference {difference:?}");
}

#[test]
#[ignore = "requires a local WGPU adapter; uploads a small generated page at most"]
fn a_page_that_would_push_out_the_one_on_screen_is_not_made_ahead() {
    let Some((device, queue)) = pollster::block_on(compute_device()) else {
        eprintln!("Skipping upscale-ahead test: no adapter available");
        return;
    };
    let mut fixture = DownscaleSmokeFixture::new(&device, &queue, [16, 16]);
    let page = page_from(&fixture, 7);
    let picture_bytes = SOURCE[0] * 4 * SOURCE[1] * 4 * 4;
    let ctx = egui::Context::default();
    let waits = |resources: &mut GpuPaintResources| {
        let end = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end {
            frame(&device, &queue, resources, &ctx, &page);
            std::thread::sleep(Duration::from_millis(5));
        }
        resources.source_textures.peek(&page.source_key).is_none()
    };
    fixture.resources.intermediate_texture_budget_bytes = picture_bytes - 1;
    assert!(waits(&mut fixture.resources), "it does not fit");
    fixture.resources.intermediate_texture_budget_bytes = picture_bytes;
    assert!(!waits(&mut fixture.resources), "it fits");
}

/// The whole app on a real device, without a window.
struct AppOnDevice {
    app: SuiSuiViewApp,
    ctx: egui::Context,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: egui_wgpu::Renderer,
    time: f64,
}

impl AppOnDevice {
    /// Wide enough for a 600x850 page to be enlarged more than three times.
    const SCREEN: [u32; 2] = [2000, 1400];

    fn open(device: &wgpu::Device, queue: &wgpu::Queue, integrated: bool) -> Self {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let name = if integrated {
            "ahead-app"
        } else {
            "ahead-app-discrete"
        };
        let folder = temp_test_dir(name);
        let book = folder.join("book");
        std::fs::create_dir_all(&book).unwrap();
        for page in 0..3u32 {
            image::RgbaImage::from_fn(600, 850, |x, y| {
                image::Rgba([(x / 3) as u8, (y / 4) as u8, (page * 80) as u8, 255])
            })
            .save(book.join(format!("{page}.png")))
            .unwrap();
        }
        let (mut app, ctx, _) = strip_test_app(&folder.join("profile"), name, 0, false);
        app.session.source = None;
        app.session.book_id = None;
        app.view_mode = ViewMode::Single;
        app.gpu_effects_available = true;
        app.gpu_target_format = Some(format);
        app.effect_shader = Some(EffectShader::built(device, format));
        app.gpu_is_integrated = integrated;
        app.open_path(book);
        let mut opened = Self {
            app,
            ctx,
            device: device.clone(),
            queue: queue.clone(),
            renderer: egui_wgpu::Renderer::new(device, format, None, 1, false),
            time: 0.0,
        };
        opened.frames_until("the first page is on screen", |opened| {
            opened.app.fit_mode = crate::core::state::FitMode::FitWidth;
            opened.stages_of(0).is_some_and(|[_, last]| last)
        });
        opened
    }

    fn frame(&mut self, events: Vec<egui::Event>) {
        self.time += 0.016;
        let [width, height] = Self::SCREEN;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width as f32, height as f32),
            )),
            max_texture_side: Some(8192),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let output = self.ctx.run(input, |ctx| app.update_frame(ctx));
        for (id, delta) in &output.textures_delta.set {
            self.renderer
                .update_texture(&self.device, &self.queue, *id, delta);
        }
        let jobs = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        let screen = ScreenDescriptor {
            size_in_pixels: Self::SCREEN,
            pixels_per_point: output.pixels_per_point,
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let prepared =
            self.renderer
                .update_buffers(&self.device, &self.queue, &mut encoder, &jobs, &screen);
        self.queue
            .submit(prepared.into_iter().chain([encoder.finish()]));
    }

    fn frames_until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !done(self) {
            assert!(Instant::now() < deadline, "waited too long until {what}");
            self.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Which of the two stages of a page's picture the cache holds. The first
    /// is only there when the frame of a turn ran the model.
    fn stages_of(&self, index: usize) -> Option<[bool; 2]> {
        let key = self
            .app
            .page_key_at(index, self.app.session.target_long_edge)?;
        let source_key = GpuPaintSourceKey {
            book: self.app.gpu_paint_book_key(),
            page: self.app.final_quality_page_key(key)?,
        };
        let cache = &self
            .renderer
            .callback_resources
            .get::<GpuPaintResources>()?
            .intermediate_textures;
        let (size, method) = ([600, 850], self.app.active_wgpu_upscale_method());
        let first = realtime_sr_stage_texture_key(
            source_key,
            size,
            method,
            0,
            size,
            2,
            ResolvedDeband::Off,
        );
        let last = realtime_sr_final_texture_key(source_key, size, method, 2, ResolvedDeband::Off)?;
        Some([first, last].map(|key| cache.peek(&key).is_some()))
    }

    fn turn(&mut self) {
        let key = |pressed| egui::Event::Key {
            key: egui::Key::PageDown,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![key(true)]);
        self.frame(vec![key(false)]);
    }
}

#[test]
#[ignore = "requires a local WGPU adapter; runs the whole app without a window"]
fn a_turn_to_a_page_made_ahead_runs_no_model() {
    let Some((device, queue)) = pollster::block_on(compute_device()) else {
        eprintln!("Skipping upscale-ahead app test: no adapter available");
        return;
    };
    let mut opened = AppOnDevice::open(&device, &queue, true);
    for page in 1..3 {
        opened.frames_until("the next page is ready", |opened| {
            opened.stages_of(page) == Some([false, true])
        });
        opened.turn();
        assert_eq!(opened.app.session.current_page, page);
        assert_eq!(opened.stages_of(page), Some([false, true]), "page {page}");
    }

    // The same turn without it, so that the check above can fail.
    let mut opened = AppOnDevice::open(&device, &queue, false);
    opened.frames_until("the next page is decoded", |opened| {
        opened.stages_of(1).is_some()
    });
    for _ in 0..60 {
        opened.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(opened.stages_of(1), Some([false, false]), "a discrete GPU");
    opened.turn();
    assert_eq!(opened.stages_of(1), Some([true, true]));
}
