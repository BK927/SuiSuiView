use super::pools::source_texture_content_key;
use super::*;
use crate::core::deband::ResolvedDeband;
use crate::core::source::PageId;
use crate::core::worker::DecodeOptions;
use egui::{pos2, vec2};
#[cfg(feature = "perf-diagnostics")]
use std::time::Duration;

#[test]
fn draw_id_separates_same_page_in_different_panes() {
    let source_key = GpuPaintSourceKey {
        book: 7,
        page: PageCacheKey {
            page_id: PageId(3),
            target_long_edge: 2048,
            decode: DecodeOptions::default(),
        },
    };

    // Panes now separate purely by the slot discriminator (V15): the display rect
    // no longer feeds the id, so the compare panes must pass distinct slots.
    let id_for = |slot| {
        draw_id(
            source_key,
            ViewEffects::default(),
            WgpuUpscaleMethod::WgslFsr1Style,
            WgpuDownscaleMethod::Bilinear,
            110,
            ResolvedDeband::Off,
            false,
            slot,
        )
    };
    assert_ne!(id_for(1), id_for(2));
}

#[test]
fn draw_id_is_stable_within_a_slot() {
    // The stability property that makes the persistent params buffer possible: the
    // id no longer takes the display rect or opacity, so the same page + slot maps
    // to ONE draw state (and one buffer) as a scroll changes rect/opacity every
    // frame, instead of minting a fresh id per frame.
    let source_key = GpuPaintSourceKey {
        book: 7,
        page: PageCacheKey {
            page_id: PageId(3),
            target_long_edge: 2048,
            decode: DecodeOptions::default(),
        },
    };
    let id = || {
        draw_id(
            source_key,
            ViewEffects::default(),
            WgpuUpscaleMethod::WgslFsr1Style,
            WgpuDownscaleMethod::Bilinear,
            110,
            ResolvedDeband::Off,
            false,
            0,
        )
    };
    assert_eq!(id(), id());
}

#[test]
fn draw_id_separates_zoom_in_motion_from_settled() {
    let source_key = GpuPaintSourceKey {
        book: 7,
        page: PageCacheKey {
            page_id: PageId(3),
            target_long_edge: 2048,
            decode: DecodeOptions::default(),
        },
    };

    let id_for = |zoom_in_motion| {
        draw_id(
            source_key,
            ViewEffects::default(),
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::PyramidLanczos3,
            110,
            ResolvedDeband::Off,
            zoom_in_motion,
            0,
        )
    };

    // The motion flag selects a different pipeline (cached mipmap sample vs. the
    // quality downscale), so its draw states must not collide.
    assert_ne!(id_for(true), id_for(false));
}

#[test]
fn viewport_rect_keeps_full_target_for_oversized_clipped_rect() {
    let screen = ScreenDescriptor {
        size_in_pixels: [800, 600],
        pixels_per_point: 1.0,
    };
    let rect = Rect::from_min_size(pos2(-200.0, -100.0), vec2(1000.0, 800.0));

    assert_eq!(
        viewport_rect(rect, &screen),
        GpuDisplayRect {
            origin: [0, 0],
            visible_size: [800, 600],
            sample_offset: [200, 100],
            full_size: [1000, 800],
        }
    );
}

#[test]
fn viewport_rect_converts_points_to_physical_pixels() {
    let screen = ScreenDescriptor {
        size_in_pixels: [800, 600],
        pixels_per_point: 1.5,
    };
    let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 100.0));

    assert_eq!(
        viewport_rect(rect, &screen),
        GpuDisplayRect {
            origin: [15, 30],
            visible_size: [300, 150],
            sample_offset: [0, 0],
            full_size: [300, 150],
        }
    );
}

#[test]
fn manual_and_original_modes_disable_display_upscalers() {
    assert!(!fit_mode_allows_display_upscale(FitMode::Manual));
    assert!(!fit_mode_allows_display_upscale(FitMode::Original));
    assert!(fit_mode_allows_display_upscale(FitMode::FitPage));
    assert!(fit_mode_allows_display_upscale(FitMode::FitWidth));
    assert!(fit_mode_allows_display_upscale(FitMode::FitHeight));
}

#[test]
fn settings_upscaler_rejects_benchmark_only_methods() {
    assert_eq!(
        wgpu_upscale_method_from_settings(WgpuUpscaleMethod::WgslArtcnnC4F16),
        WgpuUpscaleMethod::WgslArtcnnC4F16
    );
    assert_eq!(
        wgpu_upscale_method_from_settings(WgpuUpscaleMethod::NvidiaNis),
        WgpuUpscaleMethod::RECOMMENDED
    );
}

#[test]
fn realtime_sr_methods_defer_the_first_frame() {
    assert!(defer_initial_realtime_sr_frame(
        WgpuUpscaleMethod::WgslArtcnnC4F16
    ));
    assert!(defer_initial_realtime_sr_frame(
        WgpuUpscaleMethod::WgslArtcnnC4F32Ds
    ));
    assert!(defer_initial_realtime_sr_frame(
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2S
    ));
    assert!(defer_initial_realtime_sr_frame(
        WgpuUpscaleMethod::WgslAcnetF8B4Luma
    ));
    assert!(!defer_initial_realtime_sr_frame(
        WgpuUpscaleMethod::WgslFsr1EasuRcas
    ));
}

#[test]
fn upscalers_report_uncompiled_until_first_use() {
    let sr = RealtimeSrResources::new();
    assert!(!sr.is_compiled(WgpuUpscaleMethod::Cunny3x12Soft));
    assert!(!sr.is_compiled(WgpuUpscaleMethod::CunnyFastSoft));
    assert!(!sr.is_compiled(WgpuUpscaleMethod::WgslAnime4kV32CnnX2M));
    assert!(!sr.is_compiled(WgpuUpscaleMethod::WgslAcnetF8B4Luma));
    assert!(sr.is_compiled(WgpuUpscaleMethod::WgslFsr1EasuRcas));
}

#[test]
#[ignore = "requires a local WGPU adapter; compiles upscaler pipelines"]
fn upscaler_pipelines_compile_off_the_paint_thread() {
    for method in [
        WgpuUpscaleMethod::CunnyFastSoft,
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2S,
        WgpuUpscaleMethod::WgslAnime4kRestoreUpscaleM,
        WgpuUpscaleMethod::WgslAcnetF8B4BoxLuma,
    ] {
        compiles_off_the_paint_thread(method);
    }
}

