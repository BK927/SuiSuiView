//! Anchor-based virtualized vertical strip: pure layout/scroll math plus the
//! background page-dimension prescan worker.
//!
//! The layout/scroll math below is the pure foundation for the webtoon
//! continuous-vertical-scroll `ViewMode`; the app-side methods that drive it
//! (paint, pointer, scroll, jump) live in `view.rs`, and the header prescan
//! worker in `scan.rs` feeds the `strip_dim_hints` fallback.

mod panels;
mod scan;
mod view;
pub(in crate::app) use scan::StripDimScanWorker;

use crate::core::source::PageId;
use crate::core::state::FitMode;
use crate::core::worker::NavigationDirection;
use egui::{Rect, Vec2};
use std::time::{Duration, Instant};

/// Manual-zoom span mirrored from the paged path (`navigation.rs`) so a Manual
/// column in the strip and a Manual zoom in a paged view share the same bounds.
const MIN_MANUAL_ZOOM: f32 = 0.1;
const MAX_MANUAL_ZOOM: f32 = 16.0;
/// A column narrower than this is unreadable; the upper clamp (16x the viewport
/// width) keeps a pathological median from producing an absurd column.
const MIN_COLUMN_WIDTH_POINTS: f32 = 64.0;

/// Where a virtualized strip is scrolled to: the topmost visible page plus how
/// far the viewport top has slid past that page's top.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct StripAnchor {
    pub page_id: PageId,
    /// Fraction of the anchor page's display height scrolled above the viewport
    /// top, in `[0, 1)`. Kept in range by [`scroll_by`]'s renormalization.
    pub offset_frac: f32,
}

/// One laid-out page: its index in the current source snapshot and the screen
/// rect it occupies (the centered column's width, height scaled to that width).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct StripPlacement {
    pub index: usize,
    pub rect: Rect,
}

/// Known page pixel dimensions, by provenance. `page_metrics` (post-EXIF,
/// authoritative) yields `Exact`; the header prescan yields `Hint`; anything not
/// yet measured is `Unknown` and falls back to the running median.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum StripPageDims {
    Exact([u32; 2]),
    Hint([u32; 2]),
    Unknown,
}

/// Fit-width display height for a page: `viewport_width * h / w`. `Unknown` (or a
/// degenerate zero width) falls back to `fallback_height`.
pub(in crate::app) fn display_height(
    dims: StripPageDims,
    viewport_width: f32,
    fallback_height: f32,
) -> f32 {
    let [width, height] = match dims {
        StripPageDims::Exact(size) | StripPageDims::Hint(size) => size,
        StripPageDims::Unknown => return fallback_height,
    };
    if width == 0 {
        return fallback_height;
    }
    viewport_width * height as f32 / width as f32
}

/// Points-wide the horizontally-centered page column should be under the current
/// fit/zoom. Every fit mode collapses onto this one axis in the strip:
/// `FitWidth` = the viewport width, `FitHeight` = the width at which a typical
/// page's full height spans one viewport height, `FitPage` = the narrower of
/// those, `Original` = the median native width in points (1:1 physical pixels),
/// `Manual` = `manual_zoom` times the Original column. `median_dims` is the
/// book's typical `[w, h]` in source pixels; `None` (nothing measured yet)
/// degrades every mode to the viewport width — i.e. today's fit-width layout.
/// The result is clamped to a readable, non-absurd span.
pub(in crate::app) fn column_width(
    fit_mode: FitMode,
    manual_zoom: f32,
    viewport: Vec2,
    median_dims: Option<[u32; 2]>,
    pixels_per_point: f32,
) -> f32 {
    let Some([median_w, median_h]) = median_dims.filter(|[w, h]| *w > 0 && *h > 0) else {
        return viewport.x;
    };
    let median_w = median_w as f32;
    let median_h = median_h as f32;
    let fit_width = viewport.x;
    let fit_height = viewport.y * median_w / median_h;
    let original = median_w / pixels_per_point.max(f32::EPSILON);
    let raw = match fit_mode {
        FitMode::FitWidth => fit_width,
        FitMode::FitHeight => fit_height,
        FitMode::FitPage => fit_width.min(fit_height),
        FitMode::Original => original,
        FitMode::Manual => manual_zoom.clamp(MIN_MANUAL_ZOOM, MAX_MANUAL_ZOOM) * original,
    };
    raw.clamp(
        MIN_COLUMN_WIDTH_POINTS,
        MAX_MANUAL_ZOOM * viewport.x.max(1.0),
    )
}

