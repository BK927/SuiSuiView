use super::super::{gpu_paint::GpuPaintSourceKey, KernelChoice, PageCacheKey};
use crate::core::deband::ResolvedDeband;
use crate::core::effects::ViewEffects;
use crate::core::gpu_effect::output_size_for_effects;
use crate::core::i18n::I18n;
use crate::core::state::{
    CpuScaleFilter, PageTransitionStyle, ReadingDirection, WgpuDownscaleMethod, WgpuScaleDirection,
    WgpuScalePlan, WgpuUpscaleMethod,
};
use crate::core::worker::{DecodeBackend, PagePixels, PreparedPage, PreparedTargetIntent};
use egui::{TextureHandle, Vec2};
use std::time::Instant;

const SMART_WIDE_ASPECT: f32 = 1.20;
const SMART_TALL_ASPECT: f32 = 2.40;
const SMART_HEIGHT_MISMATCH: f32 = 0.25;
const SMART_ASPECT_MISMATCH: f32 = 0.30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum ViewMode {
    Single,
    DoubleLeftToRight,
    DoubleRightToLeft,
    SmartDoubleLeftToRight,
    SmartDoubleRightToLeft,
    VerticalStrip,
}

impl ViewMode {
    pub(in crate::app) fn step(self) -> usize {
        match self {
            Self::Single | Self::VerticalStrip => 1,
            Self::DoubleLeftToRight
            | Self::DoubleRightToLeft
            | Self::SmartDoubleLeftToRight
            | Self::SmartDoubleRightToLeft => 2,
        }
    }

    pub(in crate::app) fn is_smart(self) -> bool {
        matches!(
            self,
            Self::SmartDoubleLeftToRight | Self::SmartDoubleRightToLeft
        )
    }

    pub(in crate::app) fn reading_direction(self) -> Option<ReadingDirection> {
        match self {
            Self::Single | Self::VerticalStrip => None,
            Self::DoubleLeftToRight | Self::SmartDoubleLeftToRight => {
                Some(ReadingDirection::LeftToRight)
            }
            Self::DoubleRightToLeft | Self::SmartDoubleRightToLeft => {
                Some(ReadingDirection::RightToLeft)
            }
        }
    }

    pub(in crate::app) fn is_right_to_left(self, fallback: ReadingDirection) -> bool {
        self.reading_direction().unwrap_or(fallback) == ReadingDirection::RightToLeft
    }

    pub(in crate::app) fn with_reading_direction(self, direction: ReadingDirection) -> Self {
        match self {
            Self::Single => Self::Single,
            Self::VerticalStrip => Self::VerticalStrip,
            Self::DoubleLeftToRight | Self::DoubleRightToLeft => match direction {
                ReadingDirection::LeftToRight => Self::DoubleLeftToRight,
                ReadingDirection::RightToLeft => Self::DoubleRightToLeft,
            },
            Self::SmartDoubleLeftToRight | Self::SmartDoubleRightToLeft => match direction {
                ReadingDirection::LeftToRight => Self::SmartDoubleLeftToRight,
                ReadingDirection::RightToLeft => Self::SmartDoubleRightToLeft,
            },
        }
    }