fn compiles_off_the_paint_thread(method: WgpuUpscaleMethod) {
    pollster::block_on(async {
        // CuNNy needs storage textures, so use the app's default limits rather
        // than the smoke device's WebGL2 ones.
        let instance = wgpu::Instance::default();
        let Ok(adapter) = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
        else {
            eprintln!("Skipping CuNNy compile test: no adapter available");
            return;
        };
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("suisuiview-cunny-compile-test"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
            })
            .await
            .expect("WGPU device with default limits");
        let size = [64usize, 64];
        let source = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("suisuiview-cunny-compile-test-source"),
            size: wgpu::Extent3d {
                width: size[0] as u32,
                height: size[1] as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let mut sr = RealtimeSrResources::new();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());

        // The first request only starts the worker; the paint path falls back.
        assert!(sr
            .render(method, 0, &device, &mut encoder, &source_view, size)
            .is_none());
        assert!(!sr.is_compiled(method));
        assert!(sr.has_pending_async_work(method));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !sr.is_compiled(method) {
            assert!(
                std::time::Instant::now() < deadline,
                "{} pipelines never arrived",
                method.token()
            );
            sr.warm_up_async(method, &device);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!sr.has_pending_async_work(method));
        let output = sr
            .render(method, 0, &device, &mut encoder, &source_view, size)
            .expect("a compiled upscaler renders");
        assert_eq!(output.size, [size[0] * 2, size[1] * 2]);
        queue.submit(Some(encoder.finish()));
        device.poll(wgpu::PollType::Wait).unwrap();
    });
}

#[test]
fn realtime_sr_stage_texture_keys_separate_stack_stages() {
    let source_key = GpuPaintSourceKey {
        book: 1,
        page: PageCacheKey {
            page_id: PageId(0),
            target_long_edge: 512,
            decode: DecodeOptions::default(),
        },
    };
    let pass_1 = realtime_sr_stage_texture_key(
        source_key,
        [512, 512],
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2S,
        0,
        [512, 512],
        2,
        ResolvedDeband::Off,
    );
    let pass_2 = realtime_sr_stage_texture_key(
        source_key,
        [512, 512],
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2S,
        1,
        [1024, 1024],
        2,
        ResolvedDeband::Off,
    );
    let single_pass = realtime_sr_stage_texture_key(
        source_key,
        [512, 512],
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2S,
        0,
        [512, 512],
        1,
        ResolvedDeband::Off,
    );
    assert_ne!(pass_1, pass_2);
    assert_ne!(pass_1, single_pass);

    // A deband-strength change alters every downstream stage's input pixels, so
    // the SR stage key (and the direct-path content root) must separate per
    // strength — otherwise rendered=true chain intermediates serve stale,
    // un-debanded pixels until LRU eviction.
    let pass_1_deband = realtime_sr_stage_texture_key(
        source_key,
        [512, 512],
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2S,
        0,
        [512, 512],
        2,
        ResolvedDeband::Medium,
    );
    assert_ne!(pass_1, pass_1_deband);
    assert_ne!(
        source_texture_content_key(
            source_key,
            [512, 512],
            [1024, 1024],
            ViewEffects::default(),
            ResolvedDeband::Off,
        ),
        source_texture_content_key(
            source_key,
            [512, 512],
            [1024, 1024],
            ViewEffects::default(),
            ResolvedDeband::Medium,
        )
    );
}

#[test]
fn each_upscale_method_gets_its_own_realtime_sr_stage_key() {
    // The method is part of the stage key, so one upscaler's cached SR stage can
    // never be served to another — the whole realtime-SR cache rests on this.
    let source_key = GpuPaintSourceKey {
        book: 3,
        page: PageCacheKey {
            page_id: PageId(9),
            target_long_edge: 2048,
            decode: DecodeOptions::default(),
        },
    };
    let normal = realtime_sr_stage_texture_key(
        source_key,
        [800, 1200],
        WgpuUpscaleMethod::CunnyFastSoft,
        0,
        [800, 1200],
        1,
        ResolvedDeband::Off,
    );
    let other = realtime_sr_stage_texture_key(
        source_key,
        [800, 1200],
        WgpuUpscaleMethod::Cunny8x32Nvl,
        0,
        [800, 1200],
        1,
        ResolvedDeband::Off,
    );
    assert_ne!(normal, other);
}

#[test]
fn downscale_keys_separate_linear_light_mode() {
    // A live linear-light toggle changes every pyramid stage's pixels, so the
    // stage keys must separate per mode or the toggle would serve the other
    // mode's rendered=true intermediates until LRU eviction.
    assert_ne!(
        downscale_intermediate_texture_key(
            "pyramid",
            42,
            WgpuDownscaleMethod::PyramidLanczos3,
            ViewEffects::default(),
            false,
            [512, 512],
            [1024, 1024],
            0,
        ),
        downscale_intermediate_texture_key(
            "pyramid",
            42,
            WgpuDownscaleMethod::PyramidLanczos3,
            ViewEffects::default(),
            true,
            [512, 512],
            [1024, 1024],
            0,
        )
    );
}

#[test]
fn post_sr_downscale_keys_include_intermediate_content() {
    let anime_content = 10;
    let cunny_content = 20;
    let anime_downscale = downscale_intermediate_texture_key(
        "pyramid",
        anime_content,
        WgpuDownscaleMethod::PyramidLanczos3,
        ViewEffects::default(),
        false,
        [1536, 1536],
        [2048, 2048],
        0,
    );
    let cunny_downscale = downscale_intermediate_texture_key(
        "pyramid",
        cunny_content,
        WgpuDownscaleMethod::PyramidLanczos3,
        ViewEffects::default(),
        false,
        [1536, 1536],
        [2048, 2048],
        0,
    );
    assert_ne!(anime_downscale, cunny_downscale);
    assert_ne!(
        mipmap_intermediate_texture_key(anime_content, ViewEffects::default()),
        mipmap_intermediate_texture_key(cunny_content, ViewEffects::default())
    );
}

