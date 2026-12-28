//! Real-device regressions for the quality downscale's texture lifetimes and
//! filtering. Shares the harness in `super::tests`.

use super::pools::texture_byte_size;
use super::tests::{capture_gpu_frame, render_draw_state, smoke_device, DownscaleSmokeFixture};
use super::{GpuDisplayRect, GpuDrawState};
use crate::core::deband::ResolvedDeband;
use crate::core::effects::ViewEffects;
use crate::core::state::{WgpuDownscaleMethod, WgpuUpscaleMethod};

fn full_rect(size: [u32; 2]) -> GpuDisplayRect {
    GpuDisplayRect {
        origin: [0, 0],
        visible_size: size,
        sample_offset: [0, 0],
        full_size: size,
    }
}

/// Prepare one draw of the fixture's page at `display` into a fresh encoder and
/// return both, so a test can inspect the pools before submitting.
#[allow(clippy::too_many_arguments)]
fn prepare_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    fixture: &mut DownscaleSmokeFixture,
    slot_id: u64,
    display: GpuDisplayRect,
    upscaler: WgpuUpscaleMethod,
    downscaler: WgpuDownscaleMethod,
    size_in_motion: bool,
) -> (wgpu::CommandEncoder, GpuDrawState) {
    let source_bind_group = fixture
        .resources
        .source_textures
        .peek(&fixture.source_key)
        .expect("smoke source texture should be uploaded")
        .bind_group
        .clone();
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("suisuiview-downscale-cache-test"),
    });
    let draw_state = fixture.resources.prepare_draw_state(
        device,
        queue,
        slot_id,
        &mut encoder,
        fixture.source_key,
        source_bind_group,
        fixture.source_size,
        fixture.source_size,
        ViewEffects::default(),
        upscaler,
        downscaler,
        1.10,
        display,
        1.0,
        false,
        size_in_motion,
        ResolvedDeband::Off,
        &egui::Context::default(),
    );
    (encoder, draw_state)
}

#[test]
#[ignore = "requires a local WGPU adapter; checks downscale scratch stays out of draw states"]
fn separable_downscale_scratch_is_not_pinned_by_the_draw_state() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping scratch lifetime test: no adapter available");
            return;
        };
        // 4096 -> 900 pre-halves once (a stage texture), and both the stage step
        // and the final step shrink both axes, so each records an axis scratch.
        let source_size = [4096usize, 4096];
        let target = [900u32, 900u32];
        let downscaler = WgpuDownscaleMethod::PyramidLanczos3;
        let reference = {
            let mut fixture = DownscaleSmokeFixture::new(&device, &queue, source_size);
            capture_gpu_frame(
                &device,
                &queue,
                &mut fixture,
                source_size,
                target,
                WgpuUpscaleMethod::None,
                downscaler,
                false,
            )
        };

        let mut fixture = DownscaleSmokeFixture::new(&device, &queue, source_size);
        let (encoder, draw_state) = prepare_frame(
            &device,
            &queue,
            &mut fixture,
            0,
            full_rect(target),
            WgpuUpscaleMethod::None,
            downscaler,
            false,
        );
        assert_eq!(
            draw_state.intermediate_byte_size,
            texture_byte_size(target, 1),
            "the draw state must pin only the cached final, not the axis/stage scratch"
        );
        assert!(
            fixture.resources.frame_transients.len() >= 3,
            "the stage and both axis passes need scratch textures until submit"
        );
        // Dropping the handles before the submit is the strictest case: wgpu must
        // keep whatever the recorded passes use alive, so the image is unchanged.
        fixture.resources.release_frame_transients();
        let pixels = render_draw_state(
            &device,
            &queue,
            encoder,
            &fixture.resources,
            &draw_state,
            target,
        );
        assert!(
            pixels == reference,
            "releasing the scratch handles must not change the rendered page"
        );
        fixture.resources.insert_draw_state(0, draw_state);
        assert_eq!(
            fixture.resources.draw_state_intermediate_bytes,
            texture_byte_size(target, 1)
        );
    });
}

