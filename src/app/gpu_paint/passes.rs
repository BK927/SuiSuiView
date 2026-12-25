use super::pools::{
    downscale_intermediate_texture_key, easu_cache_plan, mip_level_count, mip_size,
    mipmap_intermediate_texture_key, source_texture_content_key, GpuDrawState,
    GpuIntermediateTexture,
};
use super::{GpuDisplayRect, GpuPaintResources, GpuPaintSourceKey};
use crate::app::realtime_sr::RealtimeSrResources;
use crate::core::deband::ResolvedDeband;
use crate::core::effects::ViewEffects;
use crate::core::gpu_effect::{
    output_size_for_effects, params_for_effects, params_for_effects_with_display,
    params_for_effects_with_shader_method_and_display, params_for_hardware_mipmap_sample,
    params_for_hardware_mipmap_sample_with_display, DownscaleAxis,
};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use crate::core::perf_trace::{self, PerfField};
use crate::core::state::{
    WgpuDownscaleMethod, WgpuScaleDirection, WgpuScalePlan, WgpuUpscaleMethod,
};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use std::time::Instant;

impl GpuPaintResources {
    fn final_composite_params(
        &self,
        params: crate::core::gpu_effect::EffectParams,
    ) -> crate::core::gpu_effect::EffectParams {
        // A managed scene retains fp16 precision; its final ICC output performs
        // the only 8-bit quantization and dither after the color transform.
        if self.target_format == wgpu::TextureFormat::Rgba16Float {
            params
        } else {
            params.with_dither()
        }
    }
    /// Run the deband pre-pass (if any) at source size, then resolve the draw
    /// state against the debanded source. The deband intermediate is pinned into
    /// the returned draw state so its texture outlives the frame.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_draw_state(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot_id: u64,
        encoder: &mut wgpu::CommandEncoder,
        source_key: GpuPaintSourceKey,
        source_bind_group: Arc<wgpu::BindGroup>,
        source_size: [usize; 2],
        output_size: [usize; 2],
        effects: ViewEffects,
        wgpu_upscale_method: WgpuUpscaleMethod,
        wgpu_downscale_method: WgpuDownscaleMethod,
        fixed_2x_sr_min_scale: f32,
        display_rect: GpuDisplayRect,
        opacity: f32,
        zoom_in_motion: bool,
        size_in_motion: bool,
        deband: ResolvedDeband,
        ctx: &egui::Context,
    ) -> GpuDrawState {
        let (source_bind_group, deband_pin) = self.ensure_debanded_source(
            device,
            encoder,
            source_key,
            source_size,
            source_bind_group,
            deband,
        );
        let mut draw_state = self.resolve_draw_state(
            device,
            queue,
            slot_id,
            encoder,
            source_key,
            source_bind_group,
            source_size,
            output_size,
            effects,
            wgpu_upscale_method,
            wgpu_downscale_method,
            fixed_2x_sr_min_scale,
            display_rect,
            opacity,
            zoom_in_motion,
            size_in_motion,
            deband,
            deband_pin.as_ref(),
            ctx,
        );
        if let Some(pin) = deband_pin {
            draw_state = draw_state.with_intermediate_pin(pin);
        }
        draw_state
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_draw_state(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot_id: u64,
        encoder: &mut wgpu::CommandEncoder,
        source_key: GpuPaintSourceKey,
        source_bind_group: Arc<wgpu::BindGroup>,
        source_size: [usize; 2],
        output_size: [usize; 2],
        effects: ViewEffects,
        wgpu_upscale_method: WgpuUpscaleMethod,
        wgpu_downscale_method: WgpuDownscaleMethod,
        fixed_2x_sr_min_scale: f32,
        display_rect: GpuDisplayRect,
        opacity: f32,
        zoom_in_motion: bool,
        size_in_motion: bool,
        deband: ResolvedDeband,
        debanded: Option<&Arc<GpuIntermediateTexture>>,
        ctx: &egui::Context,
    ) -> GpuDrawState {
        let scale_plan = WgpuScalePlan::resolve(
            output_size,
            display_rect.full_size,
            wgpu_upscale_method,
            wgpu_downscale_method,
            fixed_2x_sr_min_scale,
        );
        // The source bind group handed in here is the debanded fp16 intermediate
        // whenever a deband pre-pass ran, so a draw that samples it directly (the
        // single-pass fall-through at the end) must still dither the final
        // quantization. A raw Off-deband source is bit-exact 8-bit and stays
        // undithered.
        let source_is_intermediate = debanded.is_some();
        self.display_scale_capture
            .resolve(slot_id, scale_plan, output_size, display_rect);
        let mut effective_upscaler = scale_plan.effective_upscale_method;
        let effective_downscaler = scale_plan.effective_downscale_method;
        let source_content_key =
            source_texture_content_key(source_key, source_size, output_size, effects, deband);
        // A real-time SR output above the device's texture limit cannot be
        // allocated, so such pages skip SR and background refinement. The SR
        // models have no RCAS fallback id, so the single pass at the end draws
        // them with basic (bilinear) interpolation; the scale badge says so too
        // (`CurrentViewState::from_gpu`).
        let sr_exceeds_texture_limit = super::realtime_sr_exceeds_texture_limit(
            effective_upscaler,
            source_size,
            device.limits().max_texture_dimension_2d as usize,
        );
        if sr_exceeds_texture_limit {
            self.display_scale_capture.sr_texture_limit(slot_id);
        } else if self.request_background_refine
            && crate::app::realtime_sr::background::BackgroundRefiner::supports(effective_upscaler)
        {
            self.enqueue_background_refine(
                device,
                queue,
                slot_id,
                source_key,
                source_size,
                output_size,
                effects,
                effective_upscaler,
                wgpu_downscale_method,
                display_rect,
                opacity,
                deband,
                debanded,
                ctx,
            );
            effective_upscaler = WgpuUpscaleMethod::WgslFsr1EasuRcas;
            self.display_scale_capture.fallback(slot_id, true);
        } else if RealtimeSrResources::is_supported(effective_upscaler) {
            if let Some(draw_state) = self.prepare_realtime_sr_draw_state(
                device,
                queue,
                slot_id,
                encoder,
                source_key,
                source_size,
                output_size,
                effects,
                effective_upscaler,
                wgpu_downscale_method,
                display_rect,
                opacity,
                size_in_motion,
                deband,
                debanded,
                ctx,
            ) {
                return draw_state;
            }
            self.display_scale_capture.fallback(slot_id, false);
        }
        // EASU + RCAS caches its EASU pass at the display size. A draw whose size
        // moves every frame skips that cache and samples EASU in the single pass
        // below, unsharpened for the few frames it is in motion.
        if let Some(rcas_method) = effective_upscaler
            .rcas_shader_method_id()
            .filter(|_| !size_in_motion)
            .filter(|_| super::pools::fits_u32_texture_limit(device, display_rect.visible_size))
        {
            let plan = easu_cache_plan(
                device.limits().max_texture_dimension_2d,
                slot_id,
                source_key,
                source_size,
                output_size,
                effects,
                effective_upscaler,
                display_rect,
                deband,
            );
            self.ensure_intermediate_texture(device, plan.texture_key, plan.texture_size);
            let intermediate = self
                .intermediate_textures
                .peek(&plan.texture_key)
                .expect("intermediate texture should be cached before rendering")
                .clone();
            let intermediate_bind_group = intermediate.bind_group.clone();
            let needs_render = !intermediate.rendered.load(Ordering::Relaxed)
                || intermediate.rendered_signature.load(Ordering::Relaxed)
                    != plan.content_signature;
            if needs_render {
                let intermediate_view = intermediate
                    .mip_views
                    .first()
                    .expect("intermediate textures should expose a renderable mip 0 view");
                let easu_params = params_for_effects_with_display(
                    source_size,
                    output_size,
                    effects,
                    effective_upscaler,
                    WgpuDownscaleMethod::Bilinear,
                    [0, 0],
                    plan.texture_size,
                    plan.easu_sample_offset,
                    display_rect.full_size,
                    1.0,
                );
                let easu_params_bind_group = self.params_bind_group_for(device, easu_params);
                self.render_fullscreen(
                    encoder,
                    intermediate_view,
                    &source_bind_group,
                    &easu_params_bind_group,
                );
                intermediate
                    .rendered_signature
                    .store(plan.content_signature, Ordering::Relaxed);
                intermediate.rendered.store(true, Ordering::Relaxed);
            }

            let rcas_size = [plan.texture_size[0] as usize, plan.texture_size[1] as usize];
            let rcas_params = params_for_effects_with_shader_method_and_display(
                rcas_size,
                rcas_size,
                ViewEffects::default(),
                rcas_method,
                0,
                display_rect.origin,
                display_rect.visible_size,
                plan.rcas_sample_offset,
                plan.rcas_full_size,
                opacity,
            );
            // Final composite samples the fp16 EASU intermediate -> dither on.
            let (params_buffer, params_bind_group) = self.recycle_params_pair(
                device,
                queue,
                slot_id,
                self.final_composite_params(rcas_params),
            );
            record_wgpu_upscale_method_render(
                effective_upscaler,
                source_size,
                output_size,
                display_rect.full_size,
                [
                    display_rect.visible_size[0] as usize,
                    display_rect.visible_size[1] as usize,
                ],
                "easu_rcas",
            );
            return GpuDrawState::new(
                intermediate_bind_group,
                params_buffer,
                params_bind_group,
                vec![intermediate],
            );
        }

        // While a zoom gesture is in motion the display size changes every frame, so
        // the quality downscale, whose separable output is cached per display size
        // (after pyramid pre-halving above 4x), would re-render at a fresh key each
        // tick. Route a true downscale through the hardware mip chain instead: C1
        // caches the chain per content, so per-frame cost collapses to one
        // trilinear sample. `prepare_hardware_mipmap_draw_state` samples with the
        // full display rect (offset + full size), so a clipped rect is handled fine.
        // Only `Downscale` qualifies — `Native`/`Mixed`/`Upscale` are left to their own
        // paths, and realtime-SR/EASU have already returned above (they carry an
        // upscaler, whereas a `Downscale` plan resolves the upscaler to `None`).
        if zoom_in_motion && scale_plan.direction == WgpuScaleDirection::Downscale {
            self.display_scale_capture.zoom_mipmap(slot_id);
            return self.prepare_hardware_mipmap_draw_state(
                device,
                queue,
                slot_id,
                encoder,
                source_content_key,
                source_bind_group,
                source_size,
                output_size,
                effects,
                display_rect,
                opacity,
            );
        }

        // The `is_hardware_mipmap()` guard below stays dormant in product (settings
        // sanitize folds HardwareMipmapLinear to Bilinear), but the
        // `prepare_hardware_mipmap_draw_state` path it shares is now live via the
        // zoom-motion reroute above. Retained for that shared entry point and tests.
        if effective_downscaler.is_hardware_mipmap() {
            return self.prepare_hardware_mipmap_draw_state(
                device,
                queue,
                slot_id,
                encoder,
                source_content_key,
                source_bind_group,
                source_size,
                output_size,
                effects,
                display_rect,
                opacity,
            );
        }
        // The quality downscale caches its output at the full display size, so a
        // draw whose size moves every frame (a page-turn leg, a live resize) would
        // allocate a fresh final, plus scratch, per frame and evict other pages.
        // It filters in the single pass below instead; that kernel is exact up to
        // its 4px tap window (Lanczos3 through 1.33x) and allocates nothing.
        if scale_plan.direction == WgpuScaleDirection::Downscale
            && !size_in_motion
            && can_use_separable_downscale(
                device,
                effective_downscaler,
                output_size,
                display_rect.full_size,
            )
        {
            return self.prepare_separable_downscale_draw_state(
                device,
                queue,
                slot_id,
                encoder,
                source_content_key,
                source_bind_group,
                source_size,
                output_size,
                effects,
                effective_downscaler,
                display_rect,
                opacity,
            );
        }

        if effective_upscaler.shader_method_id() != 0 {
            record_wgpu_upscale_method_render(
                effective_upscaler,
                source_size,
                output_size,
                display_rect.full_size,
                display_rect
                    .visible_size
                    .map(|dimension| dimension as usize),
                "single_pass",
            );
        }
        let params = params_for_effects_with_display(
            source_size,
            output_size,
            effects,
            effective_upscaler,
            effective_downscaler,
            display_rect.origin,
            display_rect.visible_size,
            display_rect.sample_offset,
            display_rect.full_size,
            opacity,
        );
        // Dither only when this draw samples the debanded fp16 intermediate; a raw
        // 8-bit source passes through bit-exact.
        let params = if source_is_intermediate {
            self.final_composite_params(params)
        } else {
            params
        };
        let (params_buffer, params_bind_group) =
            self.recycle_params_pair(device, queue, slot_id, params);
        GpuDrawState::new(
            source_bind_group,
            params_buffer,
            params_bind_group,
            Vec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_realtime_sr_draw_state(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot_id: u64,
        encoder: &mut wgpu::CommandEncoder,
        source_key: GpuPaintSourceKey,
        source_size: [usize; 2],
        output_size: [usize; 2],
        effects: ViewEffects,
        upscaler: WgpuUpscaleMethod,
        downscaler: WgpuDownscaleMethod,
        display_rect: GpuDisplayRect,
        opacity: f32,
        size_in_motion: bool,
        deband: ResolvedDeband,
        debanded: Option<&Arc<GpuIntermediateTexture>>,
        ctx: &egui::Context,
    ) -> Option<GpuDrawState> {
        let requested_passes = upscaler.fixed_2x_stack_passes(output_size, display_rect.full_size);
        let stack_passes =
            bounded_realtime_sr_stack_passes(device, upscaler, source_size, requested_passes);
        let mut current_size = source_size;
        let mut current_intermediate: Option<Arc<GpuIntermediateTexture>> = None;
        let mut best_ready: Option<Arc<GpuIntermediateTexture>> = None;

        for stage_index in 0..stack_passes {
            let stage_key = realtime_sr_stage_texture_key(
                source_key,
                source_size,
                upscaler,
                stage_index,
                current_size,
                stack_passes,
                deband,
            );
            // The key keeps the chosen method: its first pass, the input here,
            // differs from the plain model's.
            let stage_upscaler = if stage_index == 0 {
                upscaler
            } else {
                upscaler.second_2x_pass()
            };
            if self.should_defer_realtime_sr_first_frame(stage_key, upscaler) {
                self.realtime_sr.warm_up_async(upscaler, device);
                ctx.request_repaint_after(Duration::from_millis(16));
                break;
            }

            let next_intermediate = if stage_index == 0 {
                // When a deband pre-pass ran, stage 0 upscales the debanded source
                // rather than the raw source texture.
                if let Some(debanded) = debanded {
                    self.ensure_realtime_sr_stage_texture_from_view(
                        device,
                        encoder,
                        stage_key,
                        &debanded._view,
                        current_size,
                        upscaler,
                    )
                } else {
                    self.ensure_realtime_sr_stage_texture_from_source(
                        device,
                        encoder,
                        stage_key,
                        source_key,
                        current_size,
                        upscaler,
                    )
                }
            } else {
                let input = current_intermediate.as_ref()?;
                self.ensure_realtime_sr_stage_texture_from_view(
                    device,
                    encoder,
                    stage_key,
                    &input._view,
                    current_size,
                    stage_upscaler,
                )
            };
            // The second pass may run another model than the first.
            if self.realtime_sr.has_pending_async_work(upscaler)
                || self.realtime_sr.has_pending_async_work(stage_upscaler)
            {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            let Some(next_intermediate) = next_intermediate else {
                break;
            };

            current_size = next_intermediate.size;
            best_ready = Some(next_intermediate.clone());
            current_intermediate = Some(next_intermediate);
        }

        let intermediate = best_ready?;
        record_wgpu_upscale_method_render(
            upscaler,
            source_size,
            output_size,
            display_rect.full_size,
            intermediate.size,
            if stack_passes > 1 {
                "realtime_sr_stacked"
            } else {
                "realtime_sr"
            },
        );
        Some(self.prepare_realtime_sr_presentation_draw_state(
            device,
            queue,
            slot_id,
            encoder,
            effects,
            downscaler,
            display_rect,
            opacity,
            size_in_motion,
            intermediate,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_realtime_sr_presentation_draw_state(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot_id: u64,
        encoder: &mut wgpu::CommandEncoder,
        effects: ViewEffects,
        downscaler: WgpuDownscaleMethod,
        display_rect: GpuDisplayRect,
        opacity: f32,
        size_in_motion: bool,
        intermediate: Arc<GpuIntermediateTexture>,
    ) -> GpuDrawState {
        let sr_output_size = output_size_for_effects(intermediate.size, effects);
        let post_downscaler =
            post_realtime_sr_downscale_method(sr_output_size, display_rect.full_size, downscaler);
        self.display_scale_capture
            .post_sr(slot_id, sr_output_size, display_rect, post_downscaler);
        // The zoom-motion reroute in `prepare_draw_state` deliberately does not capture
        // this post-SR downscale: it only fires for `Downscale` plans whose upscaler is
        // `None`, whereas reaching here means a realtime-SR upscaler is active. This
        // `is_hardware_mipmap()` guard therefore stays dormant in product (sanitize folds
        // HardwareMipmapLinear to Bilinear); the shared mipmap path is exercised via the
        // reroute and by tests.
        if post_downscaler.is_hardware_mipmap() {
            return self
                .prepare_hardware_mipmap_draw_state(
                    device,
                    queue,
                    slot_id,
                    encoder,
                    intermediate.content_key,
                    intermediate.bind_group.clone(),
                    intermediate.size,
                    sr_output_size,
                    effects,
                    display_rect,
                    opacity,
                )
                .with_intermediate_pin(intermediate);
        }
        // A size in motion skips the size-keyed downscale cache (see
        // `resolve_draw_state`) and samples the cached SR output single-pass.
        if !size_in_motion
            && can_use_separable_downscale(
                device,
                post_downscaler,
                sr_output_size,
                display_rect.full_size,
            )
        {
            return self
                .prepare_separable_downscale_draw_state(
                    device,
                    queue,
                    slot_id,
                    encoder,
                    intermediate.content_key,
                    intermediate.bind_group.clone(),
                    intermediate.size,
                    sr_output_size,
                    effects,
                    post_downscaler,
                    display_rect,
                    opacity,
                )
                .with_intermediate_pin(intermediate);
        }

        let params = params_for_effects_with_display(
            intermediate.size,
            sr_output_size,
            effects,
            WgpuUpscaleMethod::None,
            post_downscaler,
            display_rect.origin,
            display_rect.visible_size,
            display_rect.sample_offset,
            display_rect.full_size,
            opacity,
        );
        // Final composite samples the realtime-SR output (a pooled intermediate) ->
        // dither on.
        let (params_buffer, params_bind_group) =
            self.recycle_params_pair(device, queue, slot_id, self.final_composite_params(params));
        GpuDrawState::new(
            intermediate.bind_group.clone(),
            params_buffer,
            params_bind_group,
            vec![intermediate],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_separable_downscale_draw_state(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot_id: u64,
        encoder: &mut wgpu::CommandEncoder,
        content_key: u64,
        source_bind_group: Arc<wgpu::BindGroup>,
        source_size: [usize; 2],
        output_size: [usize; 2],
        effects: ViewEffects,
        downscaler: WgpuDownscaleMethod,
        display_rect: GpuDisplayRect,
        opacity: f32,
    ) -> GpuDrawState {
        let final_size = display_rect.full_size.map(|dimension| dimension.max(1));
        let final_key = downscale_intermediate_texture_key(
            "downscale_final",
            content_key,
            downscaler,
            effects,
            self.request_linear_downscale,
            final_size,
            output_size,
            0,
        );
        // Warm cache hit: reuse the cached full-target fp16 downscale output
        // directly (covering both unclipped redraws and clipped scroll/pan
        // frames) without re-allocating or pinning transient axis/coarse buffers.
        if let Some(cached) = self.intermediate_textures.get(&final_key) {
            if cached.rendered.load(Ordering::Relaxed) {
                cached
                    .last_used_pass
                    .store(self.current_pass, Ordering::Relaxed);
                let final_intermediate = cached.clone();
                return self.finish_cached_downscale_composite(
                    device,
                    queue,
                    slot_id,
                    final_intermediate,
                    display_rect,
                    opacity,
                );
            }
        }

        let mut transient_pins = Vec::new();
        let mut current_bind_group = source_bind_group;
        let mut current_size = output_size;
        let mut first_stage = true;

        // Pre-halve only ratios above 4x using a non-ringing stage filter
        // (Hamming / Box) so the final separable pass stays within the exact
        // 16px-radius 1D support without stacking negative-lobe ringing.
        while downscaler.is_pyramid() && needs_multi_pass_downscale(current_size, final_size) {
            let stage_size = next_pyramid_stage_size(current_size, final_size);
            if stage_size == current_size.map(|dimension| dimension as u32) {
                break;
            }
            let stage_filter = downscaler.pyramid_stage_filter();
            let stage_intermediate = self.create_transient_intermediate_texture(device, stage_size);
            if let Some(axis_pin) = self.render_separable_downscale_step(
                device,
                encoder,
                source_size,
                output_size,
                effects,
                stage_filter,
                &current_bind_group,
                current_size,
                &stage_intermediate,
                first_stage,
            ) {
                transient_pins.push(axis_pin);
            }
            current_bind_group = stage_intermediate.bind_group.clone();
            current_size = stage_intermediate.size;
            transient_pins.push(stage_intermediate);
            first_stage = false;
        }

        self.ensure_intermediate_texture(device, final_key, final_size);
        let final_intermediate = self
            .intermediate_textures
            .peek(&final_key)
            .expect("downscale final intermediate texture should be cached before rendering")
            .clone();
        if !final_intermediate.rendered.load(Ordering::Relaxed) {
            if let Some(axis_pin) = self.render_separable_downscale_step(
                device,
                encoder,
                source_size,
                output_size,
                effects,
                downscaler.base_filter(),
                &current_bind_group,
                current_size,
                &final_intermediate,
                first_stage,
            ) {
                transient_pins.push(axis_pin);
            }
            final_intermediate.rendered.store(true, Ordering::Relaxed);
        }

        // The draw samples only the final; the axis and stage scratch textures are
        // needed just until this frame's commands are submitted.
        self.frame_transients.extend(transient_pins);
        self.finish_cached_downscale_composite(
            device,
            queue,
            slot_id,
            final_intermediate,
            display_rect,
            opacity,
        )
    }

    /// Drop the scratch textures held for the commands recorded so far. Call once
    /// the encoder that recorded them has been submitted or handed to egui; wgpu
    /// keeps a resource alive for as long as recorded commands still use it.
    pub(super) fn release_frame_transients(&mut self) {
        self.frame_transients.clear();
    }

    fn finish_cached_downscale_composite(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot_id: u64,
        final_intermediate: Arc<GpuIntermediateTexture>,
        display_rect: GpuDisplayRect,
        opacity: f32,
    ) -> GpuDrawState {
        let params = params_for_effects_with_display(
            final_intermediate.size,
            final_intermediate.size,
            ViewEffects::default(),
            WgpuUpscaleMethod::None,
            WgpuDownscaleMethod::Bilinear,
            display_rect.origin,
            display_rect.visible_size,
            display_rect.sample_offset,
            display_rect.full_size,
            opacity,
        );
        let bind_group = final_intermediate.bind_group.clone();
        // Final composite samples the fp16 downscale intermediate -> dither on.
        let (params_buffer, params_bind_group) =
            self.recycle_params_pair(device, queue, slot_id, self.final_composite_params(params));
        GpuDrawState::new(
            bind_group,
            params_buffer,
            params_bind_group,
            vec![final_intermediate],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_separable_downscale_step(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source_size: [usize; 2],
        output_size: [usize; 2],
        effects: ViewEffects,
        stage_filter: WgpuDownscaleMethod,
        current_bind_group: &wgpu::BindGroup,
        current_size: [usize; 2],
        target_intermediate: &GpuIntermediateTexture,
        first_stage: bool,
    ) -> Option<Arc<GpuIntermediateTexture>> {
        let target_size = target_intermediate.size.map(|dimension| dimension as u32);
        let target_view = target_intermediate
            .mip_views
            .first()
            .expect("downscale intermediate textures should expose a renderable mip 0 view");
        let shrink_x = target_intermediate.size[0] < current_size[0];
        let shrink_y = target_intermediate.size[1] < current_size[1];
        let (pass1_source, pass1_output, pass1_effects) = if first_stage {
            (source_size, output_size, effects)
        } else {
            (current_size, current_size, ViewEffects::default())
        };

        if stage_filter.shader_method_id() >= 3 && shrink_x && shrink_y {
            let h_first_pixels = (target_size[0] as u64).saturating_mul(current_size[1] as u64);
            let v_first_pixels = (current_size[0] as u64).saturating_mul(target_size[1] as u64);
            let (first_axis, second_axis, axis_size) = if h_first_pixels <= v_first_pixels {
                (
                    DownscaleAxis::Horizontal,
                    DownscaleAxis::Vertical,
                    [target_size[0], current_size[1].max(1) as u32],
                )
            } else {
                (
                    DownscaleAxis::Vertical,
                    DownscaleAxis::Horizontal,
                    [current_size[0].max(1) as u32, target_size[1]],
                )
            };
            if super::pools::fits_u32_texture_limit(device, axis_size)
                && super::pools::texture_byte_size(axis_size, 1) <= DOWNSCALE_AXIS_MAX_BYTES
            {
                let axis_intermediate =
                    self.create_transient_intermediate_texture(device, axis_size);
                let pass1_params = params_for_effects(
                    pass1_source,
                    pass1_output,
                    pass1_effects,
                    WgpuUpscaleMethod::None,
                    stage_filter,
                    [0, 0],
                    axis_size,
                    1.0,
                )
                .with_downscale_axis(first_axis);
                let pass1_params_bg = self.params_bind_group_for(device, pass1_params);
                self.render_fullscreen(
                    encoder,
                    &axis_intermediate.mip_views[0],
                    current_bind_group,
                    &pass1_params_bg,
                );

                let pass2_params = params_for_effects(
                    axis_intermediate.size,
                    axis_intermediate.size,
                    ViewEffects::default(),
                    WgpuUpscaleMethod::None,
                    stage_filter,
                    [0, 0],
                    target_size,
                    1.0,
                )
                .with_downscale_axis(second_axis);
                let pass2_params_bg = self.params_bind_group_for(device, pass2_params);
                self.render_fullscreen(
                    encoder,
                    target_view,
                    &axis_intermediate.bind_group,
                    &pass2_params_bg,
                );
                return Some(axis_intermediate);
            }
        }

        let single_axis = if stage_filter.shader_method_id() >= 3 && shrink_x && !shrink_y {
            DownscaleAxis::Horizontal
        } else if stage_filter.shader_method_id() >= 3 && !shrink_x && shrink_y {
            DownscaleAxis::Vertical
        } else {
            DownscaleAxis::Both
        };
        let params = params_for_effects(
            pass1_source,
            pass1_output,
            pass1_effects,
            WgpuUpscaleMethod::None,
            stage_filter,
            [0, 0],
            target_size,
            1.0,
        )
        .with_downscale_axis(single_axis);
        let params_bind_group = self.params_bind_group_for(device, params);
        self.render_fullscreen(encoder, target_view, current_bind_group, &params_bind_group);
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_hardware_mipmap_draw_state(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot_id: u64,
        encoder: &mut wgpu::CommandEncoder,
        content_key: u64,
        source_bind_group: Arc<wgpu::BindGroup>,
        source_size: [usize; 2],
        output_size: [usize; 2],
        effects: ViewEffects,
        display_rect: GpuDisplayRect,
        opacity: f32,
    ) -> GpuDrawState {
        let mip_levels = mip_level_count(output_size);
        let mip_key = mipmap_intermediate_texture_key(content_key, effects);
        self.ensure_mipmapped_intermediate_texture(
            device,
            mip_key,
            output_size.map(|dimension| dimension.max(1) as u32),
            mip_levels,
        );
        let intermediate = self
            .intermediate_textures
            .peek(&mip_key)
            .expect("mipmapped intermediate texture should be cached before rendering")
            .clone();
        // Skip regenerating the whole mip chain when this key'd texture already holds it; the key
        // covers content, effects, and (via `output_size`) every mip size, so the cached chain is
        // exact.
        if !intermediate.rendered.load(Ordering::Relaxed) {
            let mip0_params = params_for_effects(
                source_size,
                output_size,
                effects,
                WgpuUpscaleMethod::None,
                WgpuDownscaleMethod::Bilinear,
                [0, 0],
                output_size.map(|dimension| dimension.max(1) as u32),
                1.0,
            );
            let mip0_params_bind_group = self.params_bind_group_for(device, mip0_params);
            self.render_fullscreen(
                encoder,
                &intermediate.mip_views[0],
                &source_bind_group,
                &mip0_params_bind_group,
            );

            for level in 1..mip_levels {
                let prev_size = mip_size(output_size, level - 1);
                let next_size = mip_size(output_size, level);
                let prev_bind_group = self
                    .texture_bind_group_for(device, &intermediate.mip_views[level as usize - 1]);
                let params = params_for_hardware_mipmap_sample(
                    prev_size,
                    [0, 0],
                    next_size.map(|dimension| dimension as u32),
                    1.0,
                    0.0,
                );
                let params_bind_group = self.params_bind_group_for(device, params);
                self.render_fullscreen(
                    encoder,
                    &intermediate.mip_views[level as usize],
                    &prev_bind_group,
                    &params_bind_group,
                );
            }
            intermediate.rendered.store(true, Ordering::Relaxed);
        }

        let lod = downscale_lod(output_size, display_rect.full_size)
            .min(mip_levels.saturating_sub(1) as f32);
        let params = params_for_hardware_mipmap_sample_with_display(
            output_size,
            display_rect.origin,
            display_rect.visible_size,
            display_rect.sample_offset,
            display_rect.full_size,
            opacity,
            lod,
        );
        // Final composite samples the fp16 mipmap intermediate -> dither on.
        let (params_buffer, params_bind_group) =
            self.recycle_params_pair(device, queue, slot_id, self.final_composite_params(params));
        GpuDrawState::new(
            intermediate.bind_group.clone(),
            params_buffer,
            params_bind_group,
            vec![intermediate],
        )
    }

    fn should_defer_realtime_sr_first_frame(
        &mut self,
        key: u64,
        method: WgpuUpscaleMethod,
    ) -> bool {
        if !defer_initial_realtime_sr_frame(method)
            || self.intermediate_textures.peek(&key).is_some()
            || (!method.is_artcnn() && self.realtime_sr.is_compiled(method))
        {
            return false;
        }
        if self.deferred_realtime_sr_first_frames.get(&key).is_some() {
            return false;
        }
        self.deferred_realtime_sr_first_frames.push(key, ());
        true
    }

    fn ensure_realtime_sr_stage_texture_from_source(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        key: u64,
        source_key: GpuPaintSourceKey,
        source_size: [usize; 2],
        method: WgpuUpscaleMethod,
    ) -> Option<Arc<GpuIntermediateTexture>> {
        if let Some(intermediate) = self.intermediate_textures.get(&key) {
            intermediate
                .last_used_pass
                .store(self.current_pass, Ordering::Relaxed);
            return Some(intermediate.clone());
        }
        let source = self.source_textures.peek(&source_key)?;
        let output =
            self.realtime_sr
                .render(method, key, device, encoder, &source.view, source_size)?;
        Some(self.insert_realtime_sr_stage_texture(device, key, method, source_size, output))
    }

    fn ensure_realtime_sr_stage_texture_from_view(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        key: u64,
        source_view: &wgpu::TextureView,
        source_size: [usize; 2],
        method: WgpuUpscaleMethod,
    ) -> Option<Arc<GpuIntermediateTexture>> {
        if let Some(intermediate) = self.intermediate_textures.get(&key) {
            intermediate
                .last_used_pass
                .store(self.current_pass, Ordering::Relaxed);
            return Some(intermediate.clone());
        }
        let output =
            self.realtime_sr
                .render(method, key, device, encoder, source_view, source_size)?;
        Some(self.insert_realtime_sr_stage_texture(device, key, method, source_size, output))
    }

    fn insert_realtime_sr_stage_texture(
        &mut self,
        device: &wgpu::Device,
        key: u64,
        method: WgpuUpscaleMethod,
        source_size: [usize; 2],
        output: crate::app::realtime_sr::RealtimeSrOutput,
    ) -> Arc<GpuIntermediateTexture> {
        let output_size = output.size;
        let output_byte_size = output.byte_size;
        let bind_group = Arc::new(self.texture_bind_group_for(device, &output.view));
        let mip_views = vec![output
            .texture
            .create_view(&super::pools::mip_view_descriptor(0))];
        let intermediate = Arc::new(GpuIntermediateTexture {
            _allocation: super::accounting::TextureAllocation::new(output_byte_size),
            _texture: output.texture,
            _view: output.view,
            mip_views,
            bind_group,
            size: output_size,
            content_key: key,
            byte_size: output_byte_size,
            // Realtime-SR stage textures are filled here, once, and only re-created on a cache miss
            // (see `ensure_realtime_sr_stage_texture_from_*`), so they carry their own once-only
            // semantics; mark `rendered` for honesty even though no fill site re-checks this Arc.
            rendered: AtomicBool::new(true),
            rendered_signature: AtomicU64::new(key),
            last_used_pass: AtomicU64::new(self.current_pass),
        });
        let evicted_on_insert = if let Some((_old_key, old_texture)) =
            self.intermediate_textures.push(key, intermediate.clone())
        {
            self.intermediate_texture_bytes = self
                .intermediate_texture_bytes
                .saturating_sub(old_texture.byte_size);
            true
        } else {
            false
        };
        self.intermediate_texture_bytes = self
            .intermediate_texture_bytes
            .saturating_add(output_byte_size);
        self.prune_intermediate_textures();
        record_realtime_sr_texture_ready(
            method,
            source_size,
            output_size,
            output_byte_size,
            self.intermediate_textures.len(),
            self.intermediate_texture_bytes,
            evicted_on_insert,
        );
        intermediate
    }

    pub(super) fn render_fullscreen(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        output_view: &wgpu::TextureView,
        texture_bind_group: &wgpu::BindGroup,
        params_bind_group: &wgpu::BindGroup,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("suisuiview-gpu-upscale-intermediate-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: output_view,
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
        pass.set_pipeline(&self.intermediate_pipeline);
        pass.set_bind_group(0, texture_bind_group, &[]);
        pass.set_bind_group(1, params_bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
fn record_wgpu_upscale_method_render(
    method: WgpuUpscaleMethod,
    source_size: [usize; 2],
    output_size: [usize; 2],
    target_size: [u32; 2],
    rendered_size: [usize; 2],
    path: &'static str,
) {
    perf_trace::record_duration(
        "wgpu_upscale_method_render",
        Duration::ZERO,
        &[
            PerfField::Str("method", method.token()),
            PerfField::Str("path", path),
            PerfField::Usize("source_width", source_size[0]),
            PerfField::Usize("source_height", source_size[1]),
            PerfField::Usize("output_width", output_size[0]),
            PerfField::Usize("output_height", output_size[1]),
            PerfField::U32("target_width", target_size[0]),
            PerfField::U32("target_height", target_size[1]),
            PerfField::Usize("rendered_width", rendered_size[0]),
            PerfField::Usize("rendered_height", rendered_size[1]),
        ],
    );
}

#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
fn record_realtime_sr_texture_ready(
    method: WgpuUpscaleMethod,
    source_size: [usize; 2],
    output_size: [usize; 2],
    output_byte_size: usize,
    cache_entries: usize,
    cache_bytes: usize,
    evicted_on_insert: bool,
) {
    perf_trace::record_duration(
        "realtime_sr_texture_ready",
        Duration::ZERO,
        &[
            PerfField::Str("method", method.token()),
            PerfField::Usize("source_width", source_size[0]),
            PerfField::Usize("source_height", source_size[1]),
            PerfField::Usize("output_width", output_size[0]),
            PerfField::Usize("output_height", output_size[1]),
            PerfField::Usize("output_bytes", output_byte_size),
            PerfField::Usize("cache_entries", cache_entries),
            PerfField::Usize("cache_bytes", cache_bytes),
            PerfField::Bool("evicted_on_insert", evicted_on_insert),
        ],
    );
}

#[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
fn record_realtime_sr_texture_ready(
    _method: WgpuUpscaleMethod,
    _source_size: [usize; 2],
    _output_size: [usize; 2],
    _output_byte_size: usize,
    _cache_entries: usize,
    _cache_bytes: usize,
    _evicted_on_insert: bool,
) {
}

#[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
fn record_wgpu_upscale_method_render(
    _method: WgpuUpscaleMethod,
    _source_size: [usize; 2],
    _output_size: [usize; 2],
    _target_size: [u32; 2],
    _rendered_size: [usize; 2],
    _path: &'static str,
) {
}

/// Upper bound on fp16 intermediate bytes for caching a full-page quality
/// downscale output (matches `EASU_FULL_CACHE_MAX_BYTES`: covers 4K+ displays
/// and clipped webtoon strips while bounding VRAM).
pub(super) const DOWNSCALE_FULL_CACHE_MAX_BYTES: usize = 96 * 1024 * 1024;
/// Upper bound on the transient 1D separable axis scratch texture. A step whose
/// scratch would be larger runs the 2D single-pass filter instead; its 4px tap
/// window truncates wide kernels but keeps their full-scale cutoff.
const DOWNSCALE_AXIS_MAX_BYTES: usize = 96 * 1024 * 1024;
/// Ratios above 4x run coarse non-ringing pre-halving so the final separable
/// 1D pass stays strictly within the shader's 16px exact support cap (Lanczos3
/// support 3.0 * 4.0 = 12.0 <= 16.0).
const COARSE_PYRAMID_MAX_DIRECT_RATIO: f32 = 4.0;

pub(super) fn can_use_separable_downscale(
    device: &wgpu::Device,
    downscaler: WgpuDownscaleMethod,
    source_size: [usize; 2],
    full_target_size: [u32; 2],
) -> bool {
    let target = full_target_size.map(|dimension| dimension.max(1));
    let shrinks = (target[0] as usize) <= source_size[0]
        && (target[1] as usize) <= source_size[1]
        && ((target[0] as usize) < source_size[0] || (target[1] as usize) < source_size[1]);
    let supported_method = downscaler.shader_method_id() >= 3
        || (downscaler.is_pyramid() && needs_multi_pass_downscale(source_size, target));
    shrinks
        && supported_method
        && !downscaler.is_hardware_mipmap()
        && super::pools::fits_u32_texture_limit(device, target)
        && super::pools::texture_byte_size(target, 1) <= DOWNSCALE_FULL_CACHE_MAX_BYTES
}

pub(super) fn needs_multi_pass_downscale(source_size: [usize; 2], target_size: [u32; 2]) -> bool {
    downscale_ratio(source_size, target_size) > COARSE_PYRAMID_MAX_DIRECT_RATIO
}

fn downscale_ratio(source_size: [usize; 2], target_size: [u32; 2]) -> f32 {
    let target_width = target_size[0].max(1) as f32;
    let target_height = target_size[1].max(1) as f32;
    ((source_size[0].max(1) as f32) / target_width)
        .max((source_size[1].max(1) as f32) / target_height)
}

fn downscale_lod(source_size: [usize; 2], target_size: [u32; 2]) -> f32 {
    downscale_ratio(source_size, target_size).max(1.0).log2()
}

pub(super) fn next_pyramid_stage_size(current_size: [usize; 2], target_size: [u32; 2]) -> [u32; 2] {
    [
        next_pyramid_stage_dimension(current_size[0], target_size[0]),
        next_pyramid_stage_dimension(current_size[1], target_size[1]),
    ]
}

fn next_pyramid_stage_dimension(current: usize, target: u32) -> u32 {
    let current = current.max(1);
    let target = target.max(1) as usize;
    // Only pre-halve axes that actually exceed the 4x separable direct limit,
    // leaving non-oversized axes untouched for the final quality pass.
    if current > target.saturating_mul(4) {
        current.div_ceil(2).max(target) as u32
    } else {
        current as u32
    }
}

/// How an effect pass writes its target. The shaders return straight alpha.
/// Only the final composite blends onto what is already there; a pass that
/// writes an intermediate replaces it, so the next pass reads straight alpha
/// instead of colour already multiplied by alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EffectOutput {
    Composite,
    Intermediate,
}

impl EffectOutput {
    fn blend(self) -> Option<wgpu::BlendState> {
        match self {
            Self::Composite => Some(wgpu::BlendState::ALPHA_BLENDING),
            Self::Intermediate => None,
        }
    }
}

pub(super) fn create_effect_pipeline_timed(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    pipeline_layout: &wgpu::PipelineLayout,
    target_format: wgpu::TextureFormat,
    output: EffectOutput,
    label: &'static str,
) -> wgpu::RenderPipeline {
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    let started = Instant::now();
    let pipeline = create_effect_pipeline(
        device,
        shader,
        pipeline_layout,
        target_format,
        output,
        label,
    );
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    perf_trace::record_duration(
        "gpu_effect_pipeline_create",
        started.elapsed(),
        &[
            PerfField::Str("label", label),
            PerfField::Str(
                "target_format",
                super::pools::texture_format_label(target_format),
            ),
        ],
    );
    pipeline
}

fn create_effect_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    pipeline_layout: &wgpu::PipelineLayout,
    target_format: wgpu::TextureFormat,
    output: EffectOutput,
    label: &'static str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(pipeline_layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: output.blend(),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    })
}

pub(super) fn bounded_realtime_sr_stack_passes(
    device: &wgpu::Device,
    upscaler: WgpuUpscaleMethod,
    source_size: [usize; 2],
    requested_passes: usize,
) -> usize {
    if !RealtimeSrResources::is_supported(upscaler) {
        return 0;
    }
    bounded_stack_passes_for_limit(
        device.limits().max_texture_dimension_2d as usize,
        source_size,
        requested_passes,
    )
}

pub(super) fn bounded_stack_passes_for_limit(
    max_side: usize,
    source_size: [usize; 2],
    requested_passes: usize,
) -> usize {
    let mut size = source_size;
    let mut passes = 0;
    for _ in 0..requested_passes {
        let next = [size[0].saturating_mul(2), size[1].saturating_mul(2)];
        if next[0] == 0 || next[1] == 0 || next[0] > max_side || next[1] > max_side {
            break;
        }
        size = next;
        passes += 1;
    }
    passes
}

pub(super) fn defer_initial_realtime_sr_frame(method: WgpuUpscaleMethod) -> bool {
    // The first use of a model compiles its shaders on a thread: up to 28
    // pipelines from a 4.4 MB WGSL module for CuNNy's 8x32 tiers. The frame that
    // first shows the page starts that and draws the fallback.
    RealtimeSrResources::is_supported(method)
}

pub(super) fn post_realtime_sr_downscale_method(
    output_size: [usize; 2],
    target_size: [u32; 2],
    requested_downscaler: WgpuDownscaleMethod,
) -> WgpuDownscaleMethod {
    requested_downscaler.resolve_for_downscale(output_size, target_size)
}

pub(super) fn realtime_sr_stage_texture_key(
    source_key: GpuPaintSourceKey,
    base_source_size: [usize; 2],
    wgpu_upscale_method: WgpuUpscaleMethod,
    stage_index: usize,
    input_size: [usize; 2],
    stack_passes: usize,
    deband: ResolvedDeband,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "realtime_sr_stage".hash(&mut hasher);
    // Stage 0 renders from the debanded view when deband is active; the whole
    // stage chain (and the post-SR content_key it seeds) must key on strength.
    deband.hash(&mut hasher);
    source_key.hash(&mut hasher);
    base_source_size.hash(&mut hasher);
    wgpu_upscale_method.token().hash(&mut hasher);
    stage_index.hash(&mut hasher);
    input_size.hash(&mut hasher);
    stack_passes.hash(&mut hasher);
    hasher.finish()
}
