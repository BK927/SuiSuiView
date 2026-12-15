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
fn prepare_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    fixture: &mut DownscaleSmokeFixture,
    slot_id: u64,
    display: GpuDisplayRect,
    upscaler: WgpuUpscaleMethod,
    downscaler: WgpuDownscaleMethod,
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
