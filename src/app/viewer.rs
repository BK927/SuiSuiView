use super::gpu_paint::{GpuPaintRequest, GpuPaintSourceKey};
use super::perf;
use super::{
    gpu_visual_needs_wgsl, rect_target_size, ui, PageCacheKey, SuiSuiViewApp, TextureCacheKey,
    TextureEntry, TextureSampling, BYTES_PER_RGBA_PIXEL,
};
use crate::core::effects::{
    apply_effects_to_image, compose_images_horizontally, transformed_page_size, ViewEffects,
};
use crate::core::source::BookSource;
use crate::core::state::{FitMode, PageTransitionStyle};
use crate::core::worker::{DecodeBackend, MAX_TARGET_LONG_EDGE};
use egui::{
    self, Align2, Color32, ColorImage, FontId, ImageData, Pos2, Rect, Sense, Stroke, StrokeKind,
    Vec2,
};
use std::sync::Arc;
use std::time::Duration;
#[cfg(feature = "perf-diagnostics")]
use std::time::Instant;

mod interaction;
mod model;
mod page_visual;
mod paint_helpers;
mod strip;
mod transition;

pub(in crate::app) use interaction::{
    target_long_edge_for_view, OriginalPageSize, ViewTargetSettle,
};
pub(in crate::app) use model::{
    double_spread_indices, ordered_spread_indices, page_visual_size,
    smart_spread_indices_for_metrics, spread_natural_size, worker_center_page_for_mode,
    CurrentViewState, PageMetrics, PageRenderInfo, PageVisual, PrepareScaleState, Transition,
    ViewMode, WgpuScaleState,
};
pub(in crate::app) use paint_helpers::texture_options_for_sampling;
pub(in crate::app) use strip::{StripAnchor, StripDimScanWorker};
pub(in crate::app) use transition::{
    paint_book_flip_shadow, transition_paint_params, transition_screen_sign,
};

pub(in crate::app) const TRANSITION_MS: f32 = 120.0;
pub(in crate::app) const SPREAD_GAP_POINTS: f32 = 14.0;
/// GPU draw-slots (see `GpuPaintRequest::slot`): the settled spread and a
/// transition's to-leg share 0; the from-leg uses a distinct slot so the two
/// legs never recycle one params buffer in a frame. Debug-compare panes use 1/2,
/// but that mode never coexists with a transition.
const MAIN_VIEWER_SLOT: u8 = 0;
const TRANSITION_FROM_SLOT: u8 = 3;
const WGPU_PRESENT_CONFIRM_REPAINT_DELAY: Duration = Duration::from_millis(16);
const WGPU_SIBLING_VISIBLE_HOLD: Duration = Duration::from_millis(260);

struct SpreadPaint<'a> {
    viewport: Rect,
    indices: &'a [usize],
    target_long_edge: u32,
    offset: Vec2,
    scale: Vec2,
    alpha: f32,
    /// Whether the Glow draw-time kernel may enlarge these pages. False during a
    /// page-turn transition (moving/fading content stays on the plain path).
    allow_kernel: bool,
    /// Whether this is the steady-state paint of the current spread rather than a
    /// transition leg. Only a settled paint may record the view state the top
    /// bar's scaler chip reads: a transition animates the incoming page's
    /// geometry, so the plan resolved from it is not what the page will settle on.
    settled: bool,
    /// GPU draw-slot for this leg's pages (see `GpuPaintRequest::slot`).
    slot: u8,
}

/// Per-page paint result the spread and strip loops fold together: whether the
/// page fully drew (spread completion gate), and the two sibling-book WGPU flags.
#[derive(Clone, Copy, Default)]
pub(in crate::app::viewer) struct PagePaintOutcome {
    pub(in crate::app::viewer) fully_drawn: bool,
    pub(in crate::app::viewer) used_wgpu_callback: bool,
    pub(in crate::app::viewer) needs_sibling_visible_hold: bool,
}

