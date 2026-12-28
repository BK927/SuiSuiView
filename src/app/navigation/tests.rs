use super::super::QueuedPageTurns;
use super::{
    forced_smart_move, plain_forward_step, push_queued_page_turn, should_open_edge_prompt,
    skip_missing_target, toggled_double_mode, zoom_motion_active, EdgePrompt, ForcedSmartMove,
    MissingPageProbe, MAX_QUEUED_PAGE_TURNS, ZOOM_SETTLE_MS,
};
use crate::app::ViewMode;
use crate::core::state::ReadingDirection;
use crate::core::worker::NavigationDirection;
use std::cell::Cell;
use std::time::{Duration, Instant};

#[test]
fn zoom_motion_is_active_only_inside_the_settle_window() {
    let now = Instant::now();
    let settle = Duration::from_millis(ZOOM_SETTLE_MS);

    // No motion ever recorded is never in motion.
    assert!(!zoom_motion_active(None, now));
    // A change at `now` is in motion, and stays so partway through the window.
    assert!(zoom_motion_active(Some(now), now));
    assert!(zoom_motion_active(Some(now), now + settle / 2));
    // At and past the window boundary the gesture has settled.
    assert!(!zoom_motion_active(Some(now), now + settle));
    assert!(!zoom_motion_active(
        Some(now),
        now + settle + Duration::from_millis(1)
    ));
}

#[test]
fn plain_forward_step_ends_the_book_on_a_full_final_spread() {
    // 10 pages, two-page mode: the [8, 9] spread already shows the last page, so
    // the turn must end the book instead of re-showing page 9 alone.
    assert_eq!(plain_forward_step(8, 2, 9), None);
    assert_eq!(plain_forward_step(6, 2, 9), Some(8));
}

#[test]
fn plain_forward_step_still_reaches_a_lone_trailing_page() {
    // 9 pages, two-page mode: the [6, 7] spread leaves page 8 unseen.
    assert_eq!(plain_forward_step(6, 2, 8), Some(8));
    assert_eq!(plain_forward_step(8, 2, 8), None);
}

#[test]
fn plain_forward_step_is_unchanged_for_single_page_mode() {
    assert_eq!(plain_forward_step(0, 1, 2), Some(1));
    assert_eq!(plain_forward_step(1, 1, 2), Some(2));
    assert_eq!(plain_forward_step(2, 1, 2), None);
}

#[test]
fn toggle_double_uses_reading_direction_when_entering_double_mode() {
    for current in [ViewMode::Single, ViewMode::VerticalStrip] {
        assert_eq!(
            toggled_double_mode(current, ReadingDirection::LeftToRight),
            ViewMode::DoubleLeftToRight
        );
        assert_eq!(
            toggled_double_mode(current, ReadingDirection::RightToLeft),
            ViewMode::DoubleRightToLeft
        );
    }
}

#[test]
fn toggle_double_returns_every_double_mode_to_single() {
    for current in [
        ViewMode::DoubleLeftToRight,
        ViewMode::DoubleRightToLeft,
        ViewMode::SmartDoubleLeftToRight,
        ViewMode::SmartDoubleRightToLeft,
    ] {
        assert_eq!(
            toggled_double_mode(current, ReadingDirection::LeftToRight),
            ViewMode::Single
        );
    }
}

#[test]
fn queued_page_turns_are_capped() {
    let mut queue = None;

    for _ in 0..MAX_QUEUED_PAGE_TURNS + 8 {
        push_queued_page_turn(&mut queue, NavigationDirection::Forward);
    }

    assert_eq!(
        queue,
        Some(QueuedPageTurns {
            direction: NavigationDirection::Forward,
            remaining: MAX_QUEUED_PAGE_TURNS,
            tapped: false,
        })
    );
}

#[test]
fn opposite_page_turn_clears_single_queued_turn() {
    let mut queue = Some(QueuedPageTurns {
        direction: NavigationDirection::Forward,
        remaining: 1,
        tapped: false,
    });

    push_queued_page_turn(&mut queue, NavigationDirection::Backward);

    assert_eq!(queue, None);
}

