use crate::app::gpu_paint::{GpuPaintRequest, GpuPaintSourceKey};
use crate::app::{
    SuiSuiViewApp, TextureCacheKey, TextureEntry, TextureSampling, BYTES_PER_RGBA_PIXEL,
};
use crate::core::effects::ViewEffects;
use crate::core::state::{FitMode, LargeImageAnchor};
use crate::core::worker::PagePixels;
use egui::{
    self, text::LayoutJob, Align, Color32, FontId, ImageData, Pos2, Rect, Stroke, StrokeKind,
    TextureHandle, TextureOptions, Vec2,
};
use std::sync::Arc;

impl SuiSuiViewApp {
    pub(in crate::app) fn paint_placeholder(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        text: &str,
        color: Color32,
        tint: Color32,
    ) {
        let color = color.gamma_multiply(tint.a() as f32 / 255.0);
        painter.rect_stroke(rect, 2.0, Stroke::new(1.0_f32, color), StrokeKind::Inside);
        paint_wrapped_text(painter, rect, text, color);
    }

    /// `active_wgsl` is the caller's answer to whether the page shader draws
    /// this page; otherwise it is a plain texture.
    pub(super) fn paint_ready_gpu_visual(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        request: GpuPaintRequest,
        active_wgsl: bool,
        force_texture_fallback: bool,
        tint: Color32,
    ) -> bool {
        if !active_wgsl {
            let texture = self.texture_for_gpu_fallback(
                ctx,
                request.source_key,
                request.image_size,
                &request.pixels,
                request.effects,
                !force_texture_fallback,
            );
            painter.image(
                texture.id(),
                request.rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                tint,
            );
            return true;
        }

        self.paint_wgsl_effects(painter, request)
    }

    fn texture_for_gpu_fallback(
        &mut self,
        ctx: &egui::Context,
        source_key: GpuPaintSourceKey,
        image_size: [usize; 2],
        pixels: &PagePixels,
        effects: ViewEffects,
        request_present_repaint: bool,
    ) -> TextureHandle {
        // A tool's picture has a source of its own, see `tool_paint_source_key`.
        let is_page = source_key.book == self.gpu_paint_book_key();
        let texture_key = TextureCacheKey {
            picture: (!is_page).then_some(source_key.book),
            page: source_key.page,
            effects,
            sampling: self.texture_sampling_for_page_key(source_key.page),
        };
        if let Some(texture) = self
            .session
            .textures
            .get(&texture_key)
            .map(|entry| entry.texture.clone())
        {
            return texture;
        }

        // egui textures are RGBA. Downscale proportionally only when a page
        // exceeds the device's 2D texture limit (e.g. tall webtoon strips), so
        // oversized pages stay visible instead of painting blank; then apply
        // CPU effects when non-identity so fallback draws never cache
        // uncorrected pixels under an effects key.
        let max_side = ctx.input(|input| input.max_texture_side);
        let base_image = crate::core::worker::color_image_within_texture_limit(
            pixels,
            image_size,
            max_side,
            self.settings.expert_downscale.cpu.filter(),
        );
        let image = if effects == ViewEffects::default() {
            base_image
        } else {
            crate::core::effects::apply_effects_to_owned_image(base_image, effects)
        };
        let texture_byte_size = image
            .size
            .iter()
            .copied()
            .product::<usize>()
            .saturating_mul(BYTES_PER_RGBA_PIXEL);
        let texture = ctx.load_texture(
            format!(
                "page-{}-{}-{:?}",
                source_key.page.page_id.0, source_key.page.target_long_edge, effects
            ),
            ImageData::Color(Arc::new(image)),
            texture_options_for_sampling(texture_key.sampling),
        );
        if request_present_repaint {
            ctx.request_repaint_after(super::super::TEXTURE_PRESENT_REPAINT_DELAY);
        }
        self.session.textures.put(
            texture_key,
            TextureEntry {
                texture: texture.clone(),
                byte_size: texture_byte_size,
            },
        );
        self.prune_texture_cache();
        let dropped_original = self.drop_original_after_texture_upload_if_enabled(source_key.page);
        #[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
        let _ = dropped_original;
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        self.record_cache_snapshot(if dropped_original {
            "original_texture_only_drop"
        } else {
            "gpu_fallback_texture_upload"
        });
        texture
    }