/// Gray screentone-like pattern: two sinusoids above the 2.4x target's Nyquist
/// frequency (0.21 cycles per source pixel) but below the source's. A correct
/// downscale removes them; an under-filtered one folds them into moire.
fn grating_rgba(size: [usize; 2]) -> Vec<u8> {
    use std::f64::consts::TAU;
    let [width, height] = size;
    let column: Vec<f64> = (0..width)
        .map(|x| 0.12 * (TAU * 0.31 * x as f64 + 0.4).sin())
        .collect();
    let row: Vec<f64> = (0..height)
        .map(|y| 0.12 * (TAU * 0.29 * y as f64).sin())
        .collect();
    let mut rgba = vec![255u8; width * height * 4];
    for (y, line) in rgba.chunks_exact_mut(width * 4).enumerate() {
        for (x, pixel) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let value = ((0.5 + column[x] + row[y]) * 255.0).round() as u8;
            pixel[..3].fill(value);
        }
    }
    rgba
}

fn lanczos3(x: f64) -> f64 {
    let sinc = |x: f64| {
        if x.abs() < 1e-9 {
            1.0
        } else {
            (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
        }
    };
    if x.abs() >= 3.0 {
        0.0
    } else {
        sinc(x) * sinc(x / 3.0)
    }
}

/// The source samples and normalized Lanczos3 weights a correct downscale uses
/// for output sample `out` when `src` samples shrink to `dst`: the kernel is
/// stretched by the full scale, and `radius_cap` only truncates its window.
fn lanczos3_taps(out: usize, src: usize, dst: usize, radius_cap: f64) -> Vec<(usize, f64)> {
    let ratio = src as f64 / dst as f64;
    let scale = ratio.max(1.0);
    let center = (out as f64 + 0.5) * ratio - 0.5;
    let radius = (3.0 * scale).min(radius_cap);
    let taps: Vec<(usize, f64)> = ((center - radius).ceil() as i64
        ..=(center + radius).floor() as i64)
        .map(|index| {
            (
                index.clamp(0, src as i64 - 1) as usize,
                lanczos3((index as f64 - center) / scale),
            )
        })
        .collect();
    let total: f64 = taps.iter().map(|(_, weight)| weight).sum();
    taps.into_iter()
        .map(|(index, weight)| (index, weight / total))
        .collect()
}

/// Largest red-channel difference between `pixels` (a `target`-sized RGBA8 frame)
/// and the CPU Lanczos3 reference over an interior window of output pixels.
fn max_diff_from_lanczos3_reference(
    source: &[u8],
    source_size: [usize; 2],
    pixels: &[u8],
    target: [u32; 2],
    radius_cap: f64,
    window: (std::ops::Range<usize>, std::ops::Range<usize>),
) -> u8 {
    let [source_width, source_height] = source_size;
    let target_width = target[0] as usize;
    let mut worst = 0u8;
    for y in window.1.clone() {
        let rows = lanczos3_taps(y, source_height, target[1] as usize, radius_cap);
        for x in window.0.clone() {
            let columns = lanczos3_taps(x, source_width, target_width, radius_cap);
            let mut value = 0.0;
            for &(row, row_weight) in &rows {
                for &(column, column_weight) in &columns {
                    let sample = source[(row * source_width + column) * 4];
                    value += f64::from(sample) * row_weight * column_weight;
                }
            }
            let expected = value.round().clamp(0.0, 255.0) as u8;
            let actual = pixels[(y * target_width + x) * 4];
            worst = worst.max(expected.abs_diff(actual));
        }
    }
    worst
}

#[test]
#[ignore = "requires a local WGPU adapter; compares a 2.4x downscale of a large page with a CPU reference"]
fn large_page_downscale_matches_cpu_lanczos3_at_2_4x() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping large downscale quality test: no adapter available");
            return;
        };
        // 4800x7200 -> 2000x3000: the 1D axis scratch (2000x7200 fp16, 115 MB) is
        // above its 96 MiB budget, so this page takes the 2D fallback. That
        // fallback used to narrow the kernel to 1.33x and the grating aliased by
        // ~50 levels.
        let source_size = [4800usize, 7200];
        let target = [2000u32, 3000];
        let source = grating_rgba(source_size);
        let mut fixture =
            DownscaleSmokeFixture::with_rgba(&device, &queue, source_size, source.clone());
        let pixels = capture_gpu_frame(
            &device,
            &queue,
            &mut fixture,
            source_size,
            target,
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::PyramidLanczos3,
            false,
        );
        // Against exact Lanczos3 (its full 7.2px support): the fallback's 4px tap
        // window truncates the kernel by up to 3 levels on this grating, the
        // separable path stays within the output dither and fp16 rounding.
        let worst = max_diff_from_lanczos3_reference(
            &source,
            source_size,
            &pixels,
            target,
            f64::INFINITY,
            (900..1000, 1400..1464),
        );
        assert!(
            worst <= 4,
            "2.4x downscale differs from the CPU Lanczos3 reference by {worst} levels"
        );
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; compares the 2D single-pass downscale with a CPU reference"]
fn single_pass_downscale_stretches_the_kernel_by_the_full_scale() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping single-pass downscale test: no adapter available");
            return;
        };
        let source_size = [960usize, 960];
        let target = [400u32, 400];
        let source = grating_rgba(source_size);
        let mut fixture =
            DownscaleSmokeFixture::with_rgba(&device, &queue, source_size, source.clone());
        let resources = &mut fixture.resources;
        let source_bind_group = resources
            .source_textures
            .peek(&fixture.source_key)
            .expect("smoke source texture should be uploaded")
            .bind_group
            .clone();
        // The direct single-pass draw (the 2D fallback shader path).
        let params = crate::core::gpu_effect::params_for_effects_with_display(
            source_size,
            source_size,
            ViewEffects::default(),
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::Lanczos3,
            [0, 0],
            target,
            [0, 0],
            target,
            1.0,
        );
        let (params_buffer, params_bind_group) =
            resources.recycle_params_pair(&device, &queue, 0, params);
        let draw_state = GpuDrawState::new(
            source_bind_group,
            params_buffer,
            params_bind_group,
            Vec::new(),
        );
        let encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let pixels = render_draw_state(&device, &queue, encoder, resources, &draw_state, target);
        // The 2D path caps the window at 4 source px per side; with the kernel
        // stretched by the full 2.4x it still rejects the grating. The old kernel
        // was narrowed to 1.33x and passed it at most of its amplitude.
        let worst = max_diff_from_lanczos3_reference(
            &source,
            source_size,
            &pixels,
            target,
            4.0,
            (150..250, 150..250),
        );
        assert!(
            worst <= 2,
            "2D single-pass downscale differs from the CPU reference by {worst} levels"
        );
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; checks moving draws stay out of the size-keyed caches"]
fn draws_in_motion_allocate_nothing_and_settle_into_the_cache() {
    pollster::block_on(async {
        let Some((device, queue)) = smoke_device().await else {
            eprintln!("Skipping motion cache test: no adapter available");
            return;
        };
        // BookFlip2d-like legs at 1440p: a page squeezed horizontally to 82-99% of
        // its settled width over consecutive frames. Native pages then downscale
        // (below the 0.985 near-native gate), larger decodes downscale through the
        // separable path, and small pages upscale through EASU + RCAS.
        let cases = [
            ([1016usize, 1440], 1016u32, WgpuUpscaleMethod::None),
            ([2032, 2880], 1016, WgpuUpscaleMethod::None),
            ([800, 1131], 1018, WgpuUpscaleMethod::WgslFsr1EasuRcas),
        ];
        for (source_size, settled_width, upscaler) in cases {
            let mut fixture = DownscaleSmokeFixture::new(&device, &queue, source_size);
            let downscaler = WgpuDownscaleMethod::PyramidLanczos3;
            for step in 0..8u32 {
                let width = settled_width * (82 + 2 * step) / 100;
                let (encoder, draw_state) = prepare_frame(
                    &device,
                    &queue,
                    &mut fixture,
                    0,
                    full_rect([width, 1440]),
                    upscaler,
                    downscaler,
                    true,
                );
                assert!(
                    fixture.resources.intermediate_textures.is_empty()
                        && fixture.resources.frame_transients.is_empty()
                        && draw_state.intermediate_byte_size == 0,
                    "{source_size:?} at width {width}: a draw in motion must not allocate"
                );
                let pixels = render_draw_state(
                    &device,
                    &queue,
                    encoder,
                    &fixture.resources,
                    &draw_state,
                    [width, 1440],
                );
                assert!(
                    pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0),
                    "{source_size:?} at width {width}: the moving page must still draw"
                );
            }
            // Once the size holds, the settled draw renders into the cache.
            let settled = [settled_width * 9 / 10, 1440];
            let (encoder, draw_state) = prepare_frame(
                &device,
                &queue,
                &mut fixture,
                0,
                full_rect(settled),
                upscaler,
                downscaler,
                false,
            );
            assert_eq!(
                fixture.resources.intermediate_textures.len(),
                1,
                "{source_size:?}: the settled draw caches its display-size output"
            );
            fixture.resources.release_frame_transients();
            drop(render_draw_state(
                &device,
                &queue,
                encoder,
                &fixture.resources,
                &draw_state,
                settled,
            ));
        }
    });
}
