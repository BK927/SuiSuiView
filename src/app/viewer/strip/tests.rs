use super::*;
use crate::app::commands::AppCommand;
use crate::app::test_app::{strip_test_app, temp_test_dir, StripTestBook};
use crate::app::{OpenOrigin, PageMetrics, SuiSuiViewApp};
use crate::core::source::BookSource;
use crate::core::state::{FitMode, StateStore};
use egui::{pos2, vec2};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn viewport(height: f32) -> Rect {
    Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, height))
}

/// Full-width column matching the 100pt-wide test viewport, i.e. the FitWidth
/// column that reproduces the pre-column-model layout.
fn full_width_layout(
    anchor_index: usize,
    offset_frac: f32,
    viewport: Rect,
    page_count: usize,
    height_of: &impl Fn(usize) -> f32,
) -> Vec<StripPlacement> {
    layout_visible(
        anchor_index,
        offset_frac,
        viewport,
        viewport.left(),
        viewport.width(),
        page_count,
        height_of,
    )
}

fn uniform(height: f32) -> impl Fn(usize) -> f32 {
    move |_| height
}

#[test]
fn display_height_is_fit_width() {
    assert_eq!(
        display_height(StripPageDims::Exact([100, 200]), 50.0, 999.0),
        100.0
    );
    assert_eq!(
        display_height(StripPageDims::Hint([100, 200]), 50.0, 999.0),
        100.0
    );
}

#[test]
fn display_height_falls_back_on_unknown_and_degenerate() {
    assert_eq!(display_height(StripPageDims::Unknown, 50.0, 999.0), 999.0);
    // Zero width is degenerate; the fit-width ratio is undefined, so fall back.
    assert_eq!(
        display_height(StripPageDims::Exact([0, 200]), 50.0, 999.0),
        999.0
    );
}

#[test]
fn median_known_height_handles_parity_and_empty() {
    assert_eq!(median_known_height(std::iter::empty()), None);
    assert_eq!(median_known_height([100.0].into_iter()), Some(100.0));
    assert_eq!(
        median_known_height([300.0, 100.0, 200.0].into_iter()),
        Some(200.0)
    );
    assert_eq!(
        median_known_height([400.0, 100.0, 300.0, 200.0].into_iter()),
        Some(250.0)
    );
}

#[test]
fn layout_places_anchor_exactly_and_walks_down() {
    let height_of = uniform(100.0);
    let placements = full_width_layout(2, 0.5, viewport(300.0), 10, &height_of);
    // Anchor is topmost (offset in range), so no page is prepended above it.
    assert_eq!(
        placements.iter().map(|p| p.index).collect::<Vec<_>>(),
        vec![2, 3, 4, 5, 6]
    );
    // Anchor top = viewport.top() - offset * height = 0 - 0.5 * 100 = -50.
    assert_eq!(placements[0].rect.top(), -50.0);
    assert_eq!(placements[0].rect.bottom(), 50.0);
    assert_eq!(placements[0].rect.left(), 0.0);
    assert_eq!(placements[0].rect.right(), 100.0);
    // Pages below stack with zero gap, accumulated from the anchor downward.
    assert_eq!(placements[1].rect.top(), 50.0);
    assert_eq!(placements[2].rect.top(), 150.0);
    assert_eq!(placements[3].rect.top(), 250.0);
    assert_eq!(placements[4].rect.top(), 350.0);
}

#[test]
fn layout_walks_up_when_anchor_is_not_topmost() {
    // A negative offset is outside the documented [0,1) domain, but exercises
    // the defensive walk-up: the anchor's top sits below the viewport top, so
    // the page above peeks in and must be prepended.
    let height_of = uniform(100.0);
    let placements = full_width_layout(3, -0.5, viewport(300.0), 10, &height_of);
    assert_eq!(placements[0].index, 2);
    assert_eq!(placements[0].rect.top(), -50.0);
    assert_eq!(placements[1].index, 3);
    assert_eq!(placements[1].rect.top(), 50.0);
}