    pub(in crate::app) fn spread_origin(
        &self,
        viewport: Rect,
        spread_size: Vec2,
        offset: Vec2,
    ) -> Pos2 {
        let base = self.spread_base_origin(viewport, spread_size);
        Pos2::new(
            base.x + self.session.pan.x + offset.x,
            base.y + self.session.pan.y + offset.y,
        )
    }

    /// The anchor-resolved spread origin before pan and transition offsets.
    pub(in crate::app) fn spread_base_origin(&self, viewport: Rect, spread_size: Vec2) -> Pos2 {
        let centered_x = viewport.center().x - spread_size.x * 0.5;
        let centered_y = viewport.center().y - spread_size.y * 0.5;
        let x = if spread_size.x > viewport.width()
            && self.settings.large_image_anchor == LargeImageAnchor::TopLeft
        {
            viewport.left()
        } else {
            centered_x
        };
        let y = if spread_size.y > viewport.height()
            && matches!(
                self.settings.large_image_anchor,
                LargeImageAnchor::Top | LargeImageAnchor::TopLeft
            ) {
            viewport.top()
        } else {
            centered_y
        };
        Pos2::new(x, y)
    }

    pub(in crate::app) fn scale_for(
        &self,
        viewport: Vec2,
        natural: Vec2,
        pixels_per_point: f32,
    ) -> f32 {
        let safe = Vec2::new(natural.x.max(1.0), natural.y.max(1.0));
        match self.fit_mode {
            FitMode::FitPage => (viewport.x / safe.x).min(viewport.y / safe.y),
            FitMode::FitWidth => viewport.x / safe.x,
            FitMode::FitHeight => viewport.y / safe.y,
            FitMode::Original => source_pixel_scale(pixels_per_point),
            FitMode::Manual => self.session.manual_zoom * source_pixel_scale(pixels_per_point),
        }
        .clamp(0.02, 32.0)
    }

    /// Overlay a 1px grid on original-pixel boundaries once the page is magnified past the user
    /// threshold. `original_size` is the transformed (rotation-aware) original pixel size, so a
    /// 90° rotation that swaps width/height is honored. Lines are clipped to the visible window
    /// and land exactly on integer original-pixel boundaries.
    pub(in crate::app) fn paint_pixel_grid(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        original_size: Vec2,
        viewport: Rect,
        pixels_per_point: f32,
    ) {
        if !self.settings.pixel_grid_enabled {
            return;
        }
        let min_zoom = self.settings.pixel_grid_min_zoom_pct as f32 / 100.0;
        if pixel_grid_spacing(rect.width() * pixels_per_point, original_size.x, min_zoom).is_none()
        {
            return;
        }
        let clip = viewport.intersect(rect);
        if clip.width() <= 0.0 || clip.height() <= 0.0 {
            return;
        }
        // 1 physical pixel wide; a translucent black boundary reads against light and dark pages.
        let stroke = Stroke::new(
            1.0 / pixels_per_point.max(0.1),
            Color32::from_black_alpha(96),
        );

        let x_step = rect.width() / original_size.x;
        let first_col = ((clip.left() - rect.left()) / x_step)
            .floor()
            .clamp(0.0, original_size.x) as u32;
        let last_col = ((clip.right() - rect.left()) / x_step)
            .ceil()
            .clamp(0.0, original_size.x) as u32;
        for col in first_col..=last_col {
            let x = rect.left() + col as f32 * x_step;
            if x >= clip.left() && x <= clip.right() {
                painter.line_segment(
                    [Pos2::new(x, clip.top()), Pos2::new(x, clip.bottom())],
                    stroke,
                );
            }
        }

        let y_step = rect.height() / original_size.y;
        let first_row = ((clip.top() - rect.top()) / y_step)
            .floor()
            .clamp(0.0, original_size.y) as u32;
        let last_row = ((clip.bottom() - rect.top()) / y_step)
            .ceil()
            .clamp(0.0, original_size.y) as u32;
        for row in first_row..=last_row {
            let y = rect.top() + row as f32 * y_step;
            if y >= clip.top() && y <= clip.bottom() {
                painter.line_segment(
                    [Pos2::new(clip.left(), y), Pos2::new(clip.right(), y)],
                    stroke,
                );
            }
        }
    }
}