#[test]
fn edge_prompt_reuses_same_direction_timer() {
    let prompt = EdgePrompt::new(NavigationDirection::Backward, 0);

    assert!(!should_open_edge_prompt(
        Some(prompt),
        NavigationDirection::Backward
    ));
    assert!(should_open_edge_prompt(
        Some(prompt),
        NavigationDirection::Forward
    ));
}

fn forward_step(page: usize, _dir: NavigationDirection) -> Option<usize> {
    (page < 10).then(|| page + 1)
}

fn backward_step(page: usize, _dir: NavigationDirection) -> Option<usize> {
    (page > 0).then(|| page - 1)
}

fn folder_present() -> bool {
    true
}

#[test]
fn skip_missing_returns_start_when_present() {
    let target = skip_missing_target(
        5,
        NavigationDirection::Forward,
        |_| true,
        || unreachable!("a present page needs no folder check"),
        forward_step,
        10,
    );
    assert_eq!(target, MissingPageProbe::Found(5));
}

#[test]
fn skip_missing_slides_over_single_gap_forward() {
    let target = skip_missing_target(
        3,
        NavigationDirection::Forward,
        |i| i != 3,
        folder_present,
        forward_step,
        10,
    );
    assert_eq!(target, MissingPageProbe::Found(4));
}

#[test]
fn skip_missing_slides_over_run_forward() {
    let target = skip_missing_target(
        2,
        NavigationDirection::Forward,
        |i| i >= 6,
        folder_present,
        forward_step,
        10,
    );
    assert_eq!(target, MissingPageProbe::Found(6));
}

#[test]
fn skip_missing_all_forward_gone_reaches_the_edge() {
    let target = skip_missing_target(
        7,
        NavigationDirection::Forward,
        |_| false,
        folder_present,
        forward_step,
        100,
    );
    assert_eq!(target, MissingPageProbe::Edge);
}

#[test]
fn skip_missing_backward_hits_boundary() {
    let target = skip_missing_target(
        3,
        NavigationDirection::Backward,
        |_| false,
        folder_present,
        backward_step,
        100,
    );
    assert_eq!(target, MissingPageProbe::Edge);
}

#[test]
fn skip_missing_gives_up_after_max_steps() {
    let checks = Cell::new(0);
    let target = skip_missing_target(
        0,
        NavigationDirection::Forward,
        |_| {
            checks.set(checks.get() + 1);
            false
        },
        folder_present,
        |page, _dir| Some(page + 1),
        4,
    );
    assert_eq!(target, MissingPageProbe::Unresolved);
    assert_eq!(checks.get(), 5, "the target and at most four more pages");
}

#[test]
fn skip_missing_checks_the_folder_once_when_it_is_gone() {
    // A thousand-page book on a drive that went away: one page check and one
    // folder check, not a thousand failing checks on the UI thread.
    let checks = Cell::new(0);
    let folder_checks = Cell::new(0);
    let target = skip_missing_target(
        3,
        NavigationDirection::Forward,
        |_| {
            checks.set(checks.get() + 1);
            false
        },
        || {
            folder_checks.set(folder_checks.get() + 1);
            false
        },
        |page, _dir| (page < 999).then_some(page + 1),
        super::MISSING_PAGE_PROBE_LIMIT,
    );
    assert_eq!(target, MissingPageProbe::Unresolved);
    assert_eq!((checks.get(), folder_checks.get()), (1, 1));
}

#[test]
fn forced_smart_move_runs_the_edge_action_past_either_end() {
    use NavigationDirection::{Backward, Forward};

    // Ten pages: stepping off page 0 backward is the edge, like stepping off
    // page 9 forward, not a silent no-op.
    assert_eq!(forced_smart_move(0, -1, 9), ForcedSmartMove::Edge(Backward));
    assert_eq!(forced_smart_move(9, 1, 9), ForcedSmartMove::Edge(Forward));
    assert_eq!(forced_smart_move(1, -1, 9), ForcedSmartMove::Step(0));
    assert_eq!(forced_smart_move(8, 1, 9), ForcedSmartMove::Step(9));
    assert_eq!(forced_smart_move(4, 0, 9), ForcedSmartMove::Stay);
    // A one-page book has an edge in both directions.
    assert_eq!(forced_smart_move(0, -1, 0), ForcedSmartMove::Edge(Backward));
    assert_eq!(forced_smart_move(0, 1, 0), ForcedSmartMove::Edge(Forward));
}