impl PagePaintOutcome {
    /// A page that drew completely with no pending sibling-book hold — the
    /// `Ready`, painted-`ReadyGpu`, and `Failed` cases. `Loading` uses
    /// `default()` (not fully drawn).
    fn fully_drawn() -> Self {
        Self {
            fully_drawn: true,
            ..Self::default()
        }
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn effected_page_image(
        &self,
        index: usize,
        target_long_edge: u32,
    ) -> Option<ColorImage> {
        let key = self.page_key_at(index, target_long_edge)?;
        let best_key = self.best_page_key(key)?;
        let page = self.session.decoded_pages.peek(&best_key)?;
        Some(apply_effects_to_image(
            &page.color_image(),
            self.display_effects(),
        ))
    }

    pub(in crate::app) fn compose_spread_image(
        &self,
        indices: &[usize],
        target_long_edge: u32,
    ) -> Option<ColorImage> {
        let images = indices
            .iter()
            .map(|index| self.effected_page_image(*index, target_long_edge))
            .collect::<Option<Vec<_>>>()?;
        compose_images_horizontally(&images, SPREAD_GAP_POINTS as usize)
    }

    pub(in crate::app) fn spread_indices(&self) -> Vec<usize> {
        self.spread_indices_for(self.session.current_page)
    }

    pub(in crate::app) fn spread_indices_for(&self, page: usize) -> Vec<usize> {
        ordered_spread_indices(
            self.spread_indices_for_unordered(page),
            self.view_mode,
            self.reading_direction,
        )
    }

    pub(in crate::app) fn spread_indices_for_unordered(&self, page: usize) -> Vec<usize> {
        let Some(source) = self.session.source.as_ref() else {
            return Vec::new();
        };
        let page_count = source.page_count();
        if page_count == 0 {
            return Vec::new();
        }

        let page = page.min(page_count - 1);
        match self.view_mode {
            ViewMode::Single | ViewMode::VerticalStrip => vec![page],
            ViewMode::DoubleLeftToRight | ViewMode::DoubleRightToLeft => {
                double_spread_indices(page, page_count)
            }
            ViewMode::SmartDoubleLeftToRight | ViewMode::SmartDoubleRightToLeft => {
                self.smart_spread_indices_for(page, page_count)
            }
        }
    }

    pub(in crate::app) fn smart_spread_indices_for(
        &self,
        page: usize,
        page_count: usize,
    ) -> Vec<usize> {
        smart_spread_indices_for_metrics(page, page_count, self.smart_phase_for(page), |index| {
            self.page_metrics_at(index)
        })
    }

    /// The pairing grid `page` is shown on. The pages on screen keep theirs
    /// while a turn that shifts the grid is still being prepared.
    fn smart_phase_for(&self, page: usize) -> u8 {
        match self.session.phase_on_screen {
            Some(phase) if page == self.session.current_page => phase,
            _ => self.session.smart_spread_phase,
        }
    }

    /// Metrics for the page currently at `index`, resolved through the page's
    /// stable id (None when the index does not map or metrics have not arrived).
    pub(in crate::app) fn page_metrics_at(&self, index: usize) -> Option<PageMetrics> {
        let page_id = self.session.source.as_ref()?.page_id(index)?;
        self.session.page_metrics.get(&page_id).copied()
    }

    /// The pages are turned by 90 or 270 degrees, so on screen the width and
    /// height of their metrics trade places.
    pub(in crate::app) fn pages_lie_sideways(&self) -> bool {
        self.session.effects.transform.rotation_quadrants % 2 == 1
    }

    pub(in crate::app) fn visible_page_count(&self) -> usize {
        if self.view_mode == ViewMode::VerticalStrip {
            // Strip shows many pages; the worker's visible-page hint tracks the
            // last frame's virtualized window (at least one).
            self.session.strip_visible_indices.len().max(1)
        } else {
            self.view_mode.step()
        }
    }

    /// Indices currently on screen: the paged spread in paged modes, the last
    /// virtualized strip window in strip mode. The seam that lets prefetch
    /// pinning and original-size probing see the strip's many visible pages.
    pub(in crate::app) fn visible_page_indices(&self) -> Vec<usize> {
        if self.view_mode == ViewMode::VerticalStrip {
            self.session.strip_visible_indices.clone()
        } else {
            self.spread_indices()
        }
    }

    pub(in crate::app) fn worker_center_page(&self) -> usize {
        worker_center_page_for_mode(
            self.session.current_page,
            self.view_mode,
            self.session.smart_spread_phase,
        )
    }

    pub(in crate::app) fn show_viewer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let available = ui.available_size();
        // Not `click_and_drag`, which Tab stops at: with the focus on the page
        // no shortcut would work.
        let (rect, response) = ui.allocate_exact_size(available, Sense::CLICK | Sense::DRAG);
        let painter = ui.painter_at(rect);
        self.last_viewer_size_points = Some(rect.size());
        let size_px = (rect.size() * ctx.pixels_per_point()).round();
        if self
            .session
            .view_target_settle
            .observe_viewer_size([size_px.x as u32, size_px.y as u32])
        {
            // Pages draw uncached while the size moves; one more frame once it
            // holds still lets them settle into the GPU quality caches.
            ctx.request_repaint();
        }
        self.paint_pending_gpu_cleanup(&painter, rect);

        painter.rect_filled(rect, 0.0, ui::theme::VIEWER_BG);
        if self.settings.show_main_border {
            painter.rect_stroke(
                rect.shrink(0.5),
                0.0,
                Stroke::new(1.0_f32, ui::theme::SUBTLE_STROKE),
                StrokeKind::Inside,
            );
        }
        self.show_context_menu(ctx, &response);

        if self.session.source.is_none() {
            self.session.current_view_state = None;
            if self.delete_in_progress() {
                return;
            }
            if let Some(failure) = &self.open_failure {
                paint_helpers::paint_wrapped_text(&painter, rect, failure, ui::theme::TEXT_PRIMARY);
                return;
            }
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                self.i18n().text("viewer.empty"),
                FontId::proportional(22.0),
                ui::theme::TEXT_PRIMARY,
            );
            return;
        }

