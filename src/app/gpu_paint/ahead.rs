//! Upscales the page of the next turn while the reader looks at this one.
//!
//! An integrated GPU needs 0.3 to 0.4 seconds for one page. Spent inside the
//! turn, that freezes the window. The background worker makes the picture
//! beforehand and it goes into the cache the turn looks in first, so the page
//! appears at once and in its final quality. A page that is not ready is
//! upscaled inside its turn as before: never a fast picture first.
use super::passes::{bounded_realtime_sr_stack_passes, realtime_sr_final_texture_key};
use super::{refine, viewport_rect, GpuPaintResources, GpuPaintSourceKey, RealtimeSrResources};
use crate::app::realtime_sr::background::BackgroundRefiner;
use crate::app::viewer::spread_natural_size;
use crate::app::{SuiSuiViewApp, ViewMode};
use crate::core::deband::ResolvedDeband;
use crate::core::effects::{transformed_page_size, ViewEffects};
use crate::core::gpu_effect::output_size_for_effects;
use crate::core::state::{WgpuDownscaleMethod, WgpuScalePlan, WgpuUpscaleMethod};
use crate::core::worker::PagePixels;
use egui::{PaintCallbackInfo, Rect, Vec2};
use egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
use std::sync::atomic::Ordering;
use std::time::Instant;

/// What the turn will ask the GPU for, known before it happens.
pub(super) struct PageAhead {
    pub(super) source_key: GpuPaintSourceKey,
    pub(super) image_size: [usize; 2],
    pub(super) pixels: PagePixels,
    pub(super) effects: ViewEffects,
    pub(super) upscaler: WgpuUpscaleMethod,
    pub(super) downscaler: WgpuDownscaleMethod,
    pub(super) fixed_2x_sr_min_scale: f32,
    pub(super) deband: ResolvedDeband,
    /// In points. Only the size counts; it decides how often the model runs.
    pub(super) size_on_screen: Vec2,
}

struct AheadCallback {
    page: PageAhead,
    ctx: egui::Context,
}

impl CallbackTrait for AheadCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        // The page on screen creates them; there is no hurry before that.
        if let Some(resources) = callback_resources.get_mut::<GpuPaintResources>() {
            resources.current_pass = self.ctx.cumulative_pass_nr();
            let on_screen = Rect::from_min_size(egui::Pos2::ZERO, self.page.size_on_screen);
            let full_size = viewport_rect(on_screen, screen_descriptor).full_size;
            resources.upscale_ahead(device, queue, &self.page, full_size, &self.ctx);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _: PaintCallbackInfo,
        _: &mut wgpu::RenderPass<'static>,
        _: &CallbackResources,
    ) {
    }
}