#[test]
fn layout_on_screen_rects_ignore_far_page_heights() {
    let viewport_width = 100.0;
    let fallback = 150.0;
    let mut dims = vec![
        StripPageDims::Exact([100, 120]),
        StripPageDims::Hint([100, 90]),
        StripPageDims::Unknown,
        StripPageDims::Exact([100, 100]),
        StripPageDims::Hint([100, 110]),
    ];
    dims.extend(std::iter::repeat_n(StripPageDims::Exact([100, 100]), 10));

    let layout = |dims: &[StripPageDims]| {
        let dims = dims.to_vec();
        let len = dims.len();
        let height_of = move |index: usize| display_height(dims[index], viewport_width, fallback);
        full_width_layout(0, 0.0, viewport(250.0), len, &height_of)
    };
    let before = layout(&dims);

    // Mutating a page far below the visible window (never visited by the
    // walk) must leave every on-screen rect byte-identical.
    dims[12] = StripPageDims::Exact([100, 9000]);
    let after = layout(&dims);
    assert_eq!(before, after);
    // Sanity: the visible window really is only the near pages plus margin.
    assert!(before.iter().all(|p| p.index <= 4));
}

#[test]
fn scroll_renormalizes_forward_across_boundaries() {
    let height_of = uniform(100.0);
    let (index, offset, edge) = scroll_by(0, 0.0, 250.0, 300.0, 10, &height_of);
    assert_eq!(index, 2);
    assert_eq!(offset, 0.5);
    assert_eq!(edge, None);
}

#[test]
fn scroll_renormalizes_backward_across_boundaries() {
    let height_of = uniform(100.0);
    let (index, offset, edge) = scroll_by(5, 0.0, -250.0, 300.0, 10, &height_of);
    assert_eq!(index, 2);
    assert_eq!(offset, 0.5);
    assert_eq!(edge, None);
}

#[test]
fn scroll_clamps_at_top_and_reports_only_when_beyond() {
    let height_of = uniform(100.0);
    // Tried to scroll above page 0: clamp and report the Backward edge.
    let beyond = scroll_by(0, 0.2, -100.0, 300.0, 10, &height_of);
    assert_eq!(beyond, (0, 0.0, Some(NavigationDirection::Backward)));
    // Landed exactly on the top without overshooting: no edge report.
    let exact = scroll_by(1, 0.0, -100.0, 300.0, 10, &height_of);
    assert_eq!(exact, (0, 0.0, None));
}

#[test]
fn scroll_clamps_at_bottom_pinning_last_page() {
    let height_of = uniform(100.0);
    // Overshoot far past the end; the last three 100px pages exactly fill the
    // 300px viewport, so the bottom-pinned anchor is page 7 at offset 0.
    let clamped = scroll_by(8, 0.5, 500.0, 300.0, 10, &height_of);
    assert_eq!(clamped, (7, 0.0, Some(NavigationDirection::Forward)));
}

#[test]
fn scroll_book_shorter_than_viewport_clamps_to_top() {
    let height_of = uniform(100.0);
    // Two 100px pages, 300px viewport: the book cannot fill the viewport.
    let down = scroll_by(0, 0.0, 50.0, 300.0, 2, &height_of);
    assert_eq!(down, (0, 0.0, Some(NavigationDirection::Forward)));
    let up = scroll_by(0, 0.0, -50.0, 300.0, 2, &height_of);
    assert_eq!(up, (0, 0.0, Some(NavigationDirection::Backward)));
}

#[test]
fn page_at_center_prefers_containing_placement() {
    let height_of = uniform(100.0);
    let placements = full_width_layout(0, 0.0, viewport(300.0), 10, &height_of);
    // Center y = 150 falls inside page 1 (100..200).
    assert_eq!(
        page_at_viewport_center(&placements, viewport(300.0)),
        Some(1)
    );
}

#[test]
fn page_at_center_falls_back_to_nearest_over_a_gap() {
    let placements = vec![
        StripPlacement {
            index: 5,
            rect: Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 40.0)),
        },
        StripPlacement {
            index: 6,
            rect: Rect::from_min_max(pos2(0.0, 200.0), pos2(100.0, 300.0)),
        },
    ];
    // Center y = 150 is over neither rect; page 6's center (250) is nearer.
    assert_eq!(
        page_at_viewport_center(&placements, viewport(300.0)),
        Some(6)
    );
    assert_eq!(page_at_viewport_center(&[], viewport(300.0)), None);
}

#[test]
fn jump_to_page_lands_at_page_top() {
    assert_eq!(jump_to_page(7), (7, 0.0));
}

#[test]
fn recenter_target_fires_only_on_integer_change() {
    assert_eq!(recenter_target(3, 3), None);
    assert_eq!(recenter_target(3, 4), Some(4));
    assert_eq!(recenter_target(4, 2), Some(2));
}

#[test]
fn overscroll_below_threshold_does_not_fire() {
    let now = Instant::now();
    let mut px = 0.0;
    let mut at = None;
    assert!(!accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Forward,
        100.0,
        now
    ));
    assert!(!accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Forward,
        100.0,
        now
    ));
    // 200 < 240: still short of a page turn, running total preserved.
    assert_eq!(px, 200.0);
}