#[test]
fn downscale_and_mipmap_keys_separate_effects() {
    // The rendered-flag skip reuses a key'd intermediate's contents, so the key must split when
    // `effects` changes contents. On the post-realtime-SR path `content_key` carries no effects,
    // so these keys hash `effects` directly; guard that here (device-free).
    let inverted = ViewEffects {
        invert_colors: true,
        ..ViewEffects::default()
    };
    assert_ne!(
        downscale_intermediate_texture_key(
            "pyramid",
            42,
            WgpuDownscaleMethod::PyramidLanczos3,
            ViewEffects::default(),
            false,
            [1536, 1536],
            [2048, 2048],
            0,
        ),
        downscale_intermediate_texture_key(
            "pyramid",
            42,
            WgpuDownscaleMethod::PyramidLanczos3,
            inverted,
            false,
            [1536, 1536],
            [2048, 2048],
            0,
        )
    );
    assert_ne!(
        mipmap_intermediate_texture_key(42, ViewEffects::default()),
        mipmap_intermediate_texture_key(42, inverted)
    );
}

#[test]
fn post_realtime_sr_downscale_preserves_requested_filter() {
    assert_eq!(
        post_realtime_sr_downscale_method(
            [2048, 2048],
            [1536, 1536],
            WgpuDownscaleMethod::PyramidLanczos3
        ),
        WgpuDownscaleMethod::PyramidLanczos3
    );
    assert_eq!(
        post_realtime_sr_downscale_method([2048, 2048], [1536, 1536], WgpuDownscaleMethod::Hamming),
        WgpuDownscaleMethod::Hamming
    );
    assert_eq!(
        post_realtime_sr_downscale_method(
            [2048, 2048],
            [3072, 3072],
            WgpuDownscaleMethod::PyramidLanczos3
        ),
        WgpuDownscaleMethod::Bilinear
    );
}

#[test]
fn pyramid_stage_size_halves_until_target_is_within_four_x() {
    assert!(needs_multi_pass_downscale([8192, 8192], [1024, 1024]));
    assert_eq!(
        next_pyramid_stage_size([8192, 8192], [1024, 1024]),
        [4096, 4096]
    );
    // Ratios <=4x run directly through exact 2-pass separable downscaling.
    assert!(!needs_multi_pass_downscale([4096, 4096], [1024, 1024]));
    assert!(!needs_multi_pass_downscale([2048, 2048], [1024, 1024]));
    // Only axes strictly above 4x are pre-halved; non-oversized axes stay intact
    // for the final quality pass.
    assert_eq!(
        next_pyramid_stage_size([5000, 1000], [1000, 900]),
        [2500, 1000]
    );
    assert_eq!(
        next_pyramid_stage_size([5000, 1000], [1000, 1200]),
        [2500, 1000]
    );
}

#[test]
fn bounded_stack_passes_caps_second_stage_at_texture_limit() {
    // 2500 -> 5000 fits 8192, but 5000 -> 10000 exceeds it: cap cleanly at 1 pass (2x).
    assert_eq!(bounded_stack_passes_for_limit(8192, [2500, 2500], 2), 1);
    // 2048 -> 4096 -> 8192 fits 8192: keep both stacked passes (4x).
    assert_eq!(bounded_stack_passes_for_limit(8192, [2048, 2048], 2), 2);
    // Even 2x exceeds limit: 0 passes (caller falls back to FSR1).
    assert_eq!(bounded_stack_passes_for_limit(8192, [5000, 5000], 2), 0);
}

#[test]
fn mip_helpers_match_expected_floor_chain() {
    assert_eq!(mip_level_count([4096, 1024]), 13);
    assert_eq!(mip_size([4096, 1024], 0), [4096, 1024]);
    assert_eq!(mip_size([4096, 1024], 2), [1024, 256]);
    assert_eq!(mip_size([3, 3], 1), [1, 1]);
}

#[test]
#[ignore = "requires a local WGPU adapter and reads back large render targets"]
fn wgpu_pyramid_downscalers_render_nonblank_output() {
    // A zoom in motion draws from the hardware mip chain instead of the filter.
    let cases = [
        (WgpuDownscaleMethod::PyramidHamming, false),
        (WgpuDownscaleMethod::PyramidMitchell, false),
        (WgpuDownscaleMethod::PyramidLanczos3, false),
        (WgpuDownscaleMethod::PyramidLanczos3, true),
    ];
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping WGPU downscaler smoke: no adapter available");
            return;
        };
        for source_size in [[2048, 2048], [4096, 4096]] {
            for (downscaler, zoom_in_motion) in cases {
                assert!(
                    render_downscale_smoke(
                        &device,
                        &queue,
                        source_size,
                        downscaler,
                        zoom_in_motion
                    ),
                    "{} {:?} -> 1024x1024 (zoom in motion: {}) produced a blank output",
                    downscaler.token(),
                    source_size,
                    zoom_in_motion
                );
            }
        }
    });
}

#[test]
#[ignore = "release timing probe for local GPU downscale paths"]
fn wgpu_default_downscaler_timing_probe() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping WGPU downscaler timing: no adapter available");
            return;
        };
        for source_size in [[2048, 2048], [4096, 4096]] {
            for downscaler in [
                WgpuDownscaleMethod::Hamming,
                WgpuDownscaleMethod::PyramidLanczos3,
            ] {
                let mut fixture = DownscaleSmokeFixture::new(&device, &queue, source_size);
                for _ in 0..2 {
                    assert!(render_downscale_frame(
                        &device,
                        &queue,
                        &mut fixture,
                        downscaler,
                        false
                    ));
                }
                let mut samples = Vec::with_capacity(12);
                for _ in 0..12 {
                    let started = std::time::Instant::now();
                    assert!(render_downscale_frame(
                        &device,
                        &queue,
                        &mut fixture,
                        downscaler,
                        false
                    ));
                    samples.push(started.elapsed().as_secs_f64() * 1000.0);
                }
                samples.sort_by(|left, right| left.total_cmp(right));
                let avg = samples.iter().sum::<f64>() / samples.len() as f64;
                let p95_index = (samples.len() * 95).div_ceil(100).saturating_sub(1);
                println!(
                        "wgpu_downscale_timing source={}x{} target=1024x1024 method={} avg_ms={:.3} p95_ms={:.3}",
                        source_size[0],
                        source_size[1],
                        downscaler.token(),
                        avg,
                        samples[p95_index]
                    );
            }
        }
    });
}

