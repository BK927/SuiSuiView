use super::super::QueuedPageTurns;
use super::{
    forced_smart_move, plain_forward_step, push_queued_page_turn, should_open_edge_prompt,
    skip_missing_target, toggled_double_mode, zoom_motion_active, EdgePrompt, ForcedSmartMove,
    MissingPageProbe, MAX_QUEUED_PAGE_TURNS, ZOOM_SETTLE_MS,
};
use crate::app::commands::AppCommand;
use crate::app::test_app::{
    click_viewer, dummy_page, strip_test_app, temp_test_dir, viewer_pass, NEXT_ARROW, VIEWER,
};
use crate::app::{OpenOrigin, PageMetrics, SuiSuiViewApp, ViewMode};
use crate::core::source::{BookSource, PageId};
use crate::core::state::{FitMode, ReadingDirection};
use crate::core::worker::NavigationDirection;
use egui::{Pos2, Vec2};
use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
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

#[test]
fn absolute_page_jump_preempts_inflight_turn_and_survives_key_release() {
    let dir = temp_test_dir("abs-jump-preempt");
    let (mut app, ctx, _) = strip_test_app(&dir, "jump-book", 100, false);
    app.view_mode = ViewMode::Single;

    // Start a relative turn to page 2 (index 1) that is still decoding.
    app.next_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));

    // Tap and release End before page 2 finishes decoding.
    for pressed in [true, false] {
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::End,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(input, |ctx| app.handle_keyboard(ctx));
    }

    // End immediately preempts the pending target to 99 and survives key release.
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(99));
    assert!(app.session.queued_page_turns.is_none());

    // Delivering page 2 must NOT commit page 2 now that page 100 is requested.
    let key_page2 = app.page_key_at(1, app.session.target_long_edge).unwrap();
    app.session
        .decoded_pages
        .put(key_page2, dummy_page(app.session.target_long_edge));
    app.commit_pending_page_turn_if_ready();
    app.drive_queued_page_turn_after_paint(&ctx);
    assert_eq!(app.session.current_page, 0);
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(99));

    // Delivering page 100 commits page 100 at final quality.
    let key_page100 = app.page_key_at(99, app.session.target_long_edge).unwrap();
    app.session
        .decoded_pages
        .put(key_page100, dummy_page(app.session.target_long_edge));
    app.commit_pending_page_turn_if_ready();
    assert_eq!(app.session.current_page, 99);
    assert!(app.session.pending_page_turn.is_none());
    assert!(app.session.page_turn_paint_hold);
    // Simulate painting page 100 so paint hold releases.
    app.drive_queued_page_turn_after_paint(&ctx);

    // Home while another turn is in flight preempts cleanly, and jumping
    // back to the current page cancels the in-flight turn.
    app.previous_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(98));
    app.apply_command(&ctx, AppCommand::Home);
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(0));
    app.jump_to_page(99, NavigationDirection::Forward);
    assert_eq!(app.session.current_page, 99);
    assert!(app.session.pending_page_turn.is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn relative_page_turn_still_queues_and_cancels_on_key_release() {
    let dir = temp_test_dir("rel-turn-queue");
    let (mut app, ctx, _) = strip_test_app(&dir, "rel-book", 10, false);
    app.view_mode = ViewMode::Single;

    app.next_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
    app.next_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
    assert_eq!(app.session.queued_page_turns.map(|q| q.remaining), Some(1));

    let mut release = egui::RawInput::default();
    release.events.push(egui::Event::Key {
        key: egui::Key::ArrowRight,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Default::default(),
    });
    let _ = ctx.run(release, |ctx| app.handle_keyboard(ctx));
    assert!(app.session.queued_page_turns.is_none());
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));

    let _ = fs::remove_dir_all(&dir);
}