pub(in crate::app) fn source_pixel_scale(pixels_per_point: f32) -> f32 {
    1.0 / pixels_per_point.max(0.1)
}

/// Text in the middle of `rect`, wrapped to its width: decoder messages are
/// longer than a page is wide, and two failed pages can be side by side.
pub(super) fn paint_wrapped_text(painter: &egui::Painter, rect: Rect, text: &str, color: Color32) {
    let width = (rect.width().min(painter.clip_rect().width()) - 24.0).max(160.0);
    let mut job = LayoutJob::simple(text.to_owned(), FontId::proportional(16.0), color, width);
    job.halign = Align::Center;
    let galley = painter.layout_job(job);
    // A centred galley has its origin in the middle of its rows.
    let origin = Pos2::new(rect.center().x, rect.center().y - galley.size().y * 0.5);
    painter.galley(origin, galley, color);
}

/// The pan with which a spread that was at `before` and is now `spread_size`
/// large, `base_origin` being its place without a pan, still shows the same
/// detail at `anchor`.
pub(in crate::app) fn pan_keeping_point(
    before: Rect,
    anchor: Pos2,
    spread_size: Vec2,
    base_origin: Pos2,
) -> Vec2 {
    let within = (anchor - before.min) / before.size();
    anchor - within * spread_size - base_origin
}

/// Clamp a pan offset so the spread can never leave the viewport: an axis
/// larger than the viewport pans only until its far edge meets the viewport
/// edge (no gap opens behind it), and an axis that fits inside the viewport
/// stays at its anchored position (pan 0). Zooming out with a large pan
/// therefore pulls the image back on screen instead of losing it off-window.
pub(in crate::app) fn clamp_pan_to_viewport(
    pan: Vec2,
    viewport: Rect,
    spread_size: Vec2,
    base_origin: Pos2,
) -> Vec2 {
    let clamp_axis = |pan: f32, base: f32, view_min: f32, view_len: f32, size: f32| -> f32 {
        if size <= view_len {
            0.0
        } else {
            let min_origin = view_min + view_len - size;
            let max_origin = view_min;
            (base + pan).clamp(min_origin, max_origin) - base
        }
    };
    Vec2::new(
        clamp_axis(
            pan.x,
            base_origin.x,
            viewport.left(),
            viewport.width(),
            spread_size.x,
        ),
        clamp_axis(
            pan.y,
            base_origin.y,
            viewport.top(),
            viewport.height(),
            spread_size.y,
        ),
    )
}

/// On-screen spacing (physical pixels per original image pixel) when the page is magnified at or
/// beyond `min_zoom` (also physical pixels per original pixel); `None` below threshold or for
/// degenerate input.
pub(in crate::app) fn pixel_grid_spacing(
    rect_width_px: f32,
    original_width: f32,
    min_zoom: f32,
) -> Option<f32> {
    if original_width <= 0.0 || rect_width_px <= 0.0 {
        return None;
    }
    let spacing = rect_width_px / original_width;
    (spacing >= min_zoom).then_some(spacing)
}