    /// Stable, opaque token persisted in a book record so the view mode survives
    /// restarts. Core carries this as a plain string; only this layer knows the
    /// mapping. Keep in sync with [`ViewMode::from_token`].
    pub(in crate::app) fn token(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::DoubleLeftToRight => "double_ltr",
            Self::DoubleRightToLeft => "double_rtl",
            Self::SmartDoubleLeftToRight => "smart_ltr",
            Self::SmartDoubleRightToLeft => "smart_rtl",
            Self::VerticalStrip => "vertical_strip",
        }
    }

    /// Parse a persisted [`ViewMode::token`]. Unknown/legacy tokens yield `None`
    /// so the caller falls back to session behavior.
    pub(in crate::app) fn from_token(token: &str) -> Option<Self> {
        Some(match token {
            "single" => Self::Single,
            "double_ltr" => Self::DoubleLeftToRight,
            "double_rtl" => Self::DoubleRightToLeft,
            "smart_ltr" => Self::SmartDoubleLeftToRight,
            "smart_rtl" => Self::SmartDoubleRightToLeft,
            "vertical_strip" => Self::VerticalStrip,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct PageMetrics {
    pub(in crate::app) width: f32,
    pub(in crate::app) height: f32,
}

impl PageMetrics {
    pub(in crate::app) fn from_page(page: &PreparedPage) -> Self {
        Self {
            width: page.original_width.max(1) as f32,
            height: page.original_height.max(1) as f32,
        }
    }

    pub(in crate::app) fn aspect(self) -> f32 {
        self.width / self.height
    }

    pub(in crate::app) fn is_standalone(self) -> bool {
        self.aspect() >= SMART_WIDE_ASPECT || self.height / self.width >= SMART_TALL_ASPECT
    }

    pub(in crate::app) fn can_pair_with(self, other: Self) -> bool {
        if self.is_standalone() || other.is_standalone() {
            return false;
        }
        relative_difference(self.height, other.height) <= SMART_HEIGHT_MISMATCH
            && relative_difference(self.aspect(), other.aspect()) <= SMART_ASPECT_MISMATCH
    }
}

pub(in crate::app) fn spread_natural_size(sizes: impl IntoIterator<Item = Vec2>) -> Vec2 {
    let mut natural = Vec2::new(0.0, 1.0);
    for (index, size) in sizes.into_iter().enumerate() {
        if index > 0 {
            natural.x += super::SPREAD_GAP_POINTS;
        }
        natural.x += size.x;
        natural.y = natural.y.max(size.y);
    }
    natural
}

pub(in crate::app) fn ordered_spread_indices(
    mut indices: Vec<usize>,
    mode: ViewMode,
    fallback: ReadingDirection,
) -> Vec<usize> {
    if mode.is_right_to_left(fallback) {
        indices.reverse();
    }
    indices
}

pub(in crate::app) fn double_spread_indices(page: usize, page_count: usize) -> Vec<usize> {
    if page_count == 0 {
        return Vec::new();
    }
    let page = page.min(page_count - 1);
    let mut indices = vec![page];
    if let Some(next) = page.checked_add(1).filter(|next| *next < page_count) {
        indices.push(next);
    }
    indices
}

/// Left page of the spread `page` belongs to, for a pairing grid shifted by
/// `phase` (0 or 1).
///
/// Smart mode pairs from a fixed grid so a spread stays the same two pages
/// however you arrive at it. `phase` is which index the grid starts on: 0 pairs
/// (0,1), (2,3)…; 1 leaves page 0 alone and pairs (1,2), (3,4)…, which is what a
/// book with a single cover page needs. Without it the grid is welded to even
/// indices and a cover-shifted book can never be re-phased — the reason
/// `ForceMovePages` looked like a no-op.
pub(in crate::app) fn smart_spread_anchor(page: usize, phase: u8) -> usize {
    let phase = usize::from(phase.min(1));
    if page < phase {
        return page;
    }
    phase + (page - phase) / 2 * 2
}

pub(in crate::app) fn smart_spread_indices_for_metrics(
    page: usize,
    page_count: usize,
    phase: u8,
    metrics_at: impl Fn(usize) -> Option<PageMetrics>,
) -> Vec<usize> {
    if page_count == 0 {
        return Vec::new();
    }
    let page = page.min(page_count - 1);
    // Pages ahead of the grid's start are the lone cover the phase exists for;
    // they must not pair forward or phase 1 would just be phase 0 again.
    if page < usize::from(phase.min(1)) {
        return vec![page];
    }
    let anchor = smart_spread_anchor(page, phase);
    let Some(next) = anchor.checked_add(1).filter(|next| *next < page_count) else {
        return vec![page];
    };
    let Some(anchor_metrics) = metrics_at(anchor) else {
        return vec![page];
    };
    let Some(next_metrics) = metrics_at(next) else {
        return vec![page];
    };
    if anchor_metrics.can_pair_with(next_metrics) {
        vec![anchor, next]
    } else {
        vec![page]
    }
}

pub(in crate::app) fn relative_difference(left: f32, right: f32) -> f32 {
    let base = left.max(right).max(1.0);
    (left - right).abs() / base
}

pub(in crate::app) fn worker_center_page_for_mode(
    current_page: usize,
    mode: ViewMode,
    phase: u8,
) -> usize {
    if mode.is_smart() {
        // Must use the same grid as `smart_spread_indices_for_metrics`, or the
        // worker centres its prefetch on a page the viewer is not showing.
        smart_spread_anchor(current_page, phase)
    } else {
        current_page
    }
}

pub(in crate::app) struct Transition {
    pub(in crate::app) from_indices: Vec<usize>,
    /// Where the reader had dragged the outgoing pages.
    pub(in crate::app) from_pan: Vec2,
    pub(in crate::app) target_long_edge: u32,
    pub(in crate::app) started_at: Instant,
    pub(in crate::app) screen_sign: f32,
    pub(in crate::app) style: PageTransitionStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum PrepareScaleState {
    Native,
    CpuUpscale(CpuScaleFilter),
    CpuDownscale(CpuScaleFilter),
    FastSampledScaledDownscale(DecodeBackend),
}

impl PrepareScaleState {
    pub(in crate::app) fn label_i18n(self, i18n: I18n) -> String {
        let (key, method) = match self {
            Self::Native => return i18n.text("label.scale.prepare.native"),
            Self::CpuUpscale(filter) => ("label.scale.prepare.cpu_upscale", filter.label()),
            Self::CpuDownscale(filter) => ("label.scale.prepare.cpu_downscale", filter.label()),
            Self::FastSampledScaledDownscale(backend) => {
                ("label.scale.prepare.fast", backend.label())
            }
        };
        i18n.with_vars(key, &[("method", method.to_owned())])
    }

    fn from_page(key: PageCacheKey, page: &PreparedPage) -> Self {
        // Drawn at this size, not scaled to it.
        if page.decode_backend == DecodeBackend::Resvg {
            return Self::Native;
        }
        if page.display_width > page.original_width || page.display_height > page.original_height {
            Self::CpuUpscale(key.decode.cpu_upscale_filter)
        } else if page.display_width < page.original_width
            || page.display_height < page.original_height
        {
            if page.decode_backend.is_sampled_or_scaled_prepare() {
                Self::FastSampledScaledDownscale(page.decode_backend)
            } else {
                Self::CpuDownscale(key.decode.cpu_downscale_filter)
            }
        } else {
            Self::Native
        }
    }
}

// `substituted_below` holds an f32 threshold, so this state cannot derive `Eq`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) enum WgpuScaleState {
    Inactive,
    Native,
    Mixed,
    Upscale {
        method: WgpuUpscaleMethod,
        /// `Some(threshold)` when the fixed-2x model was swapped for FSR because the
        /// needed scale fell below `threshold`; the shown method is then FSR.
        substituted_below: Option<f32>,
    },
    /// The plan picked the real-time SR model `method`, but its 2x output would
    /// exceed the GPU texture limit, so the page is drawn with basic (bilinear)
    /// interpolation instead.
    SrExceedsTextureLimit {
        method: WgpuUpscaleMethod,
    },
    Downscale(WgpuDownscaleMethod),
    /// The CPU enlarged the page past the size it is shown at (fit page prepares
    /// to the longer side of the window) and the GPU brings it back. On balance
    /// the page is enlarged, so this must not read as a reduction.
    FitsCpuEnlargement(WgpuDownscaleMethod),
}

impl WgpuScaleState {
    pub(in crate::app) fn label_i18n(self, i18n: I18n) -> String {
        let (key, method) = match self {
            Self::Inactive => return i18n.text("label.scale.display.inactive"),
            Self::Native => return i18n.text("label.scale.display.native"),
            Self::Mixed => return i18n.text("label.scale.display.mixed"),
            Self::Upscale { method, .. } => ("label.scale.display.upscale", method.label()),
            Self::SrExceedsTextureLimit { method } => {
                ("label.scale.display.sr_texture_limit", method.label())
            }
            Self::Downscale(method) => ("label.scale.display.downscale", method.label()),
            Self::FitsCpuEnlargement(method) => ("label.scale.display.fits_cpu", method.label()),
        };
        i18n.with_vars(key, &[("method", method.to_owned())])
    }

    fn from_plan(active: bool, plan: WgpuScalePlan, fixed_2x_sr_min_scale: f32) -> Self {
        if !active {
            return Self::Inactive;
        }
        match plan.direction {
            WgpuScaleDirection::Upscale => {
                if plan.effective_upscale_method == WgpuUpscaleMethod::None {
                    Self::Native
                } else {
                    Self::Upscale {
                        method: plan.effective_upscale_method,
                        substituted_below: plan
                            .upscale_substituted
                            .then_some(fixed_2x_sr_min_scale),
                    }
                }
            }
            WgpuScaleDirection::Downscale => Self::Downscale(plan.effective_downscale_method),
            WgpuScaleDirection::Mixed => Self::Mixed,
            WgpuScaleDirection::Native => Self::Native,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct PageRenderInfo {
    pub(in crate::app) page_index: usize,
    pub(in crate::app) target_long_edge: u32,
    pub(in crate::app) decode_backend: DecodeBackend,
    pub(in crate::app) prepare_scale: PrepareScaleState,
    pub(in crate::app) original_long_edge: usize,
}

impl PageRenderInfo {
    pub(in crate::app) fn from_page(
        page_index: usize,
        key: PageCacheKey,
        page: &PreparedPage,
    ) -> Self {
        Self {
            page_index,
            target_long_edge: key.target_long_edge,
            decode_backend: page.decode_backend,
            prepare_scale: PrepareScaleState::from_page(key, page),
            original_long_edge: page.original_width.max(page.original_height),
        }
    }
}

// Holds a `WgpuScaleState`, whose `substituted_below: Option<f32>` blocks `Eq`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct CurrentViewState {
    pub(in crate::app) page_index: usize,
    pub(in crate::app) decode_backend: DecodeBackend,
    pub(in crate::app) prepare_scale: PrepareScaleState,
    pub(in crate::app) wgpu_scale: WgpuScaleState,
    /// The Glow kernel that drew this page at draw time, or `None` when the page
    /// was drawn by the plain sampler / a non-Glow backend. Set after paint so the
    /// top-bar chip can name the draw-time enlargement on native-prepared pages.
    pub(in crate::app) glow_kernel: Option<KernelChoice>,
    /// Debanding strength active for this page (WGPU display path only); `Off`
    /// for CPU/Glow pages and inspection views. Surfaced in the scaler tooltip.
    pub(in crate::app) deband: ResolvedDeband,
    pub(in crate::app) target_intent: PreparedTargetIntent,
}

impl CurrentViewState {
    pub(in crate::app) fn from_cpu(
        render: PageRenderInfo,
        target_intent: PreparedTargetIntent,
    ) -> Self {
        Self {
            page_index: render.page_index,
            decode_backend: render.decode_backend,
            prepare_scale: render.prepare_scale,
            wgpu_scale: WgpuScaleState::Inactive,
            glow_kernel: None,
            deband: ResolvedDeband::Off,
            target_intent,
        }
    }

    // established call surface; a params struct would be pure boilerplate
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn from_gpu(
        render: PageRenderInfo,
        image_size: [usize; 2],
        effects: ViewEffects,
        target_size: [u32; 2],
        wgpu_upscale_method: WgpuUpscaleMethod,
        wgpu_downscale_method: WgpuDownscaleMethod,
        fixed_2x_sr_min_scale: f32,
        active: bool,
        deband: ResolvedDeband,
        target_intent: PreparedTargetIntent,
        max_texture_side: usize,
    ) -> Self {
        let output_size = output_size_for_effects(image_size, effects);
        let scale_plan = WgpuScalePlan::resolve(
            output_size,
            target_size,
            wgpu_upscale_method,
            wgpu_downscale_method,
            fixed_2x_sr_min_scale,
        );
        let mut wgpu_scale = WgpuScaleState::from_plan(active, scale_plan, fixed_2x_sr_min_scale);
        // Report what the paint path draws, not what the plan asked for: an SR
        // output over the texture limit is skipped (`resolve_draw_state`).
        if let WgpuScaleState::Upscale { method, .. } = wgpu_scale {
            if max_texture_side > 0
                && crate::app::gpu_paint::realtime_sr_exceeds_texture_limit(
                    method,
                    image_size,
                    max_texture_side,
                )
            {
                wgpu_scale = WgpuScaleState::SrExceedsTextureLimit { method };
            }
        }
        if let WgpuScaleState::Downscale(method) = wgpu_scale {
            let shown_long_edge = target_size[0].max(target_size[1]) as usize;
            if matches!(render.prepare_scale, PrepareScaleState::CpuUpscale(_))
                && shown_long_edge > render.original_long_edge
            {
                wgpu_scale = WgpuScaleState::FitsCpuEnlargement(method);
            }
        }
        Self {
            page_index: render.page_index,
            decode_backend: render.decode_backend,
            prepare_scale: render.prepare_scale,
            wgpu_scale,
            glow_kernel: None,
            deband,
            target_intent,
        }
    }
}

pub(in crate::app) enum PageVisual {
    Ready {
        texture: TextureHandle,
        size: Vec2,
        render_info: Option<PageRenderInfo>,
    },
    ReadyGpu {
        source_key: GpuPaintSourceKey,
        image_size: [usize; 2],
        pixels: PagePixels,
        size: Vec2,
        effects: ViewEffects,
        wgpu_upscale_method: WgpuUpscaleMethod,
        wgpu_downscale_method: WgpuDownscaleMethod,
        render_info: PageRenderInfo,
    },
    Loading {
        size: Option<Vec2>,
    },
    Failed {
        size: Option<Vec2>,
        message: String,
        missing_codec: Option<crate::core::formats::SystemCodec>,
    },
}

impl PageVisual {
    /// The page itself, not a placeholder of a guessed size.
    pub(in crate::app) fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. } | Self::ReadyGpu { .. })
    }
}

pub(in crate::app) fn page_visual_size(visual: &PageVisual) -> Vec2 {
    match visual {
        PageVisual::Ready { size, .. } => *size,
        PageVisual::ReadyGpu { size, .. } => *size,
        PageVisual::Loading { size, .. } | PageVisual::Failed { size, .. } => {
            size.unwrap_or(Vec2::new(900.0, 1300.0))
        }
    }
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod geometry_tests;

#[cfg(test)]
mod tests {
    use super::{
        double_spread_indices, ordered_spread_indices, relative_difference, smart_spread_anchor,
        smart_spread_indices_for_metrics, worker_center_page_for_mode, PageMetrics, ViewMode,
    };
    use crate::core::state::ReadingDirection;
    use std::collections::HashMap;

    fn uniform_metrics(_index: usize) -> Option<PageMetrics> {
        Some(PageMetrics {
            width: 900.0,
            height: 1400.0,
        })
    }

    #[test]
    fn smart_spread_pairs_even_pages_without_cover_assumption() {
        let metrics: HashMap<usize, PageMetrics> = [
            (0, page_metrics(900.0, 1400.0)),
            (1, page_metrics(910.0, 1410.0)),
            (2, page_metrics(900.0, 1400.0)),
            (3, page_metrics(890.0, 1390.0)),
        ]
        .into_iter()
        .collect();
        let at = |index: usize| metrics.get(&index).copied();

        assert_eq!(smart_spread_indices_for_metrics(0, 4, 0, at), vec![0, 1]);
        assert_eq!(smart_spread_indices_for_metrics(1, 4, 0, at), vec![0, 1]);
        assert_eq!(smart_spread_indices_for_metrics(2, 4, 0, at), vec![2, 3]);
    }

    #[test]
    fn smart_spread_solos_wide_tall_and_mismatched_pages() {
        let metrics: HashMap<usize, PageMetrics> = [
            (0, page_metrics(1600.0, 1000.0)),
            (1, page_metrics(900.0, 1400.0)),
            (2, page_metrics(500.0, 1300.0)),
            (3, page_metrics(900.0, 1400.0)),
            (4, page_metrics(900.0, 1400.0)),
            (5, page_metrics(900.0, 1900.0)),
        ]
        .into_iter()
        .collect();
        let at = |index: usize| metrics.get(&index).copied();

        assert_eq!(smart_spread_indices_for_metrics(0, 6, 0, at), vec![0]);
        assert_eq!(smart_spread_indices_for_metrics(1, 6, 0, at), vec![1]);
        assert_eq!(smart_spread_indices_for_metrics(2, 6, 0, at), vec![2]);
        assert_eq!(smart_spread_indices_for_metrics(3, 6, 0, at), vec![3]);
        assert_eq!(smart_spread_indices_for_metrics(4, 6, 0, at), vec![4]);
        assert_eq!(smart_spread_indices_for_metrics(5, 6, 0, at), vec![5]);
    }

    #[test]
    fn smart_spread_falls_back_to_current_page_until_metrics_arrive() {
        let metrics: HashMap<usize, PageMetrics> =
            [(0, page_metrics(900.0, 1400.0))].into_iter().collect();
        let at = |index: usize| metrics.get(&index).copied();

        assert_eq!(smart_spread_indices_for_metrics(0, 2, 0, at), vec![0]);
        assert_eq!(smart_spread_indices_for_metrics(1, 2, 0, at), vec![1]);
    }

    #[test]
    fn smart_spread_direction_changes_display_order_only() {
        let indices = vec![0, 1];

        assert_eq!(
            ordered_spread_indices(
                indices.clone(),
                ViewMode::SmartDoubleLeftToRight,
                ReadingDirection::RightToLeft,
            ),
            vec![0, 1]
        );
        assert_eq!(
            ordered_spread_indices(
                indices,
                ViewMode::SmartDoubleRightToLeft,
                ReadingDirection::LeftToRight,
            ),
            vec![1, 0]
        );
    }

    #[test]
    fn smart_spread_worker_request_starts_from_pair_anchor() {
        assert_eq!(
            worker_center_page_for_mode(3, ViewMode::SmartDoubleLeftToRight, 0),
            2
        );
        assert_eq!(
            worker_center_page_for_mode(3, ViewMode::DoubleLeftToRight, 0),
            3
        );
        assert_eq!(
            worker_center_page_for_mode(0, ViewMode::SmartDoubleRightToLeft, 0),
            0
        );
    }

    fn page_metrics(width: f32, height: f32) -> PageMetrics {
        PageMetrics { width, height }
    }

    #[test]
    fn relative_difference_handles_zero_and_ratio_cases() {
        assert_eq!(relative_difference(10.0, 10.0), 0.0);
        assert_eq!(relative_difference(10.0, 5.0), 0.5);
        assert_eq!(relative_difference(0.0, 0.0), 0.0);
    }

    #[test]
    fn double_spread_indices_uses_current_page_then_next() {
        assert_eq!(double_spread_indices(0, 4), vec![0, 1]);
        assert_eq!(double_spread_indices(2, 4), vec![2, 3]);
        assert_eq!(double_spread_indices(3, 4), vec![3]);
        assert!(double_spread_indices(0, 0).is_empty());
    }

    #[test]
    fn smart_spread_phase_one_leaves_the_cover_alone_and_shifts_every_pair() {
        // Phase 1 is the single-cover book: page 0 stands alone, then pairs.
        assert_eq!(
            smart_spread_indices_for_metrics(0, 6, 1, uniform_metrics),
            vec![0]
        );
        assert_eq!(
            smart_spread_indices_for_metrics(1, 6, 1, uniform_metrics),
            vec![1, 2]
        );
        assert_eq!(
            smart_spread_indices_for_metrics(2, 6, 1, uniform_metrics),
            vec![1, 2]
        );
        assert_eq!(
            smart_spread_indices_for_metrics(3, 6, 1, uniform_metrics),
            vec![3, 4]
        );
        // Phase 0 is the legacy grid, unchanged.
        assert_eq!(
            smart_spread_indices_for_metrics(0, 6, 0, uniform_metrics),
            vec![0, 1]
        );
        assert_eq!(
            smart_spread_indices_for_metrics(2, 6, 0, uniform_metrics),
            vec![2, 3]
        );
    }

    #[test]
    fn smart_spread_anchor_matches_the_worker_centre_for_both_phases() {
        // The viewer's spread and the worker's prefetch centre must agree, or the
        // worker warms pages the reader is not looking at.
        for phase in [0u8, 1] {
            for page in 0..8usize {
                assert_eq!(
                    smart_spread_anchor(page, phase),
                    worker_center_page_for_mode(page, ViewMode::SmartDoubleLeftToRight, phase),
                    "phase {phase}, page {page}"
                );
            }
        }
        assert_eq!(smart_spread_anchor(0, 1), 0);
        assert_eq!(smart_spread_anchor(1, 1), 1);
        assert_eq!(smart_spread_anchor(2, 1), 1);
        assert_eq!(smart_spread_anchor(4, 1), 3);
    }

    #[test]
    fn vertical_strip_is_a_direction_free_single_step_mode() {
        assert_eq!(ViewMode::VerticalStrip.step(), 1);
        assert!(!ViewMode::VerticalStrip.is_smart());
        assert_eq!(ViewMode::VerticalStrip.reading_direction(), None);
        // Direction-free: applying either reading direction leaves the mode unchanged.
        assert_eq!(
            ViewMode::VerticalStrip.with_reading_direction(ReadingDirection::LeftToRight),
            ViewMode::VerticalStrip
        );
        assert_eq!(
            ViewMode::VerticalStrip.with_reading_direction(ReadingDirection::RightToLeft),
            ViewMode::VerticalStrip
        );
    }

    #[test]
    fn view_mode_tokens_round_trip_for_every_variant() {
        for mode in [
            ViewMode::Single,
            ViewMode::DoubleLeftToRight,
            ViewMode::DoubleRightToLeft,
            ViewMode::SmartDoubleLeftToRight,
            ViewMode::SmartDoubleRightToLeft,
            ViewMode::VerticalStrip,
        ] {
            assert_eq!(ViewMode::from_token(mode.token()), Some(mode));
        }
    }

    #[test]
    fn view_state_reports_sr_skipped_above_the_texture_limit() {
        use super::{CurrentViewState, PageRenderInfo, PrepareScaleState, WgpuScaleState};
        use crate::core::deband::ResolvedDeband;
        use crate::core::effects::ViewEffects;
        use crate::core::state::{WgpuDownscaleMethod, WgpuUpscaleMethod};
        use crate::core::worker::{DecodeBackend, PreparedTargetIntent};

        // A tall strip page shown at 2x: CuNNy's 2x output (1600x18000) exceeds a
        // 16384 texture limit, so the page is drawn bilinear, not with CuNNy.
        let state = |max_texture_side| {
            CurrentViewState::from_gpu(
                PageRenderInfo {
                    page_index: 0,
                    target_long_edge: 9000,
                    decode_backend: DecodeBackend::ImageCrate,
                    prepare_scale: PrepareScaleState::Native,
                    original_long_edge: 9000,
                },
                [800, 9000],
                ViewEffects::default(),
                [1600, 18000],
                WgpuUpscaleMethod::Cunny4x12Soft,
                WgpuDownscaleMethod::PyramidLanczos3,
                1.1,
                true,
                ResolvedDeband::Off,
                PreparedTargetIntent::NormalNavigation,
                max_texture_side,
            )
            .wgpu_scale
        };
        assert_eq!(
            state(16384),
            WgpuScaleState::SrExceedsTextureLimit {
                method: WgpuUpscaleMethod::Cunny4x12Soft
            }
        );
        assert!(matches!(
            state(32768),
            WgpuScaleState::Upscale {
                method: WgpuUpscaleMethod::Cunny4x12Soft,
                ..
            }
        ));
    }

    #[test]
    fn a_page_the_cpu_enlarged_too_far_is_not_reported_as_reduced() {
        use super::{CurrentViewState, PageRenderInfo, PrepareScaleState, WgpuScaleState};
        use crate::core::deband::ResolvedDeband;
        use crate::core::effects::ViewEffects;
        use crate::core::state::{CpuScaleFilter, WgpuDownscaleMethod, WgpuUpscaleMethod};
        use crate::core::worker::{DecodeBackend, PreparedTargetIntent};

        // Fit page in a 2560x1380 window: the CPU prepares a 707x1000 page to
        // 2560 high, and the GPU draws it at 1380.
        let shown_at = |target_size| {
            CurrentViewState::from_gpu(
                PageRenderInfo {
                    page_index: 0,
                    target_long_edge: 2560,
                    decode_backend: DecodeBackend::ImageCrate,
                    prepare_scale: PrepareScaleState::CpuUpscale(CpuScaleFilter::CatmullRom),
                    original_long_edge: 1000,
                },
                [1810, 2560],
                ViewEffects::default(),
                target_size,
                WgpuUpscaleMethod::None,
                WgpuDownscaleMethod::PyramidLanczos3,
                1.1,
                true,
                ResolvedDeband::Off,
                PreparedTargetIntent::NormalNavigation,
                16384,
            )
            .wgpu_scale
        };
        assert!(matches!(
            shown_at([976, 1380]),
            WgpuScaleState::FitsCpuEnlargement(_)
        ));
        // Smaller than the original on screen: that is a reduction.
        assert!(matches!(shown_at([636, 900]), WgpuScaleState::Downscale(_)));
    }

    #[test]
    fn unknown_view_mode_token_is_none() {
        assert_eq!(ViewMode::from_token("webtoon"), None);
        assert_eq!(ViewMode::from_token(""), None);
    }
}