/// The key of a quick second tap comes up long before a slow page is there.
#[test]
fn a_tapped_turn_outlives_its_key_release_and_a_held_one_does_not() {
    let dir = temp_test_dir("tapped-turn");
    let (mut app, ctx, _) = strip_test_app(&dir, "tap-book", 10, false);
    app.view_mode = ViewMode::Single;
    let send = |app: &mut SuiSuiViewApp, pressed: bool| {
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed,
                // egui sets it itself for a key that is still down.
                repeat: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.handle_keyboard(ctx));
    };

    for pressed in [true, false, true, false] {
        send(&mut app, pressed);
    }
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
    assert_eq!(app.session.queued_page_turns.map(|q| q.remaining), Some(1));

    app.clear_pending_page_turns();
    send(&mut app, true);
    send(&mut app, true);
    assert_eq!(app.session.queued_page_turns.map(|q| q.remaining), Some(1));
    send(&mut app, false);
    assert!(app.session.queued_page_turns.is_none());
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

struct FolderFileTestBook {
    dir: PathBuf,
    id: String,
    count: usize,
}

impl BookSource for FolderFileTestBook {
    fn title(&self) -> &str {
        &self.id
    }
    fn source_path(&self) -> &Path {
        &self.dir
    }
    fn book_id(&self) -> &str {
        &self.id
    }
    fn page_count(&self) -> usize {
        self.count
    }
    fn page_name(&self, index: usize) -> Option<&str> {
        (index < self.count).then_some("page.jpg")
    }
    fn page_file_path(&self, index: usize) -> Option<PathBuf> {
        (index < self.count).then(|| self.dir.join(format!("{}.jpg", index + 1)))
    }
    fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
        unreachable!()
    }
}