pub(in crate::app) fn texture_options_for_sampling(sampling: TextureSampling) -> TextureOptions {
    match sampling {
        TextureSampling::Linear => TextureOptions::LINEAR,
        TextureSampling::Nearest => TextureOptions::NEAREST,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clamp_pan_to_viewport, paint_wrapped_text, pan_keeping_point, pixel_grid_spacing,
        source_pixel_scale, texture_options_for_sampling,
    };
    use crate::app::{gpu_visual_needs_wgsl, TextureSampling};
    use crate::core::deband::ResolvedDeband;
    use crate::core::effects::ViewEffects;
    use crate::core::state::{WgpuDownscaleMethod, WgpuUpscaleMethod};
    use egui::{Color32, Pos2, Rect, TextureOptions, Vec2};

    #[test]
    fn auto_gpu_visual_uses_cpu_texture_path_for_downscale_without_effects() {
        assert!(!gpu_visual_needs_wgsl(
            [2000, 3000],
            [1000, 1500],
            ViewEffects::default(),
            WgpuUpscaleMethod::Recommended,
            WgpuDownscaleMethod::Bilinear,
            1.10,
            ResolvedDeband::Off,
        ));
        assert!(gpu_visual_needs_wgsl(
            [2000, 3000],
            [1000, 1500],
            ViewEffects::default(),
            WgpuUpscaleMethod::Recommended,
            WgpuDownscaleMethod::Hamming,
            1.10,
            ResolvedDeband::Off,
        ));
        // Deband forces the WGSL path even for an otherwise-native downscale with
        // no effects, so the pre-pass actually runs.
        assert!(gpu_visual_needs_wgsl(
            [2000, 3000],
            [1000, 1500],
            ViewEffects::default(),
            WgpuUpscaleMethod::Recommended,
            WgpuDownscaleMethod::Bilinear,
            1.10,
            ResolvedDeband::Medium,
        ));
    }

    #[test]
    fn gpu_visual_uses_wgsl_for_auto_upscale_explicit_methods_and_effects() {
        assert!(gpu_visual_needs_wgsl(
            [800, 1200],
            [1600, 2400],
            ViewEffects::default(),
            WgpuUpscaleMethod::Recommended,
            WgpuDownscaleMethod::Bilinear,
            1.10,
            ResolvedDeband::Off,
        ));
        assert!(gpu_visual_needs_wgsl(
            [800, 1200],
            [1600, 2400],
            ViewEffects::default(),
            WgpuUpscaleMethod::WgslNisStyle,
            WgpuDownscaleMethod::Bilinear,
            1.10,
            ResolvedDeband::Off,
        ));
        assert!(gpu_visual_needs_wgsl(
            [2000, 3000],
            [1000, 1500],
            ViewEffects {
                invert_colors: true,
                ..ViewEffects::default()
            },
            WgpuUpscaleMethod::Recommended,
            WgpuDownscaleMethod::Bilinear,
            1.10,
            ResolvedDeband::Off,
        ));
    }

    #[test]
    fn pixel_grid_spacing_reports_at_and_above_threshold() {
        // 1600 physical px across 200 original px = 8.0x magnification == 800% threshold.
        assert_eq!(pixel_grid_spacing(1600.0, 200.0, 8.0), Some(8.0));
        assert_eq!(pixel_grid_spacing(2000.0, 200.0, 8.0), Some(10.0));
    }

    #[test]
    fn pixel_grid_spacing_below_threshold_is_none() {
        assert_eq!(pixel_grid_spacing(1400.0, 200.0, 8.0), None);
    }

    #[test]
    fn pixel_grid_spacing_rejects_degenerate_inputs() {
        assert_eq!(pixel_grid_spacing(1600.0, 0.0, 8.0), None);
        assert_eq!(pixel_grid_spacing(1600.0, -10.0, 8.0), None);
        assert_eq!(pixel_grid_spacing(0.0, 200.0, 8.0), None);
    }

    #[test]
    fn source_pixel_scale_maps_one_image_pixel_to_one_physical_pixel() {
        assert_eq!(source_pixel_scale(1.25), 0.8);
        assert_eq!(source_pixel_scale(1.0), 1.0);
    }

    #[test]
    fn pan_is_zeroed_when_the_spread_fits_the_viewport() {
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        // Zoomed out far with a huge stale pan: the image fits, so it snaps back.
        let clamped = clamp_pan_to_viewport(
            Vec2::new(4000.0, -3000.0),
            viewport,
            Vec2::new(400.0, 300.0),
            Pos2::new(300.0, 250.0),
        );
        assert_eq!(clamped, Vec2::ZERO);
    }

    #[test]
    fn pan_on_a_larger_axis_stops_at_the_viewport_edges() {
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        let spread = Vec2::new(2000.0, 800.0);
        // Centered base: origin x = 500 - 1000 = -500.
        let base = Pos2::new(-500.0, 0.0);
        // Panning right beyond the limit: the left edge may reach the viewport
        // left (origin 0), so pan clamps to +500.
        let clamped = clamp_pan_to_viewport(Vec2::new(2500.0, 0.0), viewport, spread, base);
        assert_eq!(clamped, Vec2::new(500.0, 0.0));
        // Panning left: the right edge may reach the viewport right
        // (origin -1000), so pan clamps to -500.
        let clamped = clamp_pan_to_viewport(Vec2::new(-2500.0, 0.0), viewport, spread, base);
        assert_eq!(clamped, Vec2::new(-500.0, 0.0));
        // In-range pans are untouched.
        let clamped = clamp_pan_to_viewport(Vec2::new(123.0, 0.0), viewport, spread, base);
        assert_eq!(clamped, Vec2::new(123.0, 0.0));
    }

    #[test]
    fn pan_clamp_respects_a_non_centered_base_origin() {
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        let spread = Vec2::new(2000.0, 800.0);
        // Top-left anchored base: origin already at the viewport left, so only
        // leftward panning (down to origin -1000) is available.
        let base = Pos2::new(0.0, 0.0);
        let clamped = clamp_pan_to_viewport(Vec2::new(700.0, 0.0), viewport, spread, base);
        assert_eq!(clamped, Vec2::ZERO);
        let clamped = clamp_pan_to_viewport(Vec2::new(-1700.0, 0.0), viewport, spread, base);
        assert_eq!(clamped, Vec2::new(-1000.0, 0.0));
    }

    #[test]
    fn zooming_keeps_the_detail_under_the_anchor() {
        let before = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        let panned = before.translate(Vec2::new(-120.0, 35.0));
        let anchor = Pos2::new(900.0, 100.0);
        let size = Vec2::new(1100.0, 880.0);
        let centred = Pos2::new(-50.0, -40.0);
        // The base jumps from the middle to a corner when a page starts to
        // overflow and the large-image setting says so.
        for (before, base) in [(before, centred), (panned, centred), (panned, Pos2::ZERO)] {
            let after =
                Rect::from_min_size(base + pan_keeping_point(before, anchor, size, base), size);
            let was = (anchor - before.min) / before.size();
            let is = (anchor - after.min) / after.size();
            assert!((was - is).length() < 1e-4, "{was:?} {is:?}");
        }
        // The same size stays exactly where it was dragged to.
        let pan = pan_keeping_point(panned, anchor, panned.size(), Pos2::ZERO);
        assert!((pan - Vec2::new(-120.0, 35.0)).length() < 1e-3, "{pan:?}");
    }

    #[test]
    fn a_long_page_error_stays_within_its_page() {
        let page = Rect::from_min_size(Pos2::new(300.0, 0.0), Vec2::new(400.0, 600.0));
        let message = "the decoder gave up on this page ".repeat(6);
        let output = egui::Context::default().run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 600.0))),
                ..Default::default()
            },
            |ctx| {
                let painter = ctx.layer_painter(egui::LayerId::background());
                paint_wrapped_text(&painter, page, &message, Color32::WHITE);
            },
        );
        let text = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some(text),
                _ => None,
            })
            .expect("the message is painted");
        let bounds = text.visual_bounding_rect();
        assert!(text.galley.rows.len() > 1);
        assert!(page.contains_rect(bounds), "{bounds:?}");
        assert!((bounds.center().x - page.center().x).abs() < 20.0);
    }

    #[test]
    fn original_inspection_texture_uses_nearest_sampler() {
        assert_eq!(
            texture_options_for_sampling(TextureSampling::Nearest),
            TextureOptions::NEAREST
        );
        assert_eq!(
            texture_options_for_sampling(TextureSampling::Linear),
            TextureOptions::LINEAR
        );
    }
}