#[test]
#[ignore = "requires a local WGPU adapter and compiles realtime SR shaders"]
fn wgpu_realtime_sr_downscale_after_sr_renders_nonblank_output() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping realtime SR downscale smoke: no adapter available");
            return;
        };
        assert!(render_realtime_sr_frame(
            &device,
            &queue,
            [1024, 1024],
            [1536, 1536],
            WgpuUpscaleMethod::WgslAnime4kV32CnnX2S,
            WgpuDownscaleMethod::PyramidLanczos3,
        ));
    });
}

#[test]
#[ignore = "requires a local WGPU adapter and compiles realtime SR shaders"]
fn wgpu_realtime_sr_stacking_renders_nonblank_output() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping realtime SR stacking smoke: no adapter available");
            return;
        };
        assert!(render_realtime_sr_frame(
            &device,
            &queue,
            [512, 512],
            [1536, 1536],
            WgpuUpscaleMethod::WgslAnime4kV32CnnX2S,
            WgpuDownscaleMethod::PyramidLanczos3,
        ));
    });
}

pub(super) async fn smoke_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::default();
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
        })
        .await
        .ok()?;
    adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("suisuiview-gpu-downscale-smoke-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                .using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        })
        .await
        .ok()
}

fn render_downscale_smoke(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    source_size: [usize; 2],
    downscaler: WgpuDownscaleMethod,
    zoom_in_motion: bool,
) -> bool {
    let mut fixture = DownscaleSmokeFixture::new(device, queue, source_size);
    render_downscale_frame(device, queue, &mut fixture, downscaler, zoom_in_motion)
}

pub(super) struct DownscaleSmokeFixture {
    pub(super) resources: GpuPaintResources,
    pub(super) source_key: GpuPaintSourceKey,
    pub(super) source_size: [usize; 2],
}

impl DownscaleSmokeFixture {
    pub(super) fn set_linear_downscale(&mut self, enabled: bool) {
        self.resources.request_linear_downscale = enabled;
    }

    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue, source_size: [usize; 2]) -> Self {
        let mut resources = GpuPaintResources::new(device, wgpu::TextureFormat::Rgba8Unorm);
        let source_key = GpuPaintSourceKey {
            book: 1,
            page: PageCacheKey {
                page_id: PageId(source_size[0] as u32),
                target_long_edge: source_size[0] as u32,
                decode: DecodeOptions::default(),
            },
        };
        let pixels = PagePixels::Rgba(smoke_rgba(source_size).into());
        resources.ensure_source_texture(device, queue, source_key, source_size, &pixels);
        Self {
            resources,
            source_key,
            source_size,
        }
    }
}

fn render_downscale_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    fixture: &mut DownscaleSmokeFixture,
    downscaler: WgpuDownscaleMethod,
    zoom_in_motion: bool,
) -> bool {
    let output_size = fixture.source_size;
    render_gpu_frame(
        device,
        queue,
        fixture,
        output_size,
        [1024, 1024],
        WgpuUpscaleMethod::None,
        downscaler,
        zoom_in_motion,
    )
}

fn render_realtime_sr_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    source_size: [usize; 2],
    target_size: [u32; 2],
    upscaler: WgpuUpscaleMethod,
    downscaler: WgpuDownscaleMethod,
) -> bool {
    let mut fixture = DownscaleSmokeFixture::new(device, queue, source_size);
    render_gpu_frame(
        device,
        queue,
        &mut fixture,
        source_size,
        target_size,
        upscaler,
        downscaler,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_gpu_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    fixture: &mut DownscaleSmokeFixture,
    output_size: [usize; 2],
    target_size: [u32; 2],
    upscaler: WgpuUpscaleMethod,
    downscaler: WgpuDownscaleMethod,
    zoom_in_motion: bool,
) -> bool {
    let pixels = capture_gpu_frame(
        device,
        queue,
        fixture,
        output_size,
        target_size,
        upscaler,
        downscaler,
        zoom_in_motion,
    );
    pixels
        .as_chunks::<4>().0.iter()
        .any(|pixel| pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0 || pixel[3] != 0)
}

/// Render one composite frame through the real paint chain and return the
/// tightly packed (unpadded) RGBA8 output of `target_size`.
#[allow(clippy::too_many_arguments)]
pub(super) fn capture_gpu_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    fixture: &mut DownscaleSmokeFixture,
    output_size: [usize; 2],
    target_size: [u32; 2],
    upscaler: WgpuUpscaleMethod,
    downscaler: WgpuDownscaleMethod,
    zoom_in_motion: bool,
) -> Vec<u8> {
    let resources = &mut fixture.resources;
    let source_key = fixture.source_key;
    let source_bind_group = resources
        .source_textures
        .peek(&source_key)
        .expect("smoke source texture should be uploaded")
        .bind_group
        .clone();
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("suisuiview-gpu-downscale-smoke-encoder"),
    });
    let draw_state = resources.prepare_draw_state(
        device,
        queue,
        0,
        &mut encoder,
        source_key,
        source_bind_group,
        fixture.source_size,
        output_size,
        ViewEffects::default(),
        upscaler,
        downscaler,
        1.10,
        GpuDisplayRect {
            origin: [0, 0],
            visible_size: target_size,
            sample_offset: [0, 0],
            full_size: target_size,
        },
        1.0,
        zoom_in_motion,
        false,
        ResolvedDeband::Off,
        &egui::Context::default(),
    );
    render_draw_state(device, queue, encoder, resources, &draw_state, target_size)
}