#[test]
fn overscroll_crossing_threshold_fires_once_then_resets() {
    let now = Instant::now();
    let mut px = 0.0;
    let mut at = None;
    assert!(!accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Forward,
        200.0,
        now
    ));
    // 400 >= 240: fires and resets so the next push starts fresh.
    assert!(accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Forward,
        200.0,
        now
    ));
    assert_eq!(px, 0.0);
    assert_eq!(at, None);
    assert!(!accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Forward,
        100.0,
        now
    ));
}

#[test]
fn overscroll_window_expiry_forgets_partial_accumulation() {
    let now = Instant::now();
    let mut px = 0.0;
    let mut at = None;
    assert!(!accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Forward,
        200.0,
        now
    ));
    // A push after the window lapsed drops the stale 200 before adding 200,
    // so 200 < 240 does not fire.
    let later = now + Duration::from_millis(600);
    assert!(!accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Forward,
        200.0,
        later
    ));
    assert_eq!(px, 200.0);
}

#[test]
fn overscroll_direction_reversal_resets_before_accumulating() {
    let now = Instant::now();
    let mut px = 0.0;
    let mut at = None;
    assert!(!accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Forward,
        200.0,
        now
    ));
    // Reversing to the top edge abandons the forward total, so |-200| < 240.
    assert!(!accumulate_edge_overscroll(
        &mut px,
        &mut at,
        NavigationDirection::Backward,
        200.0,
        now
    ));
    assert_eq!(px, -200.0);
}

#[test]
fn smooth_scroll_step_drains_monotonically_and_keeps_sign() {
    let (step, remaining) = smooth_scroll_step(160.0, 1.0 / 60.0, STRIP_SCROLL_DECAY_PER_SEC);
    assert!(step > 0.0 && step < 160.0);
    assert!((step + remaining - 160.0).abs() < 1e-3);

    let (neg_step, neg_remaining) =
        smooth_scroll_step(-160.0, 1.0 / 60.0, STRIP_SCROLL_DECAY_PER_SEC);
    assert!(neg_step < 0.0 && neg_remaining < 0.0);
    assert!((neg_step - -step).abs() < 1e-3);
}

#[test]
fn smooth_scroll_step_snaps_the_tail_and_terminates() {
    // A sub-snap debt is applied whole.
    assert_eq!(
        smooth_scroll_step(0.4, 1.0 / 60.0, STRIP_SCROLL_DECAY_PER_SEC),
        (0.4, 0.0)
    );
    assert_eq!(
        smooth_scroll_step(0.0, 1.0 / 60.0, STRIP_SCROLL_DECAY_PER_SEC),
        (0.0, 0.0)
    );

    // A full wheel notch drains to exactly zero within a bounded frame count.
    let mut pending = 160.0;
    let mut frames = 0;
    while pending != 0.0 {
        let (_, remaining) = smooth_scroll_step(pending, 1.0 / 60.0, STRIP_SCROLL_DECAY_PER_SEC);
        pending = remaining;
        frames += 1;
        assert!(frames < 120, "animation must terminate");
    }
    assert!(frames > 3, "a notch should glide over several frames");
}

#[test]
fn column_width_maps_each_fit_mode_for_a_tall_median() {
    let viewport = vec2(1000.0, 800.0);
    let tall = Some([690, 1600]);
    let width = |mode, zoom| column_width(mode, zoom, viewport, tall, 1.0);
    assert_eq!(width(FitMode::FitWidth, 1.0), 1000.0);
    // FitHeight = viewport_h * median_w / median_h = 800 * 690 / 1600.
    assert_eq!(width(FitMode::FitHeight, 1.0), 345.0);
    // FitPage picks the narrower of the two (FitHeight here).
    assert_eq!(width(FitMode::FitPage, 1.0), 345.0);
    // Original = median native width in points (median_w / ppp).
    assert_eq!(width(FitMode::Original, 1.0), 690.0);
    // Manual = manual_zoom * Original column.
    assert_eq!(width(FitMode::Manual, 2.0), 1380.0);
}