        if !self.loader_pending {
            self.update_target_long_edge(ctx, rect.size());
        }
        self.handle_viewer_pointer(ui, &response);

        self.begin_compare_frame();

        if self.view_mode == ViewMode::VerticalStrip {
            // Continuous vertical scroll owns its own layout and paint; the paged
            // transition/spread/pan path below is skipped entirely. Page arrows are
            // meaningless in a strip, so only the filename overlay is drawn.
            self.paint_strip(ctx, &painter, rect);
            self.paint_debug_compare_overlay(ctx, &painter, rect);
            self.paint_filename_overlay(ctx, &painter, rect);
            self.show_page_seek_bar(ctx, rect);
            return;
        }

        let current_indices = self.spread_indices();
        // A completed transition must not paint from_indices: no further repaint is
        // requested once it drops, so the reactive host would freeze the ghost frame.
        // Elapsed is read once and reused below so the completion check and the
        // painted `t` cannot disagree across the TRANSITION_MS boundary.
        let transition = self
            .session
            .transition
            .take()
            .map(|transition| {
                let elapsed_ms = transition.started_at.elapsed().as_secs_f32() * 1000.0;
                (transition, elapsed_ms)
            })
            .filter(|(_, elapsed_ms)| *elapsed_ms < TRANSITION_MS);
        if let Some((transition, elapsed_ms)) = transition {
            let t = (elapsed_ms / TRANSITION_MS).clamp(0.0, 1.0);
            let paint = transition_paint_params(transition.style, t, transition.screen_sign, rect);
            let current_target_long_edge = self.session.target_long_edge;

            self.paint_spread(
                ctx,
                &painter,
                SpreadPaint {
                    viewport: rect,
                    indices: &transition.from_indices,
                    target_long_edge: transition.target_long_edge,
                    // The turn reset the pan, and a drag moves the new page only.
                    offset: paint.from_offset + transition.from_pan - self.session.pan,
                    scale: paint.from_scale,
                    alpha: paint.from_alpha,
                    allow_kernel: false,
                    settled: false,
                    slot: TRANSITION_FROM_SLOT,
                },
            );
            if transition.style == PageTransitionStyle::BookFlip2d {
                paint_book_flip_shadow(&painter, rect, transition.screen_sign, t);
            }
            self.paint_spread(
                ctx,
                &painter,
                SpreadPaint {
                    viewport: rect,
                    indices: &current_indices,
                    target_long_edge: current_target_long_edge,
                    offset: paint.to_offset,
                    scale: paint.to_scale,
                    alpha: paint.to_alpha,
                    allow_kernel: false,
                    settled: false,
                    slot: MAIN_VIEWER_SLOT,
                },
            );

            if t < 1.0 {
                self.session.transition = Some(transition);
            }
        } else {
            self.paint_spread(
                ctx,
                &painter,
                SpreadPaint {
                    viewport: rect,
                    indices: &current_indices,
                    target_long_edge: self.session.target_long_edge,
                    offset: Vec2::ZERO,
                    scale: Vec2::splat(1.0),
                    alpha: 1.0,
                    allow_kernel: true,
                    settled: true,
                    slot: MAIN_VIEWER_SLOT,
                },
            );
        }
        self.paint_filename_overlay(ctx, &painter, rect);
        self.paint_debug_compare_overlay(ctx, &painter, rect);
        self.paint_page_arrows(ctx, &painter, &response);
        self.show_page_seek_bar(ctx, rect);
    }

    fn paint_filename_overlay(&self, ctx: &egui::Context, painter: &egui::Painter, rect: Rect) {
        if !self.settings.show_filename_overlay || self.top_bar_takes_space() {
            return;
        }
        if self.top_bar_is_visible(ctx) {
            return;
        }
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        let text = filename_overlay_text(source.as_ref(), self.session.current_page);
        let font = FontId::proportional(13.0);
        let galley = painter.layout_no_wrap(text, font, ui::theme::TEXT_PRIMARY);
        let max_width = (rect.width() - 36.0).max(80.0);
        let overlay_rect = Rect::from_min_size(
            rect.min + egui::vec2(14.0, 12.0),
            egui::vec2(galley.size().x.min(max_width) + 18.0, 30.0),
        );
        painter.rect_filled(
            overlay_rect,
            6.0,
            Color32::from_rgba_unmultiplied(14, 16, 20, 208),
        );
        let clipped = painter.with_clip_rect(overlay_rect.shrink2(egui::vec2(9.0, 0.0)));
        // From the right, so that text that is too long loses its beginning
        // and not the end of the file name.
        clipped.galley(
            egui::pos2(
                overlay_rect.right() - 9.0 - galley.size().x,
                overlay_rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            ui::theme::TEXT_PRIMARY,
        );
    }

    /// Remember the zoom a fit mode came to: the first manual zoom step starts
    /// from it and the top bar shows it. The bar was drawn before the page, so
    /// a change needs one more frame.
    fn note_painted_zoom(&mut self, ctx: &egui::Context, scale: f32) {
        let zoom = scale / paint_helpers::source_pixel_scale(ctx.pixels_per_point());
        let changed = self
            .session
            .painted_zoom
            .is_none_or(|previous| (previous - zoom).abs() > 0.001);
        self.session.painted_zoom = Some(zoom);
        if changed && self.fit_mode != FitMode::Manual {
            ctx.request_repaint();
        }
    }

    fn paint_spread(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        request: SpreadPaint<'_>,
    ) {
        if request.indices.is_empty() {
            return;
        }

        let mut pages = Vec::with_capacity(request.indices.len());
        for index in request.indices {
            let visual = self.page_visual(ctx, *index, request.target_long_edge);
            let size = page_visual_size(&visual);
            pages.push((*index, visual, size));
        }

        let gap = if pages.len() > 1 {
            SPREAD_GAP_POINTS
        } else {
            0.0
        };
        let natural = spread_natural_size(pages.iter().map(|(_index, _visual, size)| *size));
        let scale = self.scale_for(request.viewport.size(), natural, ctx.pixels_per_point());
        let spread_width = natural.x * scale * request.scale.x;
        let spread_height = natural.y * scale * request.scale.y;
        let spread_size = Vec2::new(spread_width, spread_height);
        // Keep the image reachable: on the settled plain paint (no transition
        // offset, full alpha) pull the stored pan back so the spread can never
        // sit entirely outside the viewport — zooming out with a large pan used
        // to leave the image lost off-window.
        if request.offset == Vec2::ZERO && request.alpha >= 1.0 {
            if pages.iter().all(|(_, visual, _)| visual.is_ready()) {
                self.note_painted_zoom(ctx, scale);
            }
            let base_origin = self.spread_base_origin(request.viewport, spread_size);
            if request.settled {
                if let Some((before, anchor)) = self.session.zoom_from.take() {
                    self.session.pan = paint_helpers::pan_keeping_point(
                        before,
                        anchor.unwrap_or(request.viewport.center()),
                        spread_size,
                        base_origin,
                    );
                }
            }
            self.session.pan = paint_helpers::clamp_pan_to_viewport(
                self.session.pan,
                request.viewport,
                spread_size,
                base_origin,
            );
        }
        let mut cursor = self.spread_origin(request.viewport, spread_size, request.offset);
        if request.settled {
            self.session.painted_spread = Some(Rect::from_min_size(cursor, spread_size));
            self.session.spread_overflows_height =
                spread_size.y > request.viewport.height() + 0.5;
        }

        let mut spread_contains_current = false;
        let mut spread_fully_drawn = true;
        let mut spread_uses_wgpu_paint_callback = false;
        let mut spread_needs_sibling_visible_hold = false;
        for (index, visual, size) in pages {
            if index == self.session.current_page {
                spread_contains_current = true;
            }
            let page_size = Vec2::new(
                size.x * scale * request.scale.x,
                size.y * scale * request.scale.y,
            );
            let top = cursor.y + (spread_height - page_size.y) * 0.5;
            let page_rect = Rect::from_min_size(Pos2::new(cursor.x, top), page_size);

            let outcome = self.paint_page_visual(
                ctx,
                painter,
                request.viewport,
                index,
                visual,
                page_rect,
                request.alpha,
                request.allow_kernel,
                request.settled,
                request.slot,
            );
            spread_fully_drawn &= outcome.fully_drawn;
            spread_uses_wgpu_paint_callback |= outcome.used_wgpu_callback;
            spread_needs_sibling_visible_hold |= outcome.needs_sibling_visible_hold;

            cursor.x += page_size.x + gap * scale;
        }
        if spread_contains_current && spread_fully_drawn {
            self.mark_current_book_visual_painted_after_spread(
                ctx,
                spread_uses_wgpu_paint_callback,
                spread_needs_sibling_visible_hold,
            );
        }
    }

    /// Paint one page's visual into `page_rect` and report the flags the spread
    /// (and strip) loops accumulate. Shared verbatim by `paint_spread` and
    /// `paint_strip`. `tint`/`full_alpha` are derived from `alpha` so the GPU
    /// opacity stays the exact `alpha` the spread passes during a transition.
    // Per-page paint surface shared by two callers; a params struct would be pure boilerplate.
    #[allow(clippy::too_many_arguments)]
    fn paint_page_visual(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        viewport: Rect,
        index: usize,
        visual: PageVisual,
        page_rect: Rect,
        alpha: f32,
        allow_kernel: bool,
        settled: bool,
        slot: u8,
    ) -> PagePaintOutcome {
        if let Some(fully_drawn) =
            self.paint_compare_page(ctx, painter, viewport, page_rect, &visual)
        {
            return PagePaintOutcome {
                fully_drawn,
                used_wgpu_callback: true,
                needs_sibling_visible_hold: false,
            };
        }
        let size = page_visual_size(&visual);
        let tint = Color32::from_white_alpha((alpha.clamp(0.0, 1.0) * 255.0) as u8);
        // The pixel grid is a steady-state inspection aid; suppress it while a spread animates.
        let full_alpha = alpha >= 1.0;
        match visual {
            PageVisual::Ready {
                texture,
                render_info,
                ..
            } => {
                // No render_info means the original-inspection texture-only path;
                // treat it as nearest so the kernel never smooths an inspection page.
                let sampling = render_info
                    .map(|info| {
                        if info.decode_backend == DecodeBackend::Resvg {
                            return TextureSampling::Linear;
                        }
                        TextureSampling::for_target_intent(
                            self.prepared_target_intent_for_target(info.target_long_edge),
                        )
                    })
                    .unwrap_or(TextureSampling::Nearest);
                let glow_kernel = self.paint_page_image_kernel_or_plain(
                    painter,
                    &texture,
                    page_rect,
                    tint,
                    ctx.pixels_per_point(),
                    allow_kernel,
                    sampling,
                    index,
                );
                if let Some(render_info) = render_info {
                    let target_intent =
                        self.prepared_target_intent_for_target(render_info.target_long_edge);
                    let mut state = CurrentViewState::from_cpu(render_info, target_intent);
                    state.glow_kernel = glow_kernel;
                    self.record_current_view_state(state, settled);
                }
                if full_alpha {
                    self.paint_pixel_grid(
                        painter,
                        page_rect,
                        size,
                        viewport,
                        ctx.pixels_per_point(),
                    );
                }
                PagePaintOutcome::fully_drawn()
            }
            PageVisual::ReadyGpu {
                source_key,
                image_size,
                pixels,
                effects,
                wgpu_upscale_method,
                wgpu_downscale_method,
                render_info,
                ..
            } => {
                let target_size = rect_target_size(page_rect, ctx.pixels_per_point());
                let stabilizing = self.sibling_book_transition_stabilizing();
                // Plain rather than not at all: on an integrated GPU the page
                // shader takes seconds to build.
                let force_texture_fallback = stabilizing || !self.effect_shader_is_ready();
                let max_side = ctx.input(|input| input.max_texture_side);
                let fixed_2x_sr_min_scale = self.settings.fixed_2x_sr_min_scale();
                let deband = self.active_deband();
                let active_wgsl = !force_texture_fallback
                    && !page_visual::exceeds_texture_limit(image_size, max_side)
                    && gpu_visual_needs_wgsl(
                        image_size,
                        target_size,
                        effects,
                        wgpu_upscale_method,
                        wgpu_downscale_method,
                        fixed_2x_sr_min_scale,
                        deband,
                    );
                let target_intent =
                    self.prepared_target_intent_for_target(render_info.target_long_edge);
                let gpu_view_state = CurrentViewState::from_gpu(
                    render_info,
                    image_size,
                    effects,
                    target_size,
                    wgpu_upscale_method,
                    wgpu_downscale_method,
                    fixed_2x_sr_min_scale,
                    active_wgsl,
                    deband,
                    target_intent,
                    max_side,
                );
                self.record_current_view_state(gpu_view_state, settled);
                let gpu_painted = self.paint_ready_gpu_visual(
                    ctx,
                    painter,
                    GpuPaintRequest {
                        inspection: None,
                        linear_downscale: self.settings.linear_light_downscale,
                        rect: page_rect,
                        slot,
                        source_key,
                        image_size,
                        pixels,
                        effects,
                        wgpu_upscale_method,
                        wgpu_downscale_method,
                        fixed_2x_sr_min_scale_pct: self.settings.fixed_2x_sr_min_scale_pct,
                        opacity: alpha,
                        deband,
                        zoom_in_motion: self.zoom_in_motion(),
                        // Transition legs animate their geometry every frame.
                        size_in_motion: !settled
                            || self.session.view_target_settle.viewer_resized(),
                    },
                    active_wgsl,
                    force_texture_fallback,
                    tint,
                );
                let mut outcome = PagePaintOutcome::fully_drawn();
                if !gpu_painted {
                    outcome.fully_drawn = false;
                    self.paint_placeholder(
                        painter,
                        page_rect,
                        &self.i18n().text("viewer.gpu_fallback_pending"),
                        Color32::from_gray(120),
                        tint,
                    );
                } else if active_wgsl {
                    outcome.used_wgpu_callback = true;
                } else if stabilizing {
                    outcome.needs_sibling_visible_hold = true;
                }
                if gpu_painted && full_alpha {
                    self.paint_pixel_grid(
                        painter,
                        page_rect,
                        size,
                        viewport,
                        ctx.pixels_per_point(),
                    );
                }
                outcome
            }
            PageVisual::Loading { .. } => {
                self.clear_current_view_state_for(index, settled);
                self.paint_placeholder(
                    painter,
                    page_rect,
                    &self
                        .i18n()
                        .with_vars("viewer.page_loading", &[("page", (index + 1).to_string())]),
                    Color32::from_gray(120),
                    tint,
                );
                PagePaintOutcome::default()
            }
            PageVisual::Failed {
                message,
                missing_codec,
                ..
            } => {
                self.clear_current_view_state_for(index, settled);
                let visible_rect = page_rect.intersect(viewport);
                if let Some(codec) = missing_codec
                    .filter(|_| full_alpha && settled && visible_rect.width() >= 240.0 && visible_rect.height() >= 160.0)
                {
                    self.paint_missing_codec_card(ctx, painter, page_rect, visible_rect, index, codec, &message);
                } else {
                    self.paint_placeholder(
                        painter,
                        page_rect,
                        &self.i18n().with_vars(
                            "viewer.page_failed",
                            &[("page", (index + 1).to_string()), ("error", message)],
                        ),
                        Color32::from_rgb(180, 80, 80),
                        tint,
                    );
                }
                PagePaintOutcome::fully_drawn()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_missing_codec_card(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        page_rect: Rect,
        visible_rect: Rect,
        index: usize,
        codec: crate::core::formats::SystemCodec,
        message: &str,
    ) {
        let i18n = self.i18n();
        let subtle_border = Stroke::new(1.0_f32, Color32::from_rgb(76, 82, 92));
        painter.rect_filled(page_rect, 4.0, Color32::from_rgb(18, 20, 24));
        painter.rect_stroke(page_rect, 4.0, subtle_border, StrokeKind::Inside);

        if self.settings_open || self.about_open {
            return;
        }

        let card_width = (visible_rect.width() - 32.0).clamp(240.0, 460.0);
        let center = visible_rect.center();
        let mut store_to_open: Option<crate::core::formats::StoreExtension> = None;
        let mut should_retry = false;

        egui::Area::new(egui::Id::new(("missing_codec_card", index)))
            .order(egui::Order::Middle)
            .movable(false)
            .constrain_to(visible_rect)
            .pivot(Align2::CENTER_CENTER)
            .fixed_pos(center)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(ui::theme::POPOVER_FILL)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(112, 96, 66)))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(20, 18))
                    .show(ui, |ui| {
                        ui.set_width(card_width);
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 10.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(i18n.with_vars(
                                    "codec.card.title",
                                    &[("format", codec.title().to_owned())],
                                ))
                                .size(15.5)
                                .strong()
                                .color(ui::theme::TEXT_PRIMARY),
                            );
                        });
                        ui.label(
                            egui::RichText::new(message)
                                .size(13.0)
                                .color(ui::theme::TEXT_MUTED),
                        );
                        let extensions = codec.store_extensions();
                        if !extensions.is_empty() {
                            ui.label(
                                egui::RichText::new(i18n.text("codec.card.store_hint"))
                                    .size(12.0)
                                    .color(Color32::from_rgb(206, 178, 126)),
                            );
                        }
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            for ext in extensions {
                                let name = i18n.text(ext.label_key);
                                let button = egui::Button::new(
                                    egui::RichText::new(i18n.with_vars(
                                        "codec.card.open_store",
                                        &[("name", name)],
                                    ))
                                    .color(Color32::WHITE),
                                )
                                .fill(ui::theme::CONTROL_FILL_ACTIVE)
                                .stroke(Stroke::new(1.0_f32, ui::theme::SELECT_STROKE));
                                if ui.add(button).clicked() {
                                    store_to_open = Some(*ext);
                                }
                            }
                            if ui.button(i18n.text("codec.card.retry")).clicked() {
                                should_retry = true;
                            }
                        });
                    });
            });

        if let Some(ext) = store_to_open {
            self.open_store_codec_extension(ext, i18n);
        }
        if should_retry {
            self.retry_missing_codec_page(ctx, index, i18n);
        }
    }

    pub(in crate::app) fn open_store_codec_extension(
        &mut self,
        ext: crate::core::formats::StoreExtension,
        i18n: crate::core::i18n::I18n,
    ) {
        let name = i18n.text(ext.label_key);
        #[cfg(target_os = "windows")]
        match super::platform::open_windows_store_product(ext.product_id) {
            Ok(()) => self.notify(i18n.with_vars("status.codec.store_opened", &[("name", name)])),
            Err(error) => self.notify(i18n.with_vars(
                "status.codec.store_open_failed",
                &[("error", error)],
            )),
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (ext, name, i18n);
        }
    }

    fn retry_missing_codec_page(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        i18n: crate::core::i18n::I18n,
    ) {
        if let Some(page_id) = self
            .page_key_at(index, self.session.target_long_edge)
            .map(|key| key.page_id)
        {
            self.session
                .page_errors
                .retain(|key, _| key.page_id != page_id);
        } else {
            self.session.page_errors.clear();
        }
        self.refresh_system_codecs_async(ctx);
        if self.session.source.is_some() {
            self.worker.set_page(
                self.worker_center_page(),
                self.session.last_nav_direction,
                self.session.target_long_edge,
                self.visible_page_count(),
                self.worker_options(),
            );
            self.request_original_texture_only_decode_if_needed();
        }
        self.notify(i18n.with_vars(
            "status.codec.retrying",
            &[("page", (index + 1).to_string())],
        ));
        ctx.request_repaint();
    }

    fn mark_current_book_visual_painted_after_spread(
        &mut self,
        ctx: &egui::Context,
        uses_wgpu_paint_callback: bool,
        needs_sibling_visible_hold: bool,
    ) {
        if !self.sibling_book_visual_pending {
            return;
        }
        if !uses_wgpu_paint_callback {
            if needs_sibling_visible_hold {
                self.mark_current_book_visual_painted_with_hold(WGPU_SIBLING_VISIBLE_HOLD);
            } else {
                self.mark_current_book_visual_painted();
            }
            return;
        }

        let wait_key = (self.gpu_paint_book_key(), self.session.current_page);
        if self.sibling_book_wgpu_present_wait == Some(wait_key) {
            // A clean single-turn WGPU present is already final quality: clear
            // the pending gate without entering a Bilinear fallback hold.
            self.mark_current_book_visual_painted();
            return;
        }

        self.sibling_book_wgpu_present_wait = Some(wait_key);
        ctx.request_repaint_after(WGPU_PRESENT_CONFIRM_REPAINT_DELAY);
    }

    /// Record what this frame actually drew for the current page (the top bar's
    /// scaler chip reads it). Only the settled paint may write it: a page-turn
    /// animates the incoming page's geometry (BookFlip2d squeezes x to 0.92) and
    /// the scale plan resolves from that geometry, so a page needing only a little
    /// over the fixed-2x minimum scale substitutes for those frames and the chip
    /// flickers away from the model and back. The settled state simply stays until
    /// the transition drops (it always does, past `TRANSITION_MS` in
    /// `show_viewer`).
    ///
    /// `settled` has to be passed in rather than read from `self.transition`:
    /// `show_viewer` takes the transition out by value for the duration of the
    /// paint, so the field is always `None` here — the frames this guard exists
    /// for are exactly the ones where reading it would say "no transition".
    fn record_current_view_state(&mut self, state: CurrentViewState, settled: bool) {
        if !settled {
            return;
        }
        if state.page_index == self.session.current_page {
            self.session.current_view_state = Some(state);
        }
    }

    fn clear_current_view_state_for(&mut self, index: usize, settled: bool) {
        // Held across a transition for the same reason as `record_current_view_state`;
        // a page that stays unpaintable clears on the first settled frame.
        if !settled {
            return;
        }
        if index == self.session.current_page {
            self.session.current_view_state = None;
        }
    }
}

