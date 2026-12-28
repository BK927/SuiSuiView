//! App-side quality policy and assembly of immutable GPU paint callbacks.
use super::{
    draw_id, gpu_cached_texture_bytes_live, GpuCleanupCallback, GpuEffectCallback, GpuPaintRequest,
    GpuPaintSourceKey, GpuPoolBudgets,
};
use crate::app::external_tool::{chosen_upscaler, PLAIN_ENLARGEMENT};
use crate::app::{PageCacheKey, SuiSuiViewApp, ViewMode};
use crate::core::deband::ResolvedDeband;
use crate::core::state::{FitMode, RendererMode, WgpuUpscaleMethod};
use egui::Rect;
use std::hash::{Hash, Hasher};

impl SuiSuiViewApp {
    pub(in crate::app) fn gpu_paint_book_key(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.session.book_id.hash(&mut hasher);
        self.session.opened_path.hash(&mut hasher);
        hasher.finish()
    }

    /// The source key of the picture `serial` an external tool made for `page`.
    /// The GPU caches know a source only by this key, so the tool's pixels, the
    /// page's own and an earlier picture must never share one.
    pub(in crate::app) fn tool_paint_source_key(
        &self,
        page: PageCacheKey,
        serial: u64,
    ) -> GpuPaintSourceKey {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (self.gpu_paint_book_key(), "tool picture", serial).hash(&mut hasher);
        GpuPaintSourceKey {
            book: hasher.finish(),
            page,
        }
    }

    pub(in crate::app) fn active_wgpu_upscale_method(&self) -> WgpuUpscaleMethod {
        self.active_wgpu_upscale_method_for_fit(self.fit_mode)
    }

    pub(in crate::app) fn active_wgpu_upscale_method_for_fit(
        &self,
        fit_mode: FitMode,
    ) -> WgpuUpscaleMethod {
        if self.adjustments.uncorrected {
            return WgpuUpscaleMethod::None;
        }
        self.configured_wgpu_upscale_method_for_fit(fit_mode)
    }

    /// Display-only bypasses must not change the source preparation/cache policy.
    pub(in crate::app) fn configured_wgpu_upscale_method_for_fit(
        &self,
        fit_mode: FitMode,
    ) -> WgpuUpscaleMethod {
        if !fit_mode_allows_display_upscale(fit_mode)
            || !self.gpu_effects_available
            || self.gpu_target_format.is_none()
            || !matches!(self.settings.renderer_mode, RendererMode::Wgpu)
        {
            return WgpuUpscaleMethod::None;
        }
        let method = wgpu_upscale_method_from_settings(self.settings.wgpu_upscale_method);
        if chosen_upscaler(&self.settings, &self.page_tools).is_some()
            && (!self.external_tool.is_paused() || method == WgpuUpscaleMethod::None)
        {
            // While a plugin upscaler is active, enlarge waiting pages plainly
            // instead of flashing a built-in upscaler first. If it pauses, fall
            // back to the chosen built-in upscaler (or keep plain enlargement
            // when None is selected so decoded pages stay at native size).
            return PLAIN_ENLARGEMENT;
        }
        method
    }

    /// The debanding strength active for the current view, or `Off`. Gated on the
    /// same conditions as the display upscaler: WGPU backend live, GPU effects
    /// available, and a fit mode that is not the Manual/Original
    /// source-inspection path (those must show true pixels).
    pub(in crate::app) fn active_deband(&self) -> ResolvedDeband {
        if self.adjustments.uncorrected
            || !fit_mode_allows_display_upscale(self.fit_mode)
            || !self.gpu_effects_available
            || self.gpu_target_format.is_none()
            || !matches!(self.settings.renderer_mode, RendererMode::Wgpu)
        {
            return ResolvedDeband::Off;
        }
        ResolvedDeband::resolve(self.settings.deband, self.settings.custom_deband)
    }

    /// WGSL painting needs working GPU effects and a usable `gpu_target_format`.
    /// The selected downscaler is resolved by `WgpuScalePlan`, including its
    /// native-passthrough case, so no per-effect/upscale gating is needed here.
    pub(in crate::app) fn can_paint_wgsl_effects(&self) -> bool {
        self.gpu_effects_available && self.gpu_target_format.is_some()
    }

    /// Whether the page shader can draw. Without a device, as in tests, nothing
    /// is on its way either.
    pub(in crate::app) fn effect_shader_is_ready(&self) -> bool {
        self.effect_shader
            .as_ref()
            .is_none_or(crate::app::gpu_paint::EffectShader::is_ready)
    }