#[test]
fn column_width_maps_each_fit_mode_for_a_wide_median() {
    let viewport = vec2(1000.0, 800.0);
    let wide = Some([2000, 800]);
    let width = |mode, zoom| column_width(mode, zoom, viewport, wide, 1.0);
    assert_eq!(width(FitMode::FitWidth, 1.0), 1000.0);
    // FitHeight = 800 * 2000 / 800 = 2000 (a full wide page spans one viewport
    // height, so its column overflows the viewport and pans horizontally).
    assert_eq!(width(FitMode::FitHeight, 1.0), 2000.0);
    // FitPage picks the narrower (FitWidth here).
    assert_eq!(width(FitMode::FitPage, 1.0), 1000.0);
    assert_eq!(width(FitMode::Original, 1.0), 2000.0);
    assert_eq!(width(FitMode::Manual, 0.5), 1000.0);
}

#[test]
fn column_width_degrades_to_viewport_width_without_median() {
    let viewport = vec2(1000.0, 800.0);
    for mode in [
        FitMode::FitWidth,
        FitMode::FitHeight,
        FitMode::FitPage,
        FitMode::Original,
        FitMode::Manual,
    ] {
        assert_eq!(column_width(mode, 3.0, viewport, None, 1.0), 1000.0);
        // A zero-sized median is treated as unknown, too.
        assert_eq!(column_width(mode, 3.0, viewport, Some([0, 0]), 1.0), 1000.0);
    }
}

#[test]
fn column_width_clamps_to_a_sane_span() {
    let viewport = vec2(1000.0, 800.0);
    // A tiny native page clamps up to the readable minimum.
    assert_eq!(
        column_width(FitMode::Original, 1.0, viewport, Some([10, 5000]), 1.0),
        64.0
    );
    // A pathologically tall-narrow median under FitHeight clamps to 16x the
    // viewport width rather than an absurd column.
    assert_eq!(
        column_width(FitMode::FitHeight, 1.0, viewport, Some([10_000, 100]), 1.0),
        16_000.0
    );
    // The Original-column scales with device pixels: half the points at 2x ppp.
    assert_eq!(
        column_width(FitMode::Original, 1.0, viewport, Some([690, 1600]), 2.0),
        345.0
    );
}

#[test]
fn clamp_pan_x_pins_a_fitting_column_and_bounds_an_overflowing_one() {
    // Column no wider than the viewport never pans.
    assert_eq!(clamp_pan_x(500.0, 800.0, 1000.0), 0.0);
    assert_eq!(clamp_pan_x(-500.0, 1000.0, 1000.0), 0.0);
    // Overflowing column pans up to +/- half the overflow.
    assert_eq!(clamp_pan_x(500.0, 1400.0, 1000.0), 200.0);
    assert_eq!(clamp_pan_x(-500.0, 1400.0, 1000.0), -200.0);
    assert_eq!(clamp_pan_x(120.0, 1400.0, 1000.0), 120.0);
}

#[test]
fn layout_centers_narrower_column_and_scales_heights() {
    let dims = StripPageDims::Exact([100, 200]); // aspect 2.0
    let vp = viewport(300.0);
    let wide = layout_visible(0, 0.0, vp, 0.0, 100.0, 1, &|_| {
        display_height(dims, 100.0, 0.0)
    });
    let narrow_left = vp.center().x - 40.0 / 2.0; // 50 - 20 = 30
    let narrow = layout_visible(0, 0.0, vp, narrow_left, 40.0, 1, &|_| {
        display_height(dims, 40.0, 0.0)
    });
    // Full-width column spans the viewport, height = 100 * 200 / 100 = 200.
    assert_eq!(wide[0].rect.left(), 0.0);
    assert_eq!(wide[0].rect.right(), 100.0);
    assert_eq!(wide[0].rect.height(), 200.0);
    // Narrow column is centered (30..70) with height scaled to it: 40*200/100.
    assert_eq!(narrow[0].rect.left(), 30.0);
    assert_eq!(narrow[0].rect.right(), 70.0);
    assert_eq!(narrow[0].rect.height(), 80.0);
    assert_eq!(narrow[0].rect.center().x, vp.center().x);
}

#[test]
fn anchor_offset_frac_is_preserved_across_column_change() {
    let dims = StripPageDims::Exact([100, 200]); // aspect 2.0
    let vp = viewport(300.0);
    let offset = 0.25;
    // Fraction of the anchor page's height sitting above the viewport top.
    let fraction_above = |column: f32| {
        let height = display_height(dims, column, 0.0);
        let placements = layout_visible(
            0,
            offset,
            vp,
            vp.center().x - column / 2.0,
            column,
            1,
            &|_| height,
        );
        (vp.top() - placements[0].rect.top()) / placements[0].rect.height()
    };
    // Because the offset is a fraction of the page height, both columns keep the
    // same fractional reading position regardless of how tall the page renders.
    assert!((fraction_above(100.0) - offset).abs() < 1e-6);
    assert!((fraction_above(40.0) - offset).abs() < 1e-6);
}