impl GpuPaintResources {
    /// Asks the worker for the page's final picture unless it is there already.
    /// Runs after the pages on screen were prepared in the same pass.
    pub(super) fn upscale_ahead(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        page: &PageAhead,
        full_size: [u32; 2],
        ctx: &egui::Context,
    ) {
        let output_size = output_size_for_effects(page.image_size, page.effects);
        let upscaler = WgpuScalePlan::resolve(
            output_size,
            full_size,
            page.upscaler,
            page.downscaler,
            page.fixed_2x_sr_min_scale,
        )
        .effective_upscale_method;
        if !BackgroundRefiner::supports(upscaler) {
            return;
        }
        let stack_passes = bounded_realtime_sr_stack_passes(
            device,
            upscaler,
            page.image_size,
            upscaler.fixed_2x_stack_passes(output_size, full_size),
        );
        let Some(stage_key) = realtime_sr_final_texture_key(
            page.source_key,
            page.image_size,
            upscaler,
            stack_passes,
            page.deband,
        ) else {
            return;
        };
        let ready = self.reuse_intermediate_texture(stage_key).is_some();
        if !ready && !self.picture_ahead_fits(upscaler, page.image_size, stack_passes) {
            return;
        }
        // The upload belongs to the turn's work too, but must not lengthen the
        // frame of the turn before it.
        if self.source_textures.peek(&page.source_key).is_none() {
            let quiet_until = refine::quiet_until(ctx);
            let now = Instant::now();
            if now < quiet_until {
                ctx.request_repaint_after(quiet_until - now);
                return;
            }
        }
        self.ensure_source_texture(
            device,
            queue,
            page.source_key,
            page.image_size,
            &page.pixels,
        );
        if ready {
            return;
        }
        let Some(source_bind_group) = self
            .source_textures
            .peek(&page.source_key)
            .map(|source| source.bind_group.clone())
        else {
            return;
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("suisuiview-upscale-ahead-prepare"),
        });
        let (_, debanded) = self.ensure_debanded_source(
            device,
            &mut encoder,
            page.source_key,
            page.image_size,
            source_bind_group,
            page.deband,
        );
        if debanded.is_some() {
            queue.submit(Some(encoder.finish()));
        }
        self.request_ahead(
            queue,
            page.source_key,
            page.image_size,
            upscaler,
            stack_passes,
            page.deband,
            debanded.as_ref(),
            stage_key,
            ctx,
        );
    }

    /// Whether the picture fits the cache beside everything the pages on screen
    /// use. Otherwise one of the two would push the other out, and the page on
    /// screen would be upscaled again and again.
    fn picture_ahead_fits(
        &self,
        upscaler: WgpuUpscaleMethod,
        source_size: [usize; 2],
        stack_passes: usize,
    ) -> bool {
        let mut size = source_size;
        for _ in 0..stack_passes {
            size = RealtimeSrResources::output_size(upscaler, size);
        }
        let picture_bytes = size[0].saturating_mul(size[1]).saturating_mul(4);
        let in_use: usize = self
            .intermediate_textures
            .iter()
            .filter(|(_, texture)| {
                texture.last_used_pass.load(Ordering::Relaxed) == self.current_pass
            })
            .map(|(_, texture)| texture.byte_size)
            .sum();
        in_use.saturating_add(picture_bytes) <= self.intermediate_texture_budget_bytes
    }
}

impl SuiSuiViewApp {
    /// Whether the next page is upscaled before its turn. Discrete GPUs do it
    /// within the turn's frame and need no memory for it.
    pub(in crate::app) fn upscales_ahead(&self) -> bool {
        self.gpu_is_integrated
            && self.view_mode == ViewMode::Single
            && self.settings.prefetch_enabled
            && !self.background_refine_active()
            && !self.debug_compare.enabled
            && BackgroundRefiner::supports(self.active_wgpu_upscale_method())
    }

    /// Call it after the viewer painted its page: only what is left of the
    /// cache is free for the next one.
    pub(in crate::app) fn upscale_next_page(&self, painter: &egui::Painter, rect: Rect) {
        let Some(page) = self.page_to_upscale_ahead(painter.ctx()) else {
            return;
        };
        painter.add(egui_wgpu::Callback::new_paint_callback(
            rect,
            AheadCallback {
                page,
                ctx: painter.ctx().clone(),
            },
        ));
    }

    /// The page of the next turn in the reading direction, as the turn will
    /// paint it. `None` until it is decoded.
    pub(super) fn page_to_upscale_ahead(&self, ctx: &egui::Context) -> Option<PageAhead> {
        if !self.upscales_ahead()
            || self.session.transition.is_some()
            || self.sibling_book_transition_stabilizing()
            || !self.effect_shader_is_ready()
        {
            return None;
        }
        let index =
            self.page_turn_target_from(self.session.current_page, self.session.last_nav_direction)?;
        let key =
            self.final_quality_page_key(self.page_key_at(index, self.session.target_long_edge)?)?;
        let page = self.session.decoded_pages.peek(&key)?;
        let max_side = ctx.input(|input| input.max_texture_side);
        if page.is_animated || !self.page_uses_wgsl_paint(page.image_size(), max_side) {
            return None;
        }
        let effects = self.display_effects();
        let size = transformed_page_size(
            page.original_width as f32,
            page.original_height as f32,
            effects.transform,
        );
        let scale = self.scale_for(
            self.last_viewer_size_points?,
            spread_natural_size([size]),
            ctx.pixels_per_point(),
        );
        Some(PageAhead {
            source_key: GpuPaintSourceKey {
                book: self.gpu_paint_book_key(),
                page: key,
            },
            image_size: page.image_size(),
            pixels: page.pixels.clone(),
            effects,
            upscaler: self.active_wgpu_upscale_method(),
            downscaler: self.settings.expert_downscale.gpu.method(),
            fixed_2x_sr_min_scale: self.settings.fixed_2x_sr_min_scale(),
            deband: self.active_deband(),
            size_on_screen: size * scale,
        })
    }
}