#[test]
fn double_mode_skips_missing_leading_page_without_skipping_surviving_pages() {
    let dir = temp_test_dir("double-missing-skip");
    let book_dir = dir.join("book");
    fs::create_dir_all(&book_dir).unwrap();
    // Pages 1, 2, 4 exist; page 3 vanished.
    for page_num in [1, 2, 4] {
        fs::write(book_dir.join(format!("{page_num}.jpg")), b"fixture").unwrap();
    }

    // LTR and RTL double modes both land on surviving page 4 (index 3)
    // rather than triggering the end-of-book edge action.
    for mode in [ViewMode::DoubleLeftToRight, ViewMode::DoubleRightToLeft] {
        for edge_action in [
            crate::core::state::EdgePageAction::Ask,
            crate::core::state::EdgePageAction::NextBook,
        ] {
            let (mut app, _ctx, _) = strip_test_app(&dir, "pair-book", 4, false);
            app.session.source = Some(Arc::new(FolderFileTestBook {
                dir: book_dir.clone(),
                id: "pair-book".to_owned(),
                count: 4,
            }));
            app.session.opened_path = Some(book_dir.clone());
            app.session.open_origin = Some(OpenOrigin::Folder);
            app.view_mode = mode;
            app.settings.image_edge_page_action = edge_action;
            app.next_page();
            assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(3));
            assert!(app.session.edge_prompt.is_none());
        }
    }

    // Consecutive missing pages (3 and 4 gone, 5 survives) still reach page 5.
    fs::remove_file(book_dir.join("4.jpg")).unwrap();
    fs::write(book_dir.join("5.jpg"), b"fixture").unwrap();
    let (mut app, _ctx, _) = strip_test_app(&dir, "pair-run", 5, false);
    app.session.source = Some(Arc::new(FolderFileTestBook {
        dir: book_dir.clone(),
        id: "pair-run".to_owned(),
        count: 5,
    }));
    app.session.opened_path = Some(book_dir.clone());
    app.session.open_origin = Some(OpenOrigin::Folder);
    app.view_mode = ViewMode::DoubleLeftToRight;
    app.next_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(4));

    // Backward from page 5 (index 4) when page 3 (index 2) is gone lands on page 2 (index 1).
    app.clear_pending_page_turns();
    app.session.current_page = 4;
    app.previous_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_edge_prompt_survives_the_click_that_opens_it() {
    let dir = temp_test_dir("edge-prompt-click");
    let (mut app, ctx, _) = strip_test_app(&dir, "prompt-book", 3, false);
    app.view_mode = ViewMode::Single;
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Ask;
    app.session.current_page = 2;

    click_viewer(&mut app, &ctx, NEXT_ARROW, 1.0, false);
    assert!(app.session.edge_prompt.is_some(), "closed by its own click");
    // Asking again keeps it, a click beside it closes it.
    click_viewer(&mut app, &ctx, NEXT_ARROW, 2.0, false);
    assert!(app.session.edge_prompt.is_some());
    click_viewer(&mut app, &ctx, egui::pos2(500.0, 100.0), 3.0, false);
    assert!(app.session.edge_prompt.is_none());
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_turn_back_undoes_the_turn_still_being_decoded() {
    let dir = temp_test_dir("turn-back-pending");
    let (mut app, _ctx, _) = strip_test_app(&dir, "undo-book", 100, false);
    app.view_mode = ViewMode::Single;
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;

    for page in [0, 50] {
        app.session.current_page = page;
        app.next_page();
        assert_eq!(
            app.session.pending_page_turn.map(|p| p.target),
            Some(page + 1)
        );
        app.previous_page();
        // Not the last page (the first page's edge action), nor page 49.
        assert!(app.session.pending_page_turn.is_none(), "from page {page}");
        assert!(app.session.queued_page_turns.is_none(), "from page {page}");
        assert_eq!(app.session.current_page, page);
    }

    // Against a jump it is one step back from the jump's page.
    app.jump_to_page(99, NavigationDirection::Forward);
    app.previous_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(98));
    // Without a pending turn the edge action still runs.
    app.clear_pending_page_turns();
    app.session.current_page = 0;
    app.previous_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(99));
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_ten_page_step_counts_from_the_page_still_being_decoded() {
    let dir = temp_test_dir("long-step-pending");
    let (mut app, _ctx, _) = strip_test_app(&dir, "step-book", 35, false);
    app.view_mode = ViewMode::Single;
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;
    let mut targets = Vec::new();
    for _ in 0..5 {
        app.move_pages(10);
        targets.push(app.session.pending_page_turn.map(|p| p.target));
    }
    // It stops at the last page: wrapping needs that page on screen first.
    assert_eq!(targets, [Some(10), Some(20), Some(30), Some(34), Some(34)]);
    assert!(app.session.queued_page_turns.is_none());

    // The other way starts from the page on screen, as before.
    app.session.pending_page_turn = None;
    app.session.current_page = 20;
    app.move_pages(10);
    app.move_pages(-10);
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(10));
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_end_of_a_two_page_book_keeps_the_pairs() {
    let dir = temp_test_dir("double-end");
    let (mut app, ctx, _) = strip_test_app(&dir, "double-book", 10, false);
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;
    for (mode, current, expected) in [
        (ViewMode::DoubleLeftToRight, 0, 8),
        (ViewMode::DoubleLeftToRight, 4, 8),
        // Pairs shifted by hand stay shifted.
        (ViewMode::DoubleRightToLeft, 3, 9),
        (ViewMode::Single, 0, 9),
    ] {
        app.view_mode = mode;
        app.clear_pending_page_turns();
        app.session.current_page = current;
        app.apply_command(&ctx, AppCommand::End);
        assert_eq!(
            app.session.pending_page_turn.map(|p| p.target),
            Some(expected),
            "{mode:?} from {current}"
        );
    }
    // Going back over the first pair wraps to the last pair.
    app.view_mode = ViewMode::DoubleLeftToRight;
    app.clear_pending_page_turns();
    app.session.current_page = 0;
    app.previous_page();
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(8));
    // Ten pages on stops at the last pair too, and from there it is a turn
    // past the end, which wraps here.
    for (current, expected) in [(4, 8), (3, 9), (8, 0)] {
        app.clear_pending_page_turns();
        app.session.current_page = current;
        app.move_pages(10);
        assert_eq!(
            app.session.pending_page_turn.map(|p| p.target),
            Some(expected),
            "ten pages from {current}"
        );
    }

    // A Smart pair at the end counts as the end as well.
    app.view_mode = ViewMode::SmartDoubleLeftToRight;
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Ask;
    app.clear_pending_page_turns();
    app.session.current_page = 8;
    for page in [8, 9] {
        let key = app.page_key_at(page, app.session.target_long_edge).unwrap();
        app.session.page_metrics.insert(
            key.page_id,
            PageMetrics {
                width: 700.0,
                height: 1000.0,
            },
        );
        app.session
            .decoded_pages
            .put(key, dummy_page(app.session.target_long_edge));
    }
    app.move_pages(10);
    assert!(app.session.edge_prompt.is_some());
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_first_zoom_step_starts_from_the_size_on_screen() {
    let dir = temp_test_dir("zoom-from-fit");
    let (mut app, ctx, _) = strip_test_app(&dir, "zoom-book", 3, false);
    app.view_mode = ViewMode::Single;
    app.fit_mode = FitMode::FitPage;
    // A page fitted at 36 %, after an older manual zoom of 200 %.
    app.session.painted_zoom = Some(0.36);
    app.session.manual_zoom = 2.0;
    assert_eq!(app.shown_zoom(), Some(0.36));
    app.apply_command(&ctx, AppCommand::Zoom(0.9));
    assert_eq!(app.fit_mode, FitMode::Manual);
    assert!((app.session.manual_zoom - 0.324).abs() < 1e-4);
    // From then on it is an ordinary manual zoom.
    app.apply_command(&ctx, AppCommand::ZoomFine(0.01));
    assert!((app.session.manual_zoom - 0.334).abs() < 1e-4);

    // Fitted below the smallest manual zoom: zooming out must not enlarge.
    app.fit_mode = FitMode::FitPage;
    app.session.painted_zoom = Some(0.05);
    app.apply_command(&ctx, AppCommand::Zoom(0.9));
    assert!((app.session.manual_zoom - 0.05).abs() < 1e-4);

    // The strip starts from its column, also from the top bar's buttons.
    app.view_mode = ViewMode::VerticalStrip;
    app.fit_mode = FitMode::FitWidth;
    app.session.page_metrics.insert(
        PageId(0),
        PageMetrics {
            width: 2000.0,
            height: 9000.0,
        },
    );
    app.note_strip_dims_changed();
    let shown = app.shown_zoom().expect("strip zoom");
    assert!((shown - 0.5).abs() < 1e-3, "{shown}");
    app.adjust_zoom(0.9);
    assert!((app.session.manual_zoom - 0.45).abs() < 1e-3);
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_pinch_zooms_toward_the_pointer_and_a_key_toward_the_middle() {
    let dir = temp_test_dir("zoom-anchor");
    let (mut app, ctx, _) = strip_test_app(&dir, "anchor-book", 3, false);
    app.view_mode = ViewMode::Single;
    app.fit_mode = FitMode::Manual;
    let detail_at = |app: &SuiSuiViewApp, pos: Pos2| {
        let spread = app.session.painted_spread.expect("a painted page");
        (pos - spread.min) / spread.size()
    };
    let corner = egui::pos2(300.0, 100.0);
    let moved = egui::Event::PointerMoved(corner);
    viewer_pass(&mut app, &ctx, vec![moved], 1.0, false);
    let before = detail_at(&app, corner);
    // Two steps in one pass still start from the page on screen.
    viewer_pass(&mut app, &ctx, vec![egui::Event::Zoom(1.21)], 1.1, false);
    assert!((app.session.manual_zoom - 1.21).abs() < 1e-3);
    assert!(app.session.pan != Vec2::ZERO);
    let after = detail_at(&app, corner);
    assert!((after - before).length() < 1e-3, "{before:?} {after:?}");

    let middle = VIEWER.center();
    let before = detail_at(&app, middle);
    app.apply_command(&ctx, AppCommand::Zoom(1.1));
    viewer_pass(&mut app, &ctx, vec![], 1.2, false);
    let after = detail_at(&app, middle);
    assert!((after - before).length() < 1e-3, "{before:?} {after:?}");
    assert!(app.session.zoom_from.is_none());
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_smart_spread_has_one_current_page_whichever_way_it_is_reached() {
    let dir = temp_test_dir("smart-current-page");
    let (mut app, _ctx, _) = strip_test_app(&dir, "smart-book", 10, false);
    app.view_mode = ViewMode::SmartDoubleLeftToRight;
    let metrics = PageMetrics {
        width: 700.0,
        height: 1000.0,
    };
    for index in 0..10 {
        let key = app
            .page_key_at(index, app.session.target_long_edge)
            .unwrap();
        app.session.page_metrics.insert(key.page_id, metrics);
        app.session
            .decoded_pages
            .put(key, dummy_page(app.session.target_long_edge));
    }

    app.next_page();
    app.next_page();
    assert_eq!(app.session.current_page, 4);
    app.next_page();
    app.previous_page();
    assert_eq!(app.spread_indices(), vec![4, 5]);
    assert_eq!(app.session.current_page, 4, "reached backwards");
    // Wrapping is a turn as well.
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;
    app.session.current_page = 0;
    app.previous_page();
    assert_eq!(app.session.current_page, 8);

    // A jump keeps the page that was asked for, also when sizes arrive.
    app.jump_to_page(5, NavigationDirection::Backward);
    app.settle_turned_spread_page();
    assert_eq!(app.session.current_page, 5);
    app.previous_page();
    assert_eq!(app.session.current_page, 2);

    // The neighbour's size is not known yet: settle once it is.
    app.jump_to_page(6, NavigationDirection::Forward);
    app.session.page_metrics.remove(&PageId(4));
    app.previous_page();
    assert_eq!(app.session.current_page, 5);
    app.session.page_metrics.insert(PageId(4), metrics);
    app.settle_turned_spread_page();
    assert_eq!(app.session.current_page, 4);

    // One page back from there re-pairs the grid, so it shows on screen.
    app.force_move_pages(-1);
    assert_eq!(app.spread_indices(), vec![3, 4]);
    assert_eq!(app.session.current_page, 3);

    // While the next page is still decoding, the pages on screen must not
    // pair up differently on their own.
    let target = app.session.target_long_edge;
    for index in [4, 5] {
        let key = app.page_key_at(index, target).unwrap();
        app.session.decoded_pages.pop(&key);
    }
    app.force_move_pages(1);
    assert!(app.session.pending_page_turn.is_some());
    assert_eq!(app.spread_indices(), vec![3, 4]);
    // Nor when the key is pressed again, or the turn is given up.
    app.force_move_pages(1);
    assert_eq!(app.spread_indices(), vec![3, 4]);
    assert!(app.session.queued_page_turns.is_none());
    app.clear_pending_page_turns();
    assert_eq!(app.session.smart_spread_phase, 1);
    assert_eq!(app.spread_indices(), vec![3, 4]);
    app.force_move_pages(1);
    // Taken back, everything is as it was.
    app.force_move_pages(-1);
    assert!(app.session.pending_page_turn.is_none());
    assert_eq!(app.spread_indices(), vec![3, 4]);
    app.force_move_pages(1);
    for index in [4, 5] {
        let key = app.page_key_at(index, target).unwrap();
        app.session.decoded_pages.put(key, dummy_page(target));
    }
    app.commit_pending_page_turn_if_ready();
    assert_eq!(app.spread_indices(), vec![4, 5]);
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

/// Turned to as soon as its first page was there, a pair used to show that
/// page alone and then move it aside for the second one.
#[test]
fn a_smart_turn_waits_until_the_size_of_both_pages_is_known() {
    let dir = temp_test_dir("smart-pair-wait");
    let (mut app, _ctx, _) = strip_test_app(&dir, "pair-book", 10, false);
    app.view_mode = ViewMode::SmartDoubleLeftToRight;
    let target = app.session.target_long_edge;
    let arrive = |app: &mut SuiSuiViewApp, index: usize| {
        let key = app.page_key_at(index, target).unwrap();
        app.session.page_metrics.insert(
            key.page_id,
            PageMetrics {
                width: 700.0,
                height: 1000.0,
            },
        );
        app.session.decoded_pages.put(key, dummy_page(target));
    };
    for index in [0, 1, 4] {
        arrive(&mut app, index);
    }
    app.jump_to_page(4, NavigationDirection::Forward);
    assert!(app.session.pending_page_turn.is_some());
    assert_eq!(app.session.current_page, 0);
    arrive(&mut app, 5);
    app.commit_pending_page_turn_if_ready();
    assert_eq!(app.session.current_page, 4);
    assert_eq!(app.spread_indices(), vec![4, 5]);

    // A second page that cannot be decoded must not hold the turn up.
    arrive(&mut app, 6);
    app.jump_to_page(6, NavigationDirection::Forward);
    assert!(app.session.pending_page_turn.is_some());
    let broken = app.page_key_at(7, target).unwrap();
    app.session.page_errors.insert(
        broken,
        crate::core::worker::PageError::Detail("broken".to_owned()),
    );
    app.commit_pending_page_turn_if_ready();
    assert_eq!(app.session.current_page, 6);
    assert_eq!(app.spread_indices(), vec![6]);
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

/// With fit width a tall page needs a larger decode than the page before
/// it. The turn waiting behind that page must not be lost to it.
#[test]
fn a_queued_turn_survives_a_page_that_changes_the_decode_size() {
    let dir = temp_test_dir("queued-new-size");
    let (mut app, ctx, _) = strip_test_app(&dir, "mixed-book", 10, false);
    app.view_mode = ViewMode::Single;
    for (page, height) in [(0, 1000.0), (1, 4000.0)] {
        app.session.page_metrics.insert(
            PageId(page),
            PageMetrics {
                width: 1000.0,
                height,
            },
        );
    }
    viewer_pass(&mut app, &ctx, Vec::new(), 1.0, false);
    let size = app.session.target_long_edge;
    app.next_page();
    app.next_page();
    let key = app.page_key_at(1, size).unwrap();
    app.session.decoded_pages.put(key, dummy_page(size));
    app.commit_pending_page_turn_if_ready();
    assert_eq!(app.session.current_page, 1);

    viewer_pass(&mut app, &ctx, Vec::new(), 1.1, false);
    assert_ne!(app.session.target_long_edge, size);
    app.drive_queued_page_turn_after_paint(&ctx);
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(2));
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn leaving_the_strip_for_two_pages_ends_its_scroll() {
    let dir = temp_test_dir("strip-to-double");
    let (mut app, ctx, _) = strip_test_app(&dir, "glide-book", 10, false);
    app.session.strip_scroll_pending_px = 300.0;
    app.session.strip_flick_pending_px = 50.0;
    let two_pages = AppCommand::SetDouble(ReadingDirection::LeftToRight);
    app.apply_command(&ctx, two_pages);
    assert_eq!(app.view_mode, ViewMode::DoubleLeftToRight);
    // A slideshow waits for as long as any of it is left.
    assert_eq!(app.session.strip_scroll_pending_px, 0.0);
    assert_eq!(app.session.strip_flick_pending_px, 0.0);

    // Asked for again, it leaves the turn being decoded alone.
    app.next_page();
    app.apply_command(&ctx, two_pages);
    assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(2));
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_last_page_opens_one_next_book_however_often_it_is_hit() {
    let dir = temp_test_dir("edge-next-book");
    let (mut app, _ctx, _) = strip_test_app(&dir, "edge-book", 3, false);
    app.view_mode = ViewMode::Single;
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::NextBook;
    app.session.current_page = 2;
    // The next book is loading; the finished one is still on screen.
    app.loader_pending = true;
    for _ in 0..5 {
        app.next_page();
    }
    assert!(!app.sibling_book_turn_reserved());
    // An explicit next-book command is still reserved.
    app.open_sibling_book(1);
    assert!(app.sibling_book_turn_reserved());
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn turning_on_at_the_end_never_leaves_a_book_that_asks() {
    let dir = temp_test_dir("edge-once-more");
    let (mut app, ctx, _) = strip_test_app(&dir, "end-book", 3, false);
    app.view_mode = ViewMode::Single;
    app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Ask;
    app.session.current_page = 2;
    app.next_page();
    assert!(app.session.edge_prompt.is_some());
    // However late the next turn comes.
    for _ in 0..2 {
        std::thread::sleep(std::time::Duration::from_millis(450));
        app.next_page();
        assert!(app.session.edge_prompt.is_some() && !app.loader_pending);
    }
    app.apply_command(&ctx, AppCommand::NextBook);
    assert!(app.loader_pending, "the next file is being opened");
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}