/// Draw `draw_state` with the composite pipeline onto a cleared RGBA8 target,
/// submit `encoder` (which may already hold the draw state's passes) and
/// return the tightly packed pixels.
pub(super) fn render_draw_state(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut encoder: wgpu::CommandEncoder,
    resources: &GpuPaintResources,
    draw_state: &GpuDrawState,
    target_size: [u32; 2],
) -> Vec<u8> {
    let output_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("suisuiview-gpu-downscale-smoke-output"),
        size: wgpu::Extent3d {
            width: target_size[0],
            height: target_size[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let output_view = output_texture.create_view(&wgpu::TextureViewDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("suisuiview-gpu-downscale-smoke-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&resources.pipeline);
        pass.set_bind_group(0, draw_state.texture_bind_group.as_ref(), &[]);
        pass.set_bind_group(1, draw_state.params_bind_group.as_ref(), &[]);
        pass.draw(0..3, 0..1);
    }

    let padded_bytes_per_row =
        align_to_smoke(target_size[0] * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("suisuiview-gpu-downscale-smoke-readback"),
        size: padded_bytes_per_row as u64 * u64::from(target_size[1]),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &output_texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(target_size[1]),
            },
        },
        wgpu::Extent3d {
            width: target_size[0],
            height: target_size[1],
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));
    let buffer_slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    device.poll(wgpu::PollType::Wait).unwrap();
    rx.recv().unwrap().unwrap();
    let mapped = buffer_slice.get_mapped_range();
    let row_bytes = target_size[0] as usize * 4;
    let mut pixels = Vec::with_capacity(row_bytes * target_size[1] as usize);
    for row in 0..target_size[1] as usize {
        let start = row * padded_bytes_per_row as usize;
        pixels.extend_from_slice(&mapped[start..start + row_bytes]);
    }
    drop(mapped);
    readback.unmap();
    #[cfg(feature = "perf-diagnostics")]
    {
        let _ = crate::core::perf_trace::flush_timeout(Duration::from_secs(2));
    }
    pixels
}

pub(super) fn smoke_rgba(size: [usize; 2]) -> Vec<u8> {
    let [width, height] = size;
    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let offset = (y * width + x) * 4;
            rgba[offset] = (x % 251) as u8;
            rgba[offset + 1] = (y % 241) as u8;
            rgba[offset + 2] = ((x + y) % 239) as u8;
            rgba[offset + 3] = 255;
        }
    }
    rgba
}

fn align_to_smoke(value: u32, alignment: u32) -> u32 {
    value.div_ceil(alignment) * alignment
}

/// Shallow horizontal 8-bit luma ramp (64 -> 80 across the width), constant down
/// each column. Downscaling this through the fp16 quality chain produces the
/// sub-8-bit fractional values the final composite dither must resolve.
fn ramp_rgba(size: [usize; 2]) -> Vec<u8> {
    let [width, height] = size;
    let mut rgba = vec![0u8; width * height * 4];
    for x in 0..width {
        let t = x as f32 / (width.max(2) - 1) as f32;
        let luma = (64.0 + 16.0 * t).round().clamp(0.0, 255.0) as u8;
        for y in 0..height {
            let offset = (y * width + x) * 4;
            rgba[offset] = luma;
            rgba[offset + 1] = luma;
            rgba[offset + 2] = luma;
            rgba[offset + 3] = 255;
        }
    }
    rgba
}

impl DownscaleSmokeFixture {
    pub(super) fn with_rgba(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source_size: [usize; 2],
        rgba: Vec<u8>,
    ) -> Self {
        let mut resources = GpuPaintResources::new(device, wgpu::TextureFormat::Rgba8Unorm);
        let source_key = GpuPaintSourceKey {
            book: 2,
            page: PageCacheKey {
                page_id: PageId(source_size[0] as u32),
                target_long_edge: source_size[0] as u32,
                decode: DecodeOptions::default(),
            },
        };
        let pixels = PagePixels::Rgba(rgba.into());
        resources.ensure_source_texture(device, queue, source_key, source_size, &pixels);
        Self {
            resources,
            source_key,
            source_size,
        }
    }
}