/// What the file name overlay says: the page's name inside the book, without
/// the path to the book. A page in an archive or a plugin's book is no file of
/// its own, so the book's title goes before it.
fn filename_overlay_text(source: &dyn BookSource, page: usize) -> String {
    match source.page_display_name(page) {
        Some(name) if source.page_file_path(page).is_some() => name.into_owned(),
        Some(name) => format!("{} | {name}", source.title()),
        None => source.title().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{filename_overlay_text, PageTransitionStyle, ViewMode};
    use crate::app::test_app::{dummy_page, strip_test_app, temp_test_dir, viewer_pass};
    use crate::core::source::{BookSource, SourceError};
    use crate::core::worker::NavigationDirection;
    use egui::Vec2;
    use std::path::{Path, PathBuf};

    struct OnePageBook {
        path: &'static str,
        page_file: Option<&'static str>,
    }

    impl BookSource for OnePageBook {
        fn title(&self) -> &str {
            "Book One"
        }

        fn source_path(&self) -> &Path {
            Path::new(self.path)
        }

        fn book_id(&self) -> &str {
            "one"
        }

        fn page_count(&self) -> usize {
            1
        }

        fn page_name(&self, index: usize) -> Option<&str> {
            (index == 0).then_some("012.jpg")
        }

        fn page_file_path(&self, _index: usize) -> Option<PathBuf> {
            self.page_file.map(PathBuf::from)
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn the_overlay_names_the_file_and_not_the_way_to_it() {
        let folder = OnePageBook {
            path: "D:/comics/a long series name/Book One",
            page_file: Some("D:/comics/a long series name/Book One/012.jpg"),
        };
        assert_eq!(filename_overlay_text(&folder, 0), "012.jpg");
        let archive = OnePageBook {
            path: "D:/comics/a long series name/Book One.cbz",
            page_file: None,
        };
        assert_eq!(filename_overlay_text(&archive, 0), "Book One | 012.jpg");
        assert_eq!(filename_overlay_text(&archive, 5), "Book One");
    }

    /// The textures live in the renderer and not in the session.
    #[test]
    fn a_closed_book_has_its_textures_freed_with_the_next_frame() {
        let dir = temp_test_dir("gpu-book-cleanup");
        let (mut app, ctx, _) = strip_test_app(&dir, "cleanup-book", 2, false);
        app.view_mode = ViewMode::Single;
        viewer_pass(&mut app, &ctx, vec![], 1.0, false);
        assert!(!app.pending_gpu_book_cleanup);
        app.close_book("closed");
        assert!(app.pending_gpu_book_cleanup);
        // Also with no book open.
        viewer_pass(&mut app, &ctx, vec![], 1.1, false);
        assert!(!app.pending_gpu_book_cleanup);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The turn moves the new page to the middle, not the old one.
    #[test]
    fn a_dragged_page_leaves_from_where_it_is() {
        let dir = temp_test_dir("transition-pan");
        let (mut app, _ctx, _) = strip_test_app(&dir, "pan-book", 2, false);
        app.view_mode = ViewMode::Single;
        app.settings
            .set_page_transition_style(PageTransitionStyle::Fade);
        let target = app.session.target_long_edge;
        let next = app.page_key_at(1, target).unwrap();
        app.session.decoded_pages.put(next, dummy_page(target));
        let dragged = Vec2::new(40.0, -30.0);
        app.session.pan = dragged;
        app.jump_to_page(1, NavigationDirection::Forward);
        assert_eq!(app.session.current_page, 1);
        assert_eq!(app.session.pan, Vec2::ZERO);
        let transition = app.session.transition.as_ref().expect("a transition");
        assert_eq!(transition.from_pan, dragged);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