    /// Whether pages show a fast image first and the upscaler's result later.
    pub(in crate::app) fn background_refine_active(&self) -> bool {
        self.settings.background_refine || self.refine_replaces_foreground()
    }

    /// Whether that happens without being asked for, in place of upscaling
    /// inside the frame.
    pub(in crate::app) fn refine_replaces_foreground(&self) -> bool {
        outgrows_a_frame(self.gpu_is_integrated, self.view_mode)
    }

    pub(in crate::app) fn paint_wgsl_effects(
        &self,
        painter: &egui::Painter,
        request: GpuPaintRequest,
    ) -> bool {
        let Some(target_format) = self.gpu_target_format else {
            return false;
        };
        if !self.effect_shader_is_ready() {
            return false;
        }
        let pool_budgets = GpuPoolBudgets {
            source_texture_bytes: crate::app::gpu_source_texture_budget_bytes(&self.settings),
            intermediate_texture_bytes: crate::app::gpu_intermediate_texture_budget_bytes(
                &self.settings,
            ),
        };
        let callback = GpuEffectCallback {
            source_key: request.source_key,
            image_size: request.image_size,
            pixels: request.pixels,
            effects: request.effects,
            wgpu_upscale_method: request.wgpu_upscale_method,
            wgpu_downscale_method: request.wgpu_downscale_method,
            fixed_2x_sr_min_scale_pct: request.fixed_2x_sr_min_scale_pct,
            opacity: request.opacity.clamp(0.0, 1.0),
            deband: request.deband,
            zoom_in_motion: request.zoom_in_motion,
            size_in_motion: request.size_in_motion,
            linear_downscale: request.linear_downscale,
            background_refine: self.background_refine_active()
                && crate::app::realtime_sr::background::BackgroundRefiner::supports(
                    request.wgpu_upscale_method,
                ),
            inspection: request.inspection,
            pool_budgets,
            rect: request.rect,
            target_format,
            draw_id: draw_id(
                request.source_key,
                request.effects,
                request.wgpu_upscale_method,
                request.wgpu_downscale_method,
                request.fixed_2x_sr_min_scale_pct,
                request.deband,
                request.zoom_in_motion,
                request.slot,
            ) ^ if request.linear_downscale {
                0x639a850d
            } else {
                0
            },
            shader: self.effect_shader.clone(),
            ctx: painter.ctx().clone(),
        };
        painter.add(egui_wgpu::Callback::new_paint_callback(
            request.rect,
            callback,
        ));
        true
    }

    /// Call it before the frame paints a page: callbacks are prepared in the
    /// order they are added, and this one may free what a page needs.
    pub(in crate::app) fn paint_pending_gpu_cleanup(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
    ) {
        // Without textures there is nothing to free, as always under Glow,
        // which knows no WGPU callbacks.
        let book_closed = std::mem::take(&mut self.pending_gpu_book_cleanup)
            && gpu_cached_texture_bytes_live() > 0;
        let inspection_over = std::mem::take(&mut self.pending_gpu_original_inspection_cleanup);
        if !book_closed && !inspection_over {
            return;
        }
        painter.add(egui_wgpu::Callback::new_paint_callback(
            rect,
            GpuCleanupCallback { book_closed },
        ));
    }
}

/// The vertical view enlarges whole pages to the window's width, often two at a
/// time. Doing that inside a frame froze the window for one to two seconds on
/// an Intel UHD 620, so integrated GPUs always do it behind the first image.
fn outgrows_a_frame(integrated_gpu: bool, view_mode: ViewMode) -> bool {
    integrated_gpu && view_mode == ViewMode::VerticalStrip
}

pub(in crate::app) fn fit_mode_allows_display_upscale(fit_mode: FitMode) -> bool {
    !matches!(fit_mode, FitMode::Manual | FitMode::Original)
}

/// The method that runs for a saved choice; never `Recommended` itself.
pub(super) fn wgpu_upscale_method_from_settings(
    upscaler: WgpuUpscaleMethod,
) -> WgpuUpscaleMethod {
    match upscaler {
        WgpuUpscaleMethod::None => WgpuUpscaleMethod::None,
        upscaler if upscaler.user_selectable() => upscaler.resolved(),
        _ => WgpuUpscaleMethod::RECOMMENDED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_vertical_view_on_an_integrated_gpu_outgrows_a_frame() {
        assert!(outgrows_a_frame(true, ViewMode::VerticalStrip));
        assert!(!outgrows_a_frame(true, ViewMode::Single));
        assert!(!outgrows_a_frame(false, ViewMode::VerticalStrip));
    }
}