#[test]
fn flick_debt_thresholds_scales_and_caps() {
    // A slow positioning release adds no inertia.
    assert_eq!(flick_debt(100.0, 800.0), 0.0);
    // A real flick coasts v / flick-decay in the release direction.
    let debt = flick_debt(2000.0, 800.0);
    assert!((debt - 2000.0 / STRIP_FLICK_DECAY_PER_SEC).abs() < 1e-3);
    assert!(flick_debt(-2000.0, 800.0) < 0.0);
    // A spurious velocity spike is capped to a few viewports.
    assert_eq!(flick_debt(1_000_000.0, 800.0), 3.0 * 800.0);
}

#[test]
fn flick_decay_coasts_longer_than_wheel_decay() {
    let frames_to_drain = |decay: f32| {
        let mut pending = 500.0;
        let mut frames = 0;
        while pending != 0.0 {
            let (_, remaining) = smooth_scroll_step(pending, 1.0 / 60.0, decay);
            pending = remaining;
            frames += 1;
            assert!(frames < 600, "must terminate");
        }
        frames
    };
    assert!(
        frames_to_drain(STRIP_FLICK_DECAY_PER_SEC) > frames_to_drain(STRIP_SCROLL_DECAY_PER_SEC)
    );
}

#[test]
fn strip_scroll_within_tall_page_persists_on_close_switch_and_exit() {
    let dir = temp_test_dir("strip-scroll-persist");

    // 1. Close book after scrolling 60% inside a single tall page.
    let (mut app, _ctx, book_path) = strip_test_app(&dir, "vertical-close", 1, true);
    app.session.page_metrics.insert(
        PageId(0),
        PageMetrics {
            width: 1000.0,
            height: 10000.0,
        },
    );
    app.strip_jump_to_page(0);
    app.flush_deferred_state_save();
    app.strip_scroll_by(6000.0);
    let current = app.session.strip_anchor.unwrap().offset_frac;
    assert!((current - 0.6).abs() < 0.001);
    assert!(app.session.strip_position_dirty);
    app.close_book("closed");
    drop(app);

    let saved = StateStore::open_in(&dir)
        .reading_position("vertical-close", &book_path, true)
        .unwrap()
        .strip_offset_frac;
    assert_eq!(saved, Some(current));

    // 2. App exit (Drop) without explicit close_book still flushes dirty scroll.
    let (mut app, _ctx, exit_path) = strip_test_app(&dir, "vertical-exit", 1, true);
    app.session.page_metrics.insert(
        PageId(0),
        PageMetrics {
            width: 1000.0,
            height: 10000.0,
        },
    );
    app.strip_jump_to_page(0);
    app.flush_deferred_state_save();
    app.strip_scroll_by(4500.0);
    let exit_offset = app.session.strip_anchor.unwrap().offset_frac;
    assert!((exit_offset - 0.45).abs() < 0.001);
    drop(app);

    let saved_exit = StateStore::open_in(&dir)
        .reading_position("vertical-exit", &exit_path, true)
        .unwrap()
        .strip_offset_frac;
    assert_eq!(saved_exit, Some(exit_offset));

    // 3. Switching to another book flushes outgoing book's scrolled offset.
    let (mut app, _ctx, switch_path) = strip_test_app(&dir, "vertical-switch", 1, true);
    app.session.page_metrics.insert(
        PageId(0),
        PageMetrics {
            width: 1000.0,
            height: 10000.0,
        },
    );
    app.strip_jump_to_page(0);
    app.flush_deferred_state_save();
    app.strip_scroll_by(3000.0);
    let switch_offset = app.session.strip_anchor.unwrap().offset_frac;
    let next_path = dir.join("next-book");
    let next_source: crate::core::source::SharedSource = Arc::new(StripTestBook {
        path: next_path.clone(),
        id: "next-book".to_owned(),
        count: 2,
    });
    app.install_source(
        next_source,
        None,
        crate::core::state::PreparedBookState {
            adoption: crate::core::state::BookRecordAdoption::NotNeeded,
            reading_position: None,
            has_page_bookmarks: false,
            record_unavailable: false,
        },
        OpenOrigin::ZipCbz,
        next_path,
        None,
        NavigationDirection::Forward,
        None,
        None,
    );
    drop(app);

    let saved_switch = StateStore::open_in(&dir)
        .reading_position("vertical-switch", &switch_path, true)
        .unwrap()
        .strip_offset_frac;
    assert_eq!(saved_switch, Some(switch_offset));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn strip_scroll_within_short_multi_page_view_persists_offset() {
    let dir = temp_test_dir("strip-short-pages");
    let (mut app, _ctx, book_path) = strip_test_app(&dir, "short-pages", 5, true);
    for index in 0..5 {
        app.session.page_metrics.insert(
            PageId(index),
            PageMetrics {
                width: 1000.0,
                height: 300.0,
            },
        );
    }
    app.strip_jump_to_page(0);
    app.flush_deferred_state_save();
    app.strip_scroll_by(150.0);
    let anchor = app.session.strip_anchor.unwrap();
    assert_eq!(anchor.page_id, PageId(0));
    assert!((anchor.offset_frac - 0.5).abs() < 0.001);
    app.close_book("closed");
    drop(app);

    let pos = StateStore::open_in(&dir)
        .reading_position("short-pages", &book_path, true)
        .unwrap();
    assert_eq!(pos.last_page, 0);
    assert_eq!(pos.strip_offset_frac, Some(anchor.offset_frac));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn strip_scroll_respects_disabled_auto_save() {
    let dir = temp_test_dir("strip-autosave-off");
    let (mut app, _ctx, book_path) = strip_test_app(&dir, "no-autosave", 1, false);
    app.session.page_metrics.insert(
        PageId(0),
        PageMetrics {
            width: 1000.0,
            height: 10000.0,
        },
    );
    app.strip_jump_to_page(0);
    app.strip_scroll_by(6000.0);
    assert!(app.pending_state_save_at.is_none());
    app.close_book("closed");
    drop(app);

    let saved = StateStore::open_in(&dir).reading_position("no-autosave", &book_path, true);
    assert!(saved.is_none());
    let _ = fs::remove_dir_all(&dir);
}

struct CountingStripBook {
    path: PathBuf,
    count: usize,
    page_id_calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl BookSource for CountingStripBook {
    fn title(&self) -> &str {
        "counting"
    }
    fn source_path(&self) -> &Path {
        &self.path
    }
    fn book_id(&self) -> &str {
        "counting"
    }
    fn page_count(&self) -> usize {
        self.count
    }
    fn page_name(&self, index: usize) -> Option<&str> {
        (index < self.count).then_some("page.png")
    }
    fn page_id(&self, index: usize) -> Option<PageId> {
        self.page_id_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        (index < self.count).then_some(PageId(index as u32))
    }
    fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
        unreachable!()
    }
}

#[test]
fn strip_scroll_and_paint_lookup_count_is_independent_of_book_length() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let measure = |page_count: usize| -> (usize, usize, Option<StripAnchor>) {
        let dir = temp_test_dir(&format!("strip-o1-{page_count}"));
        let calls = Arc::new(AtomicUsize::new(0));
        let (mut app, ctx, book_path) =
            strip_test_app(&dir, &format!("book-{page_count}"), page_count, false);
        app.session.source = Some(Arc::new(CountingStripBook {
            path: book_path,
            count: page_count,
            page_id_calls: calls.clone(),
        }));
        for i in 0..page_count as u32 {
            app.session
                .strip_dim_hints
                .insert(PageId(i), [1000, 5000 + (i * 71) % 800]);
        }
        app.note_strip_dims_changed();
        app.strip_jump_to_page(0);
        let paint_once = |app: &mut SuiSuiViewApp| {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                let viewport =
                    egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 800.0));
                app.paint_strip(
                    ctx,
                    &ctx.layer_painter(egui::LayerId::background()),
                    viewport,
                );
            });
        };
        // Warm the revision-keyed median caches on the first frame.
        paint_once(&mut app);

        calls.store(0, Ordering::Relaxed);
        app.strip_scroll_by(52.0);
        let scroll_calls = calls.swap(0, Ordering::Relaxed);
        paint_once(&mut app);
        let paint_calls = calls.swap(0, Ordering::Relaxed);
        let anchor = app.session.strip_anchor;
        let _ = fs::remove_dir_all(&dir);
        (scroll_calls, paint_calls, anchor)
    };

    let (scroll_1k, paint_1k, anchor_1k) = measure(1_000);
    let (scroll_10k, paint_10k, anchor_10k) = measure(10_000);
    assert_eq!(scroll_1k, scroll_10k);
    assert_eq!(paint_1k, paint_10k);
    assert_eq!(anchor_1k, anchor_10k);
    assert!(
        scroll_10k + paint_10k < 32,
        "expected O(visible) lookups, got scroll={scroll_10k} paint={paint_10k}"
    );
}