#[test]
#[ignore = "requires a local WGPU adapter; drops egui's encoder like a skipped frame"]
fn intermediates_survive_a_frame_whose_egui_encoder_is_dropped() {
    use egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping dropped-frame test: no adapter available");
            return;
        };
        // 2048 -> 512 needs a pyramid intermediate, the texture that used to be
        // marked rendered while its pass sat in egui's encoder.
        let source_size = [2048usize, 2048];
        let target_size = [512u32, 512u32];
        let draw_id = 77;
        let callback = GpuEffectCallback {
            source_key: GpuPaintSourceKey {
                book: 3,
                page: PageCacheKey {
                    page_id: PageId(2048),
                    target_long_edge: 2048,
                    decode: DecodeOptions::default(),
                },
            },
            image_size: source_size,
            pixels: PagePixels::Rgba(smoke_rgba(source_size).into()),
            effects: ViewEffects::default(),
            wgpu_upscale_method: WgpuUpscaleMethod::None,
            wgpu_downscale_method: WgpuDownscaleMethod::PyramidLanczos3,
            fixed_2x_sr_min_scale_pct: 110,
            opacity: 1.0,
            deband: ResolvedDeband::Off,
            zoom_in_motion: false,
            size_in_motion: false,
            linear_downscale: false,
            background_refine: false,
            inspection: None,
            pool_budgets: GpuPoolBudgets {
                source_texture_bytes: 512 << 20,
                intermediate_texture_bytes: 512 << 20,
            },
            rect: egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(512.0, 512.0)),
            target_format: wgpu::TextureFormat::Rgba8Unorm,
            shader: Some(EffectShader::built(
                &device,
                wgpu::TextureFormat::Rgba8Unorm,
            )),
            draw_id,
            ctx: egui::Context::default(),
        };
        let mut callback_resources = CallbackResources::default();
        let screen = ScreenDescriptor {
            size_in_pixels: target_size,
            pixels_per_point: 1.0,
        };
        {
            // A skipped frame: egui-wgpu drops its encoder without submitting.
            let mut egui_encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            let returned = callback.prepare(
                &device,
                &queue,
                &screen,
                &mut egui_encoder,
                &mut callback_resources,
            );
            drop(returned);
        }
        let resources = callback_resources
            .get::<GpuPaintResources>()
            .expect("prepare inserts the paint resources");
        let draw_state = resources
            .draw_bind_groups
            .peek(&draw_id)
            .expect("prepare stores the draw state");
        let encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let pixels =
            render_draw_state(&device, &queue, encoder, resources, draw_state, target_size);
        assert!(
            pixels
                .as_chunks::<4>().0.iter()
                .any(|pixel| pixel[3] != 0 && (pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0)),
            "the page must survive a frame whose egui encoder was never submitted"
        );
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; renders a translucent page through the pyramid"]
fn wgpu_translucent_pixels_keep_their_color_through_intermediate_passes() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping translucency test: no adapter available");
            return;
        };
        // Half-transparent white, shrunk 4:1 so the pyramid writes one fp16
        // intermediate. Intermediates must keep straight alpha; only the final
        // composite blends. Over the cleared transparent target the colour then
        // lands near 255 * 0.5, while blending inside the intermediate as well
        // multiplies by alpha twice and lands near 64.
        let source_size = [2048, 2048];
        let target_size = [512u32, 512u32];
        let rgba = [255u8, 255, 255, 128].repeat(source_size[0] * source_size[1]);
        let mut fixture = DownscaleSmokeFixture::with_rgba(&device, &queue, source_size, rgba);
        let pixels = capture_gpu_frame(
            &device,
            &queue,
            &mut fixture,
            source_size,
            target_size,
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::PyramidLanczos3,
            false,
        );
        let width = target_size[0] as usize;
        let center = ((target_size[1] as usize / 2) * width + width / 2) * 4;
        let pixel = &pixels[center..center + 4];
        assert!(
            pixel[..3]
                .iter()
                .all(|&channel| (i32::from(channel) - 128).abs() <= 4)
                && (i32::from(pixel[3]) - 128).abs() <= 4,
            "translucent white must not darken through intermediate passes: {pixel:?}"
        );
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; verifies premultiplied-alpha GPU downscale"]
fn wgpu_downscale_transparent_edge_avoids_dark_halo() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping transparent-edge downscale test: no adapter available");
            return;
        };
        let source_size = [512usize, 64];
        let target_size = [128u32, 16u32];
        let mut rgba = vec![0u8; source_size[0] * source_size[1] * 4];
        for y in 0..source_size[1] {
            for x in 0..source_size[0] {
                let offset = (y * source_size[0] + x) * 4;
                if x < 254 {
                    rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        let mut fixture = DownscaleSmokeFixture::with_rgba(&device, &queue, source_size, rgba);
        let pixels = capture_gpu_frame(
            &device,
            &queue,
            &mut fixture,
            source_size,
            target_size,
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::PyramidLanczos3,
            false,
        );
        // Over a transparent target, clean straight-alpha white [255,255,255,a]
        // alpha-blends to [a, a, a, a]; straight-alpha dark-halo bleeds black in
        // and lands near [a/2, a/2, a/2, a].
        let mut checked = 0usize;
        for pixel in pixels.as_chunks::<4>().0 {
            let alpha = pixel[3];
            if alpha > 24 && alpha < 230 {
                checked += 1;
                for &channel in &pixel[..3] {
                    assert!(
                        (i32::from(channel) - i32::from(alpha)).abs() <= 6,
                        "transparent edge pixel darkened by black halo: {pixel:?}"
                    );
                }
            }
        }
        assert!(checked > 0, "expected semi-transparent edge pixels");
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; verifies clipped downscale matches full separable output"]
fn wgpu_clipped_downscale_matches_unclipped_slice() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping clipped downscale test: no adapter available");
            return;
        };
        let source_size = [1600usize, 1600];
        let full_size = [400u32, 400u32];
        let visible_size = [400u32, 160u32];
        let sample_offset = [0u32, 120u32];
        let mut fixture = DownscaleSmokeFixture::new(&device, &queue, source_size);
        let unclipped = capture_gpu_frame(
            &device,
            &queue,
            &mut fixture,
            source_size,
            full_size,
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::PyramidLanczos3,
            false,
        );
        let resources = &mut fixture.resources;
        let source_key = fixture.source_key;
        let source_bind_group = resources
            .source_textures
            .peek(&source_key)
            .expect("source uploaded")
            .bind_group
            .clone();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("suisuiview-clipped-downscale-test"),
        });
        let draw_state = resources.prepare_draw_state(
            &device,
            &queue,
            1,
            &mut encoder,
            source_key,
            source_bind_group,
            source_size,
            source_size,
            ViewEffects::default(),
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::PyramidLanczos3,
            1.10,
            GpuDisplayRect {
                origin: [0, 0],
                visible_size,
                sample_offset,
                full_size,
            },
            1.0,
            false,
            false,
            ResolvedDeband::Off,
            &egui::Context::default(),
        );
        let clipped = render_draw_state(&device, &queue, encoder, resources, &draw_state, visible_size);
        let row_bytes = full_size[0] as usize * 4;
        let start = sample_offset[1] as usize * row_bytes;
        let end = start + visible_size[1] as usize * row_bytes;
        // Output dither is keyed on fragment coordinates (`origin`-relative), so
        // values match within <= 1 LSB across the clipped slice.
        for (idx, (&a, &b)) in unclipped[start..end].iter().zip(&clipped).enumerate() {
            assert!(
                a.abs_diff(b) <= 1,
                "clipped downscale diverged from unclipped at byte {idx}: {a} vs {b}"
            );
        }
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; renders the fp16 chain + output dither"]
fn wgpu_output_dither_mixes_levels_and_tracks_ramp() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping output dither test: no adapter available");
            return;
        };
        // Downscale 3:1 horizontally: forces the multi-pass pyramid, so the final
        // composite samples an fp16 pyramid intermediate (dither on) rather than
        // the raw 8-bit source.
        let source_size = [3072, 64];
        let target_size = [1024u32, 64u32];
        let mut fixture =
            DownscaleSmokeFixture::with_rgba(&device, &queue, source_size, ramp_rgba(source_size));
        let pixels = capture_gpu_frame(
            &device,
            &queue,
            &mut fixture,
            source_size,
            target_size,
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::PyramidLanczos3,
            false,
        );
        let width = target_size[0] as usize;
        let height = target_size[1] as usize;

        // (c) Alpha stays fully opaque everywhere.
        assert!(
            pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255),
            "output dither must leave alpha untouched"
        );

        // Per-column mean of the (gray) luma over every row. The ramp is constant
        // down a column, so without dither each column would hold a single level
        // and this mean would be an exact integer.
        let column_mean: Vec<f64> = (0..width)
            .map(|x| {
                let sum: u32 = (0..height)
                    .map(|y| pixels[(y * width + x) * 4] as u32)
                    .sum();
                sum as f64 / height as f64
            })
            .collect();

        // Skip the filter-edge columns.
        let lo = 96usize;
        let hi = width - 96;

        // (a) Dithered mixing, not a step function: the ramp is constant down each
        // column, so a plain-rounding chain would make every row in a column
        // identical (zero columns showing two levels). The coordinate-stable dither
        // instead flips a fraction of rows wherever the fp16 ideal is not exactly an
        // 8-bit level, so most columns carry BOTH neighbouring levels — and only
        // those two (the dither is < 1 LSB, so no column spans more than one step).
        let mut mixed_columns = 0usize;
        for x in lo..hi {
            let mut min = 255u8;
            let mut max = 0u8;
            for y in 0..height {
                let value = pixels[(y * width + x) * 4];
                min = min.min(value);
                max = max.max(value);
            }
            assert!(
                max - min <= 1,
                "column {x}: spans levels {min}..={max} (> 1 LSB is not sub-level dither)"
            );
            if max > min {
                mixed_columns += 1;
            }
        }
        let interior = hi - lo;
        assert!(
            mixed_columns * 2 > interior,
            "expected most columns to mix two 8-bit levels (dither active), \
             got {mixed_columns} of {interior}"
        );

        // (b) Unbiasedness: 64-px window means track a least-squares line through
        // the column means to < 0.75/255. Plain rounding of a shallow ramp cannot
        // hold this once the noise is coordinate-stable and zero-mean.
        let n = (hi - lo) as f64;
        let sum_x: f64 = (lo..hi).map(|x| x as f64).sum();
        let sum_y: f64 = (lo..hi).map(|x| column_mean[x]).sum();
        let sum_xx: f64 = (lo..hi).map(|x| (x * x) as f64).sum();
        let sum_xy: f64 = (lo..hi).map(|x| x as f64 * column_mean[x]).sum();
        let slope = (n * sum_xy - sum_x * sum_y) / (n * sum_xx - sum_x * sum_x);
        let intercept = (sum_y - slope * sum_x) / n;
        let mut window_start = lo;
        while window_start + 64 <= hi {
            let window_mean: f64 = (window_start..window_start + 64)
                .map(|x| column_mean[x])
                .sum::<f64>()
                / 64.0;
            let center = window_start as f64 + 31.5;
            let fit = slope * center + intercept;
            assert!(
                (window_mean - fit).abs() < 0.75,
                "window at {window_start}: mean {window_mean:.4} vs linear fit {fit:.4} \
                 deviates >= 0.75/255"
            );
            window_start += 64;
        }
    });
}