/// Horizontal pan (points) for the centered column: zero when the column fits
/// the viewport, otherwise clamped to +/- half the overflow so the column's near
/// edge can reach, but never cross, the viewport edge.
pub(in crate::app) fn clamp_pan_x(pan_x: f32, column: f32, viewport_width: f32) -> f32 {
    let slack = (column - viewport_width) / 2.0;
    if slack <= 0.0 {
        0.0
    } else {
        pan_x.clamp(-slack, slack)
    }
}

/// Median of the known page heights, used as the `Unknown` fallback so the strip
/// estimates unmeasured pages at a book-typical height. `None` when empty.
pub(in crate::app) fn median_known_height(heights: impl Iterator<Item = f32>) -> Option<f32> {
    let mut values: Vec<f32> = heights.collect();
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    })
}

/// Placements for every page that intersects `viewport`, plus one page of margin
/// below as prefetch. Positions are accumulated OUTWARD from the anchor, so a
/// height-estimate error in a distant page can never shift an on-screen rect.
/// `column_left`/`column` place the centered page column horizontally (the
/// column is `column` points wide starting at `column_left`); the vertical
/// bounds still come from `viewport` and `height_of`.
pub(in crate::app) fn layout_visible(
    anchor_index: usize,
    offset_frac: f32,
    viewport: Rect,
    column_left: f32,
    column: f32,
    page_count: usize,
    height_of: &impl Fn(usize) -> f32,
) -> Vec<StripPlacement> {
    if page_count == 0 {
        return Vec::new();
    }
    let anchor_index = anchor_index.min(page_count - 1);
    let anchor_height = height_of(anchor_index);
    let anchor_top = viewport.top() - offset_frac * anchor_height;

    let mut placements = vec![StripPlacement {
        index: anchor_index,
        rect: placement_rect(column_left, column, anchor_top, anchor_height),
    }];

    // Walk UP, prepending each page whose bottom is still below the viewport top.
    // In normal operation the anchor is the topmost visible page, so this adds
    // nothing; it keeps the function correct if the anchor is not truly topmost.
    let mut top = anchor_top;
    let mut index = anchor_index;
    while index > 0 {
        if top <= viewport.top() {
            break;
        }
        let above = index - 1;
        let above_height = height_of(above);
        let above_top = top - above_height;
        placements.insert(
            0,
            StripPlacement {
                index: above,
                rect: placement_rect(column_left, column, above_top, above_height),
            },
        );
        top = above_top;
        index = above;
    }

    // Walk DOWN, appending each page that starts above the viewport bottom, then
    // exactly one more page past the edge as prefetch margin.
    let mut bottom = anchor_top + anchor_height;
    let mut index = anchor_index;
    let mut extra_pages_past_bottom = 1usize;
    while index + 1 < page_count {
        let below = index + 1;
        let below_top = bottom;
        if below_top >= viewport.bottom() {
            if extra_pages_past_bottom == 0 {
                break;
            }
            extra_pages_past_bottom -= 1;
        }
        let below_height = height_of(below);
        placements.push(StripPlacement {
            index: below,
            rect: placement_rect(column_left, column, below_top, below_height),
        });
        bottom = below_top + below_height;
        index = below;
    }

    placements
}