#[test]
fn strip_fallback_height_matches_mixed_aspect_ratios_across_resize_and_invalidation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = temp_test_dir("strip-fallback-mixed-ratios");
    let calls = Arc::new(AtomicUsize::new(0));
    let (mut app, _ctx, book_path) = strip_test_app(&dir, "mixed-ratios", 20, false);
    let source = Arc::new(CountingStripBook {
        path: book_path,
        count: 20,
        page_id_calls: calls.clone(),
    });
    app.session.source = Some(source.clone());

    // Nothing known yet: returns viewport height without scanning pages.
    assert_eq!(
        app.strip_fallback_height(source.as_ref(), 20, 800.0, 600.0),
        600.0
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // Mixed aspect ratios (even count = 4): 0.5, 1.0, 2.0, 5.0 -> median = 1.5.
    app.session.page_metrics.insert(
        PageId(0),
        PageMetrics {
            width: 1000.0,
            height: 500.0,
        },
    );
    app.session.strip_dim_hints.insert(PageId(1), [800, 800]);
    app.session.strip_dim_hints.insert(PageId(2), [600, 1200]);
    app.session.strip_dim_hints.insert(PageId(3), [400, 2000]);
    app.note_strip_dims_changed();

    let h_800 = app.strip_fallback_height(source.as_ref(), 20, 800.0, 600.0);
    assert!((h_800 - 1200.0).abs() < 1e-3, "got {h_800}");

    // Resizing the column width recomputes from the cached ratio with zero scans.
    calls.store(0, Ordering::Relaxed);
    let h_1200 = app.strip_fallback_height(source.as_ref(), 20, 1200.0, 600.0);
    assert!((h_1200 - 1800.0).abs() < 1e-3, "got {h_1200}");
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // New dimension hint invalidates the cache (odd count = 5: 0.5, 1.0, 2.0, 5.0, 6.0 -> median = 2.0).
    app.session.strip_dim_hints.insert(PageId(4), [500, 3000]);
    app.note_strip_dims_changed();
    let h_after = app.strip_fallback_height(source.as_ref(), 20, 1000.0, 600.0);
    assert!((h_after - 2000.0).abs() < 1e-3, "got {h_after}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn strip_scroll_bottom_clamp_preserves_last_page_alignment() {
    let dir = temp_test_dir("strip-bottom-clamp");
    let (mut app, _ctx, book_path) = strip_test_app(&dir, "mixed-bottom", 5, false);
    app.session.source = Some(Arc::new(CountingStripBook {
        path: book_path,
        count: 5,
        page_id_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    }));
    // Viewport is 1000x800. Mixed heights at column=1000: 1200, 500, 300, 400, 350.
    // Last two pages total 750 < 800; last three pages total 1050 >= 800,
    // so bottom-pinned anchor must land on page 2 at (300 - (800 - 750)) / 300 = 250 / 300.
    let dims = [
        [1000, 1200],
        [1000, 500],
        [1000, 300],
        [1000, 400],
        [1000, 350],
    ];
    for (i, size) in dims.into_iter().enumerate() {
        app.session.strip_dim_hints.insert(PageId(i as u32), size);
    }
    app.note_strip_dims_changed();
    app.strip_jump_to_page(0);

    app.strip_scroll_by(5000.0);
    let anchor = app.session.strip_anchor.expect("anchor after bottom clamp");
    assert_eq!(anchor.page_id, PageId(2));
    let expected_offset = 250.0 / 300.0;
    assert!(
        (anchor.offset_frac - expected_offset).abs() < 1e-5,
        "got {}, expected {expected_offset}",
        anchor.offset_frac
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_page_key_at_the_end_of_the_strip_asks_at_once() {
    let dir = temp_test_dir("strip-edge-key");
    let (mut app, ctx, _) = strip_test_app(&dir, "edge-key-book", 2, false);
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Ask;
    app.settings.strip_panel_snap = false;
    for page in 0..2 {
        app.session.page_metrics.insert(
            PageId(page),
            PageMetrics {
                width: 1000.0,
                height: 4000.0,
            },
        );
    }
    app.note_strip_dims_changed();
    app.strip_jump_to_page(0);
    let asks = |app: &SuiSuiViewApp| app.session.edge_prompt.map(|p| p.direction);

    app.apply_command(&ctx, AppCommand::NextPage);
    assert_eq!(asks(&app), None);
    assert!(app.session.strip_scroll_pending_px > 0.0);
    app.session.strip_scroll_pending_px = 0.0;
    app.strip_scroll_by(20_000.0);
    assert_eq!(asks(&app), None, "reaching the end is not going past it");
    app.apply_command(&ctx, AppCommand::NextPage);
    assert_eq!(asks(&app), Some(NavigationDirection::Forward));

    // Pushing on keeps the prompt, leaving the end takes it down.
    app.strip_scroll_by(50.0);
    assert_eq!(asks(&app), Some(NavigationDirection::Forward));
    app.strip_scroll_by(-100.0);
    assert_eq!(asks(&app), None);
    app.strip_scroll_by(20_000.0);
    app.open_edge_prompt(NavigationDirection::Forward);
    app.strip_jump_to_page(0);
    assert_eq!(asks(&app), None);

    app.apply_command(&ctx, AppCommand::PreviousPage);
    assert_eq!(asks(&app), Some(NavigationDirection::Backward));
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "release-only synthetic perf probe; run explicitly with --release -- --ignored --nocapture"]
fn strip_scroll_10k_pages_perf_probe() {
    use std::hint::black_box;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = temp_test_dir("strip-perf-probe");
    let calls = Arc::new(AtomicUsize::new(0));
    let (mut app, ctx, book_path) = strip_test_app(&dir, "perf-10k", 10_000, false);
    app.session.source = Some(Arc::new(CountingStripBook {
        path: book_path,
        count: 10_000,
        page_id_calls: calls.clone(),
    }));
    for i in 0..10_000u32 {
        app.session
            .strip_dim_hints
            .insert(PageId(i), [1000, 5000 + (i * 71) % 800]);
    }
    app.note_strip_dims_changed();
    app.strip_jump_to_page(0);
    let paint_once = |app: &mut SuiSuiViewApp| {
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 800.0));
            app.paint_strip(
                ctx,
                &ctx.layer_painter(egui::LayerId::background()),
                viewport,
            );
        });
    };
    paint_once(&mut app);

    // Single steady scroll + paint call count.
    calls.store(0, Ordering::Relaxed);
    app.strip_scroll_by(52.0);
    let scroll_calls = calls.swap(0, Ordering::Relaxed);
    paint_once(&mut app);
    let paint_calls = calls.swap(0, Ordering::Relaxed);

    // Timed 200 steady scroll steps (52px each) in release build.
    let steps = 200usize;
    let mut samples_us = Vec::with_capacity(steps);
    for _ in 0..steps {
        let t0 = std::time::Instant::now();
        app.strip_scroll_by(black_box(52.0));
        samples_us.push(t0.elapsed().as_nanos() as f64 / 1000.0);
    }
    samples_us.sort_by(|a, b| a.total_cmp(b));
    let median_us = samples_us[samples_us.len() / 2];
    let p95_us = samples_us[(samples_us.len() * 95 / 100).min(samples_us.len() - 1)];
    let total_ms: f64 = samples_us.iter().sum::<f64>() / 1000.0;
    let total_calls = calls.swap(0, Ordering::Relaxed);

    // Timed 50 scroll+paint frames (52px each) in release build.
    let frame_steps = 50usize;
    let mut frame_us = Vec::with_capacity(frame_steps);
    for _ in 0..frame_steps {
        let t0 = std::time::Instant::now();
        app.strip_scroll_by(black_box(52.0));
        paint_once(&mut app);
        frame_us.push(t0.elapsed().as_nanos() as f64 / 1000.0);
    }
    frame_us.sort_by(|a, b| a.total_cmp(b));
    let frame_median_us = frame_us[frame_us.len() / 2];
    let frame_p95_us = frame_us[(frame_us.len() * 95 / 100).min(frame_us.len() - 1)];
    let frame_total_ms: f64 = frame_us.iter().sum::<f64>() / 1000.0;
    let frame_calls = calls.load(Ordering::Relaxed);
    println!(
        "strip_scroll_10k_probe scroll_calls={scroll_calls} paint_calls={paint_calls} steps={steps} total_ms={total_ms:.3} median_us={median_us:.2} p95_us={p95_us:.2} timed_scroll_calls={total_calls} frame_steps={frame_steps} frame_total_ms={frame_total_ms:.3} frame_median_us={frame_median_us:.2} frame_p95_us={frame_p95_us:.2} frame_calls={frame_calls}"
    );
    let _ = fs::remove_dir_all(&dir);
}