#[test]
fn output_dither_hash_is_stable_and_unbiased() {
    // Rust mirror of DITHER_SALT + the integer hash in the render crate's gpu_effect.wgsl
    // (u32 arithmetic wraps by spec; same convention as the deband reference).
    // Pins coordinate-stability and the zero-mean property without a GPU adapter.
    const DITHER_SALT: u32 = 0x27D4_EB2F;
    fn hash_u32(x: u32, y: u32, salt: u32) -> u32 {
        let mut h = x.wrapping_mul(0x0100_0193)
            ^ y.wrapping_mul(0x9E37_79B1)
            ^ salt.wrapping_mul(0x85EB_CA77);
        h ^= h >> 15;
        h = h.wrapping_mul(0x2C1B_3C6D);
        h ^= h >> 12;
        h = h.wrapping_mul(0x297A_2D39);
        h ^= h >> 15;
        h
    }
    let unit = |x: u32, y: u32| hash_u32(x, y, DITHER_SALT) as f64 / 4_294_967_296.0;

    // Coordinate-stable: the same pixel always yields the same offset.
    assert_eq!(unit(17, 42), unit(17, 42));
    assert_ne!(unit(17, 42), unit(18, 42));

    // Zero-mean ordered dither: round(v + (u - 0.5)) over a strip averages back to
    // the fractional ideal, and both neighbouring levels appear.
    for &value in &[100.4f64, 12.7, 200.25, 63.5] {
        let samples = 8192u32;
        let mut sum = 0i64;
        let mut saw_floor = false;
        let mut saw_ceil = false;
        let floor = value.floor() as i64;
        for y in 0..samples {
            let rounded = (value + (unit(31, y) - 0.5)).round() as i64;
            sum += rounded;
            saw_floor |= rounded == floor;
            saw_ceil |= rounded == floor + 1;
        }
        let mean = sum as f64 / samples as f64;
        assert!(
            (mean - value).abs() < 0.05,
            "dither biased for {value}: mean {mean:.4}"
        );
        assert!(
            saw_floor && saw_ceil,
            "dither failed to mix both levels for {value}"
        );
    }
}