/// Apply a pixel scroll delta (positive scrolls the content up / advances the
/// book) and renormalize so the returned offset stays in `[0, 1)`. Clamps at the
/// top of page 0 and at the bottom (the last page's bottom pinned to the viewport
/// bottom), reporting the edge that was hit.
///
/// Takes `viewport_height` (not implied by the plan's short signature) because
/// the bottom clamp is defined relative to the viewport bottom and cannot be
/// computed without it.
pub(in crate::app) fn scroll_by(
    anchor_index: usize,
    offset_frac: f32,
    delta_px: f32,
    viewport_height: f32,
    page_count: usize,
    height_of: &impl Fn(usize) -> f32,
) -> (usize, f32, Option<NavigationDirection>) {
    if page_count == 0 {
        return (0, 0.0, None);
    }
    let mut index = anchor_index.min(page_count - 1);
    let mut pos = offset_frac * height_of(index) + delta_px;

    // Backward renormalize; clamp at the very top and report the Backward edge
    // only when the input actually tried to scroll above page 0.
    while pos < 0.0 {
        if index == 0 {
            return (0, 0.0, Some(NavigationDirection::Backward));
        }
        index -= 1;
        pos += height_of(index);
    }

    // Forward renormalize across page boundaries; stop advancing at the last page.
    let anchor_height = loop {
        let height = height_of(index);
        if pos < height || index + 1 >= page_count {
            break height;
        }
        pos -= height;
        index += 1;
    };

    // Bottom clamp: measure content from the viewport top down to the book bottom;
    // once remaining content already fills the viewport, no underflow is possible.
    let mut content_below = anchor_height - pos;
    for next in (index + 1)..page_count {
        if content_below >= viewport_height {
            break;
        }
        content_below += height_of(next);
    }
    if content_below < viewport_height {
        return clamp_to_bottom(viewport_height, page_count, height_of);
    }

    let offset = if anchor_height > 0.0 {
        (pos / anchor_height).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (index, offset, None)
}

/// Anchor/offset that pins the last page's bottom to the viewport bottom. Walks
/// up from the last page consuming `viewport_height`; if the whole book is
/// shorter than the viewport it clamps to the top. Always the Forward edge.
fn clamp_to_bottom(
    viewport_height: f32,
    page_count: usize,
    height_of: &impl Fn(usize) -> f32,
) -> (usize, f32, Option<NavigationDirection>) {
    let mut remaining = viewport_height;
    let mut index = page_count - 1;
    loop {
        let height = height_of(index);
        if height >= remaining {
            let offset = if height > 0.0 {
                ((height - remaining) / height).clamp(0.0, 1.0)
            } else {
                0.0
            };
            return (index, offset, Some(NavigationDirection::Forward));
        }
        remaining -= height;
        if index == 0 {
            return (0, 0.0, Some(NavigationDirection::Forward));
        }
        index -= 1;
    }
}

/// The page under the viewport's vertical center, or the nearest by center
/// distance when a gap or edge leaves the center over no page.
pub(in crate::app) fn page_at_viewport_center(
    placements: &[StripPlacement],
    viewport: Rect,
) -> Option<usize> {
    let center_y = viewport.center().y;
    for placement in placements {
        if placement.rect.top() <= center_y && center_y <= placement.rect.bottom() {
            return Some(placement.index);
        }
    }
    placements
        .iter()
        .min_by(|a, b| {
            let da = (a.rect.center().y - center_y).abs();
            let db = (b.rect.center().y - center_y).abs();
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|placement| placement.index)
}

/// Jump target for an explicit page selection: land at that page's top. Kept for
/// API symmetry with [`scroll_by`].
pub(in crate::app) fn jump_to_page(index: usize) -> (usize, f32) {
    (index, 0.0)
}

/// Page-turn threshold: sustained edge overscroll must reach this many pixels
/// before a paged edge action (next/previous book, wrap, prompt) fires.
pub(in crate::app) const STRIP_EDGE_OVERSCROLL_THRESHOLD: f32 = 240.0;
/// Idle gap after which a partial edge-overscroll accumulation is forgotten, so
/// a nudge against the edge now does not surface as a page turn much later.
const STRIP_EDGE_OVERSCROLL_WINDOW: Duration = Duration::from_millis(500);

/// Accumulate one at-edge overscroll of `delta_px` in `direction` into
/// `(accum_px, accum_at)` (px signed +Forward/-Backward). The running total is
/// abandoned when the [`STRIP_EDGE_OVERSCROLL_WINDOW`] lapsed since the last push
/// or the push reverses direction. Returns `true` (and resets) once the total
/// magnitude reaches [`STRIP_EDGE_OVERSCROLL_THRESHOLD`], signalling the caller
/// to run one paged edge action. Pure for testing (`now` is injected).
pub(in crate::app) fn accumulate_edge_overscroll(
    accum_px: &mut f32,
    accum_at: &mut Option<Instant>,
    direction: NavigationDirection,
    delta_px: f32,
    now: Instant,
) -> bool {
    let expired =
        accum_at.is_some_and(|at| now.saturating_duration_since(at) > STRIP_EDGE_OVERSCROLL_WINDOW);
    if expired {
        *accum_px = 0.0;
    }
    let signed = match direction {
        NavigationDirection::Forward => delta_px.abs(),
        NavigationDirection::Backward => -delta_px.abs(),
    };
    if *accum_px != 0.0 && accum_px.signum() != signed.signum() {
        *accum_px = 0.0;
    }
    *accum_px += signed;
    *accum_at = Some(now);
    if accum_px.abs() >= STRIP_EDGE_OVERSCROLL_THRESHOLD {
        *accum_px = 0.0;
        *accum_at = None;
        true
    } else {
        false
    }
}

/// The page the strip should recenter the worker on: `Some(derived)` only when it
/// differs from the currently-centered page, so the worker recenter (and reading
/// position persist) fire once per integer page change, not every frame.
pub(in crate::app) fn recenter_target(current: usize, derived: usize) -> Option<usize> {
    (derived != current).then_some(derived)
}

/// Exponential ease-out rate for smooth scrolling: the pending debt decays with
/// time constant 1/rate (~143ms), so a wheel notch glides out over roughly half
/// a second instead of teleporting.
pub(in crate::app) const STRIP_SCROLL_DECAY_PER_SEC: f32 = 7.0;
/// Slower decay for drag-release inertia, so a flick coasts noticeably longer
/// than a wheel notch (~1s tail) the way touch scrolling is expected to.
pub(in crate::app) const STRIP_FLICK_DECAY_PER_SEC: f32 = 4.0;
/// Below this remaining debt the tail is snapped in one step so the animation
/// (and its repaint chain) terminates.
const STRIP_SCROLL_SNAP_PX: f32 = 0.5;
/// A drag released slower than this (points/sec) is a positioning release, not
/// a flick; no inertia is added.
const STRIP_FLICK_MIN_VELOCITY: f32 = 150.0;
/// A flick may coast at most this many viewports so a spurious velocity spike
/// cannot fling the reader across the book.
const STRIP_FLICK_MAX_VIEWPORTS: f32 = 3.0;

/// Portion of the pending smooth-scroll debt to apply this frame at the given
/// decay rate. Pure: returns `(step, remaining)`; `remaining == 0.0` means the
/// animation is finished.
pub(in crate::app) fn smooth_scroll_step(
    pending_px: f32,
    dt_seconds: f32,
    decay_per_sec: f32,
) -> (f32, f32) {
    if pending_px == 0.0 {
        return (0.0, 0.0);
    }
    if pending_px.abs() <= STRIP_SCROLL_SNAP_PX {
        return (pending_px, 0.0);
    }
    let step = pending_px * (1.0 - (-dt_seconds.max(0.0) * decay_per_sec).exp());
    let remaining = pending_px - step;
    if remaining.abs() <= STRIP_SCROLL_SNAP_PX {
        (pending_px, 0.0)
    } else {
        (step, remaining)
    }
}

/// Inertia debt for a drag released at `velocity_px_per_sec` (scroll direction
/// already applied): the distance an exponentially-decaying glide starting at
/// that velocity covers, `v / decay`. Sub-threshold releases produce no debt,
/// and the coast is capped to a few viewports.
pub(in crate::app) fn flick_debt(velocity_px_per_sec: f32, viewport_height: f32) -> f32 {
    if velocity_px_per_sec.abs() < STRIP_FLICK_MIN_VELOCITY {
        return 0.0;
    }
    let cap = STRIP_FLICK_MAX_VIEWPORTS * viewport_height.max(1.0);
    (velocity_px_per_sec / STRIP_FLICK_DECAY_PER_SEC).clamp(-cap, cap)
}

fn placement_rect(column_left: f32, column: f32, top: f32, height: f32) -> Rect {
    Rect::from_min_max(
        egui::pos2(column_left, top),
        egui::pos2(column_left + column, top + height),
    )
}

#[cfg(test)]
mod tests;