#[test]
#[ignore = "requires a local WGPU adapter; exercises the V15 slot params-buffer recycle"]
fn params_buffer_recycles_across_prepares_within_a_slot() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping params-buffer recycle test: no adapter available");
            return;
        };
        let source_size = [2048, 2048];
        // 2:1 downscale stays on the single-pass path (no pyramid), so the draw is
        // one final composite whose params run through `recycle_params_pair`.
        let target_size = [1024u32, 1024u32];
        let mut fixture = DownscaleSmokeFixture::new(&device, &queue, source_size);
        let slot_id = 0u64;

        let buffer_a =
            prepare_insert_slot(&device, &queue, &mut fixture, slot_id, target_size, 1.0);
        assert_eq!(
            fixture.resources.params_buffer_creations(),
            1,
            "first prepare at a fresh slot allocates exactly one params buffer"
        );

        // Same slot, different params (opacity): must recycle the buffer in place.
        let buffer_b =
            prepare_insert_slot(&device, &queue, &mut fixture, slot_id, target_size, 0.25);
        assert_eq!(
            fixture.resources.params_buffer_creations(),
            1,
            "second prepare at the same slot must recycle, not allocate"
        );
        assert!(
            std::sync::Arc::ptr_eq(&buffer_a, &buffer_b),
            "recycled draw state must keep the same params buffer allocation"
        );

        // Confirm the second prepare's opacity actually landed in the buffer: the
        // composite alpha = source_alpha * opacity over a transparent clear, so an
        // opaque source at opacity 0.25 reads back near 64 — far from the opaque
        // 255 a stale (un-rewritten) buffer would still show.
        let pixels =
            render_stored_slot_rgba(&device, &queue, &fixture.resources, slot_id, target_size);
        let width = target_size[0] as usize;
        let height = target_size[1] as usize;
        let (mut sum, mut count) = (0u64, 0u64);
        for y in (height / 4)..(3 * height / 4) {
            for x in (width / 4)..(3 * width / 4) {
                sum += u64::from(pixels[(y * width + x) * 4 + 3]);
                count += 1;
            }
        }
        let mean_alpha = sum / count.max(1);
        assert!(
            (40..=100).contains(&mean_alpha),
            "written opacity 0.25 should read back as ~64 alpha, got {mean_alpha}"
        );
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; exercises the V15 source-pool pass shield"]
fn source_textures_survive_prune_within_current_pass() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping source-pool shield test: no adapter available");
            return;
        };
        let mut resources = GpuPaintResources::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        // A budget too small for even one source, so a budget-only prune would
        // start evicting as soon as len() > 1.
        resources.source_texture_budget_bytes = 1;
        resources.current_pass = 5;

        let size = [256, 256];
        let key_a = GpuPaintSourceKey {
            book: 1,
            page: PageCacheKey {
                page_id: PageId(10),
                target_long_edge: 256,
                decode: DecodeOptions::default(),
            },
        };
        let key_b = GpuPaintSourceKey {
            book: 1,
            page: PageCacheKey {
                page_id: PageId(11),
                target_long_edge: 256,
                decode: DecodeOptions::default(),
            },
        };
        let pixels = PagePixels::Rgba(smoke_rgba(size).into());
        resources.ensure_source_texture(&device, &queue, key_a, size, &pixels);
        resources.ensure_source_texture(&device, &queue, key_b, size, &pixels);

        // Both sources were touched this pass, so the shield keeps them alive even
        // though the pool is far over budget (the blank-viewer class of bug).
        assert!(resources.source_textures.peek(&key_a).is_some());
        assert!(resources.source_textures.peek(&key_b).is_some());
        assert_eq!(resources.source_textures.len(), 2);

        // Advance the pass: the shield lifts and the budget is enforced again.
        resources.current_pass = 6;
        resources.prune_source_textures();
        assert_eq!(
            resources.source_textures.len(),
            1,
            "budget must be enforced once the current-pass shield lifts"
        );
    });
}

/// Prepare a single-pass native draw for `slot_id` at the given `opacity`, insert
/// it into the pool, and return the params buffer the stored draw state carries so
/// a caller can compare allocations across prepares.
fn prepare_insert_slot(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    fixture: &mut DownscaleSmokeFixture,
    slot_id: u64,
    target_size: [u32; 2],
    opacity: f32,
) -> std::sync::Arc<wgpu::Buffer> {
    let source_key = fixture.source_key;
    let source_bind_group = fixture
        .resources
        .source_textures
        .peek(&source_key)
        .expect("smoke source texture should be uploaded")
        .bind_group
        .clone();
    let output_size = fixture.source_size;
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("suisuiview-params-recycle-prepare-encoder"),
    });
    let draw_state = fixture.resources.prepare_draw_state(
        device,
        queue,
        slot_id,
        &mut encoder,
        source_key,
        source_bind_group,
        fixture.source_size,
        output_size,
        ViewEffects::default(),
        WgpuUpscaleMethod::None,
        WgpuDownscaleMethod::Bilinear,
        1.10,
        GpuDisplayRect {
            origin: [0, 0],
            visible_size: target_size,
            sample_offset: [0, 0],
            full_size: target_size,
        },
        opacity,
        false,
        false,
        ResolvedDeband::Off,
        &egui::Context::default(),
    );
    // Flush any recorded work (empty for this single-pass native path) so a pending
    // `recycle_params_pair` write lands before the caller renders the slot.
    queue.submit(Some(encoder.finish()));
    fixture.resources.insert_draw_state(slot_id, draw_state);
    fixture
        .resources
        .draw_bind_groups
        .peek(&slot_id)
        .expect("draw state should be inserted at the slot")
        .params_buffer
        .clone()
}

/// Render the draw state stored at `slot_id` to a tightly packed RGBA8 buffer of
/// `target_size`, so a test can read back the composite the recycled params produce.
pub(super) fn render_stored_slot_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    resources: &GpuPaintResources,
    slot_id: u64,
    target_size: [u32; 2],
) -> Vec<u8> {
    let draw_state = resources
        .draw_bind_groups
        .peek(&slot_id)
        .expect("slot draw state should exist");
    let output_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("suisuiview-params-recycle-output"),
        size: wgpu::Extent3d {
            width: target_size[0],
            height: target_size[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let output_view = output_texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("suisuiview-params-recycle-render-encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("suisuiview-params-recycle-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&resources.pipeline);
        pass.set_bind_group(0, draw_state.texture_bind_group.as_ref(), &[]);
        pass.set_bind_group(1, draw_state.params_bind_group.as_ref(), &[]);
        pass.draw(0..3, 0..1);
    }
    let padded_bytes_per_row =
        align_to_smoke(target_size[0] * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("suisuiview-params-recycle-readback"),
        size: padded_bytes_per_row as u64 * u64::from(target_size[1]),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &output_texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(target_size[1]),
            },
        },
        wgpu::Extent3d {
            width: target_size[0],
            height: target_size[1],
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));
    let buffer_slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    device.poll(wgpu::PollType::Wait).unwrap();
    rx.recv().unwrap().unwrap();
    let mapped = buffer_slice.get_mapped_range();
    let row_bytes = target_size[0] as usize * 4;
    let mut pixels = Vec::with_capacity(row_bytes * target_size[1] as usize);
    for row in 0..target_size[1] as usize {
        let start = row * padded_bytes_per_row as usize;
        pixels.extend_from_slice(&mapped[start..start + row_bytes]);
    }
    drop(mapped);
    readback.unmap();
    pixels
}
