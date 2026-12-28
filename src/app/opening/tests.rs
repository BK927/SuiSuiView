use super::{
    bookmark_page_missing_on_open, followup_seed_matches_installed_page,
    open_seed_target_long_edge, page_index_for_name, pending_bookmark_page,
    rebase_archive_page_bookmarks_on_open, remap_page_bookmarks_on_open, resolve_open_view,
    selected_open_page, startup_loader_event, startup_seed_target_long_edge, OpenFailureAction,
    OpenOrigin, OpenViewFallback, StartupOpen, ViewMode,
};
use crate::app::runtime::{AppRuntime, StartupReveal};
use crate::app::test_screen::Screen;
use crate::app::{PendingBookmarkJump, SuiSuiViewApp};
use crate::core::source::{BookSource, SharedSource, SourceError};
use crate::core::state::{
    BookRecordAdoption, FitMode, PreparedBookState, ReadingDirection, ReadingPosition, StateStore,
    WindowPlacement,
};
use crate::core::worker::{
    NavigationDirection, DEFAULT_TARGET_LONG_EDGE, MAX_TARGET_LONG_EDGE, MIN_TARGET_LONG_EDGE,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn manual_bookmark_path_rebase_runs_only_for_archives() {
    assert!(rebase_archive_page_bookmarks_on_open(OpenOrigin::ZipCbz));
    assert!(!rebase_archive_page_bookmarks_on_open(OpenOrigin::Folder));
    assert!(!rebase_archive_page_bookmarks_on_open(
        OpenOrigin::SingleImage
    ));
}

#[test]
fn manual_bookmark_name_remap_runs_for_folder_and_archive_sources() {
    assert!(remap_page_bookmarks_on_open(OpenOrigin::Folder));
    assert!(remap_page_bookmarks_on_open(OpenOrigin::ZipCbz));
    assert!(!remap_page_bookmarks_on_open(OpenOrigin::SingleImage));
}

#[test]
fn manual_bookmark_name_remap_resolves_reordered_pages_and_rejects_vanished_names() {
    let edited = TestSource::with_names(vec!["003.jpg", "001.jpg", "004.jpg"]);

    assert_eq!(page_index_for_name(&edited, "003.jpg"), Some(0));
    assert_eq!(page_index_for_name(&edited, "004.jpg"), Some(2));
    assert_eq!(page_index_for_name(&edited, "002.jpg"), None);
}

#[test]
fn speculative_followup_seed_requires_the_finalized_first_page() {
    assert!(followup_seed_matches_installed_page(Some(4), 4));
    assert!(!followup_seed_matches_installed_page(Some(4), 7));
    assert!(!followup_seed_matches_installed_page(None, 4));
}

#[test]
fn startup_seed_target_keeps_default_floor_for_normal_windows() {
    let placement = WindowPlacement {
        inner_size: Some([1280.0, 820.0]),
        outer_position: None,
        outer_position_px: None,
        normal_rect_px: None,
        maximized: false,
    };

    assert_eq!(
        startup_seed_target_long_edge(&placement),
        DEFAULT_TARGET_LONG_EDGE
    );
}

#[test]
fn startup_seed_target_uses_larger_floor_for_maximized_windows() {
    let placement = WindowPlacement {
        inner_size: Some([1280.0, 820.0]),
        outer_position: None,
        outer_position_px: None,
        normal_rect_px: None,
        maximized: true,
    };

    assert_eq!(startup_seed_target_long_edge(&placement), 2304);
}

#[test]
fn startup_seed_target_uses_default_without_stored_size() {
    let placement = WindowPlacement {
        inner_size: None,
        outer_position: None,
        outer_position_px: None,
        normal_rect_px: None,
        maximized: false,
    };

    assert_eq!(
        startup_seed_target_long_edge(&placement),
        DEFAULT_TARGET_LONG_EDGE
    );
}

#[test]
fn open_seed_target_uses_current_navigation_target() {
    assert_eq!(open_seed_target_long_edge(3072), 3072);
}

#[test]
fn open_seed_target_stays_in_navigation_range() {
    assert_eq!(open_seed_target_long_edge(512), MIN_TARGET_LONG_EDGE);
    assert_eq!(
        open_seed_target_long_edge(MAX_TARGET_LONG_EDGE + 2048),
        MAX_TARGET_LONG_EDGE
    );
}

#[test]
fn sibling_open_view_fallback_preserves_fit_width_without_saved_position() {
    let resolved = resolve_open_view(
        None,
        Some(OpenViewFallback {
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitWidth,
            manual_zoom: 1.75,
            view_mode: ViewMode::VerticalStrip,
        }),
        true,
    );

    assert_eq!(resolved.reading_direction, ReadingDirection::LeftToRight);
    assert_eq!(resolved.fit_mode, FitMode::FitWidth);
    assert_eq!(resolved.manual_zoom, 1.75);
    // A sibling book without its own record inherits the current mode.
    assert_eq!(resolved.view_mode, Some(ViewMode::VerticalStrip));
    assert_eq!(resolved.strip_offset_frac, None);
}

#[test]
fn saved_reading_position_wins_over_sibling_view_fallback() {
    let saved = ReadingPosition {
        last_page: 3,
        last_page_name: None,
        reading_direction: ReadingDirection::RightToLeft,
        fit_mode: FitMode::FitPage,
        manual_zoom: Some(1.25),
        view_mode: None,
        strip_offset_frac: None,
        smart_spread_phase: 0,
        updated_at: 10,
    };

    let resolved = resolve_open_view(
        Some(&saved),
        Some(OpenViewFallback {
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitWidth,
            manual_zoom: 2.0,
            view_mode: ViewMode::VerticalStrip,
        }),
        true,
    );

    assert_eq!(resolved.reading_direction, ReadingDirection::RightToLeft);
    assert_eq!(resolved.fit_mode, FitMode::FitPage);
    assert_eq!(resolved.manual_zoom, 1.25);
    // Saved position with no token wins; the fallback mode is ignored.
    assert_eq!(resolved.view_mode, None);
}

#[test]
fn direct_open_without_saved_position_keeps_default_view() {
    let resolved = resolve_open_view(None, None, true);

    assert_eq!(resolved.reading_direction, ReadingDirection::default());
    assert_eq!(resolved.fit_mode, FitMode::default());
    assert_eq!(resolved.manual_zoom, 1.0);
    assert_eq!(resolved.view_mode, None);
    assert_eq!(resolved.strip_offset_frac, None);
}

#[test]
fn saved_vertical_strip_position_resolves_mode_and_offset() {
    let saved = ReadingPosition {
        last_page: 4,
        last_page_name: None,
        reading_direction: ReadingDirection::LeftToRight,
        fit_mode: FitMode::FitWidth,
        manual_zoom: None,
        view_mode: Some("vertical_strip".to_owned()),
        strip_offset_frac: Some(0.42),
        smart_spread_phase: 0,
        updated_at: 7,
    };

    let resolved = resolve_open_view(Some(&saved), None, true);

    assert_eq!(resolved.view_mode, Some(ViewMode::VerticalStrip));
    assert_eq!(resolved.strip_offset_frac, Some(0.42));
}

#[test]
fn a_manual_view_without_its_zoom_opens_fitted() {
    let mut saved = reading_position(2, None);
    saved.fit_mode = FitMode::Manual;
    saved.manual_zoom = Some(2.5);

    let kept = resolve_open_view(Some(&saved), None, true);
    assert_eq!((kept.fit_mode, kept.manual_zoom), (FitMode::Manual, 2.5));
    let forgotten = resolve_open_view(Some(&saved), None, false);
    assert_eq!(forgotten.fit_mode, FitMode::default());

    saved.fit_mode = FitMode::FitWidth;
    let other = resolve_open_view(Some(&saved), None, false);
    assert_eq!(other.fit_mode, FitMode::FitWidth);
}

#[test]
fn saved_position_with_unknown_token_yields_no_mode() {
    let mut saved = reading_position(2, None);
    saved.view_mode = Some("webtoon".to_owned());

    let resolved = resolve_open_view(Some(&saved), None, true);

    assert_eq!(resolved.view_mode, None);
}

#[test]
fn selected_open_page_prefers_explicit_page_over_saved_position() {
    let source = TestSource::new(5);
    let saved = reading_position(3, None);

    assert_eq!(
        selected_open_page(&source, Some(1), None, Some(&saved), None),
        1
    );
}

#[test]
fn selected_open_page_clamps_explicit_page_to_page_count() {
    let source = TestSource::new(2);
    let saved = reading_position(0, None);

    assert_eq!(
        selected_open_page(&source, Some(9), None, Some(&saved), None),
        1
    );
}

#[test]
fn automatic_resume_follows_its_saved_page_name_after_reordering() {
    let edited = TestSource::with_names(vec!["003.jpg", "001.jpg", "002.jpg"]);
    let saved = reading_position(1, Some("002.jpg"));

    assert_eq!(
        selected_open_page(&edited, None, None, Some(&saved), None),
        2
    );
}

#[test]
fn manual_bookmark_jump_follows_page_name_across_an_archive_identity_change() {
    let edited = TestSource::with_names(vec!["003.jpg", "001.jpg", "004.jpg"]);
    let pending = PendingBookmarkJump {
        book_id: "old-archive-id".to_owned(),
        path: PathBuf::from("book.cbz"),
        page: 2,
        page_name: Some("003.jpg".to_owned()),
    };

    assert_eq!(pending_bookmark_page(&edited, &pending), Some(0));
}

#[test]
fn manual_bookmark_jump_does_not_apply_a_stale_number_to_another_identity() {
    let edited = TestSource::with_names(vec!["001.jpg", "004.jpg"]);
    let pending = PendingBookmarkJump {
        book_id: "old-archive-id".to_owned(),
        path: PathBuf::from("book.cbz"),
        page: 1,
        page_name: Some("vanished.jpg".to_owned()),
    };

    assert_eq!(pending_bookmark_page(&edited, &pending), None);
}

#[test]
fn manual_bookmark_jump_to_a_vanished_page_never_lands_on_its_old_index() {
    // Same identity (a refreshed snapshot keeps it): 002.jpg is gone and
    // 003.jpg now sits at its old index 1.
    let refreshed = TestSource::with_names(vec!["001.jpg", "003.jpg", "004.jpg"]);
    let pending = PendingBookmarkJump {
        book_id: refreshed.book_id().to_owned(),
        path: PathBuf::from("C:/books/folder"),
        page: 1,
        page_name: Some("002.jpg".to_owned()),
    };

    assert_eq!(pending_bookmark_page(&refreshed, &pending), None);
    assert_eq!(
        bookmark_page_missing_on_open(&refreshed, Some(&pending), Path::new("C:/books/folder")),
        Some("002.jpg")
    );
    // Only for the jump's own book, and only when the page is really gone.
    assert_eq!(
        bookmark_page_missing_on_open(&refreshed, Some(&pending), Path::new("C:/books/other")),
        None
    );
    let present = PendingBookmarkJump {
        page_name: Some("003.jpg".to_owned()),
        ..pending
    };
    assert_eq!(
        bookmark_page_missing_on_open(&refreshed, Some(&present), Path::new("C:/books/folder")),
        None
    );
    assert_eq!(pending_bookmark_page(&refreshed, &present), Some(1));
    let legacy = PendingBookmarkJump {
        page_name: None,
        ..present
    };
    assert_eq!(
        bookmark_page_missing_on_open(&refreshed, Some(&legacy), Path::new("C:/books/folder")),
        None
    );
    assert_eq!(
        bookmark_page_missing_on_open(&refreshed, None, Path::new("C:/books/folder")),
        None
    );
}

#[test]
fn legacy_manual_bookmark_number_remains_valid_for_the_same_identity() {
    let source = TestSource::new(3);
    let pending = PendingBookmarkJump {
        book_id: source.book_id().to_owned(),
        path: PathBuf::from("book.cbz"),
        page: 2,
        page_name: None,
    };

    assert_eq!(pending_bookmark_page(&source, &pending), Some(2));
}

#[test]
fn selected_open_page_keeps_bookmark_jump_before_forced_page() {
    let source = TestSource::with_names(vec!["001.jpg", "002.jpg", "003.jpg", "004.jpg"]);
    let saved = reading_position(0, Some("003.jpg"));

    assert_eq!(
        selected_open_page(&source, None, Some(1), Some(&saved), Some(3)),
        3
    );
}

#[test]
fn selected_open_page_keeps_forced_page_before_saved_position() {
    let source = TestSource::new(5);
    let saved = reading_position(4, None);

    assert_eq!(
        selected_open_page(&source, None, Some(2), Some(&saved), None),
        2
    );
}

#[test]
fn a_new_book_opened_into_a_running_strip_fills_its_width() {
    let (mut app, dir) = test_app(None);
    app.view_mode = ViewMode::VerticalStrip;
    app.fit_mode = FitMode::FitWidth;

    install(&mut app, None);
    assert_eq!(app.view_mode, ViewMode::VerticalStrip);
    assert_eq!(app.fit_mode, FitMode::FitWidth);

    // The width belongs to the strip and not to the pages.
    app.set_view_mode(ViewMode::Single);
    assert_eq!(app.fit_mode, FitMode::FitPage);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_new_book_keeps_the_direction_of_the_two_page_view() {
    let (mut app, dir) = test_app(None);
    app.view_mode = ViewMode::DoubleLeftToRight;
    app.reading_direction = ReadingDirection::LeftToRight;

    install(&mut app, None);
    assert_eq!(app.view_mode, ViewMode::DoubleLeftToRight);
    assert_eq!(app.reading_direction, ReadingDirection::LeftToRight);

    // A record decides, also one from before view modes were saved.
    let mut saved = reading_position(0, None);
    saved.reading_direction = ReadingDirection::RightToLeft;
    install(&mut app, Some(saved));
    assert_eq!(app.view_mode, ViewMode::DoubleRightToLeft);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn leaving_a_strip_resumed_from_its_record_shows_whole_pages() {
    let (mut app, dir) = test_app(None);
    let mut saved = reading_position(0, None);
    saved.fit_mode = FitMode::FitWidth;
    saved.view_mode = Some(ViewMode::VerticalStrip.token().to_owned());

    install(&mut app, Some(saved.clone()));
    assert_eq!(app.fit_mode, FitMode::FitWidth);
    app.set_view_mode(ViewMode::Single);
    assert_eq!(app.fit_mode, FitMode::FitPage);

    // Without a view mode the record's fit is the one of its pages.
    app.view_mode = ViewMode::VerticalStrip;
    saved.view_mode = None;
    install(&mut app, Some(saved));
    app.set_view_mode(ViewMode::Single);
    assert_eq!(app.fit_mode, FitMode::FitWidth);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_panic_in_the_startup_open_ends_in_a_failed_open() {
    let (event_tx, loader_rx) = crossbeam_channel::unbounded();
    let (mut app, dir) = test_app(Some(StartupOpen {
        loader_rx,
        generation: 1,
        origin: OpenOrigin::ZipCbz,
        started_at: Instant::now(),
    }));
    assert!(app.loader_pending);

    let event = startup_loader_event(dir.join("book.cbz"), 1, OpenOrigin::ZipCbz, |_| {
        panic!("synthetic startup open failure")
    });
    event_tx.send(event).unwrap();
    app.drain_loader_events();

    assert!(!app.loader_pending);
    assert!(app.status.contains("book.cbz"), "{}", app.status);
    assert!(app.session.source.is_none());

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_page_target_waits_for_the_maximized_window() {
    let (mut app, dir) = test_app(None);
    install(&mut app, None);
    app.session.target_long_edge = 2304;

    app.awaiting_maximized_reveal = true;
    paint_viewer(&mut app, egui::vec2(1280.0, 820.0));
    assert_eq!(app.session.target_long_edge, 2304);

    // Without the wait that a window still being resized gets.
    app.awaiting_maximized_reveal = false;
    paint_viewer(&mut app, egui::vec2(2560.0, 1384.0));
    assert_eq!(app.session.target_long_edge, 2560);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_open_stays_readable_in_the_empty_viewer() {
    let dir = test_dir();
    let mut screen = Screen::new(&dir);
    // The toast shows the same text for a while.
    screen.app.settings.show_toasts = false;
    let empty = screen.app.i18n().text("viewer.empty");

    screen
        .app
        .handle_open_failure("cannot open x".to_owned(), OpenFailureAction::KeepCurrent);
    screen.settle();
    assert!(screen.shows("cannot open x"));
    assert!(!screen.shows(&empty));

    screen.app.clear_local_book_state("closed");
    screen.settle();
    assert!(!screen.shows("cannot open x"));
    assert!(screen.shows(&empty));

    // An open book stays, and its failed successor is only announced.
    install(&mut screen.app, None);
    screen
        .app
        .handle_open_failure("cannot open y".to_owned(), OpenFailureAction::KeepCurrent);
    assert!(screen.app.open_failure.is_none());

    drop(screen);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_book_that_goes_away_leaves_its_reason() {
    let (mut app, dir) = test_app(None);
    install(&mut app, None);
    app.clear_local_book_state("gone");
    assert_eq!(app.toast, "gone");

    install(&mut app, None);
    app.handle_open_failure("bad".to_owned(), OpenFailureAction::ClearCurrent);
    assert!(app.session.source.is_none());
    assert_eq!(app.toast, "bad");
    assert_eq!(app.open_failure.as_deref(), Some("bad"));

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_folder_without_another_book_says_so() {
    let (mut app, dir) = test_app(None);
    let only = dir.join("books").join("one.cbz");
    write_cbz(&only);
    app.open_path(only.clone());
    wait_for_open(&mut app);
    assert_eq!(app.session.opened_path, Some(only));
    app.mark_current_book_visual_painted();

    app.open_sibling_book(1);
    wait_for_open(&mut app);
    assert_eq!(app.toast, app.i18n().text("status.no_sibling_book"));

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_book_passed_over_on_the_way_to_the_next_is_named() {
    let (mut app, dir) = test_app(None);
    let books = dir.join("books");
    write_cbz(&books.join("book-1.cbz"));
    std::fs::write(books.join("book-2.cbz"), b"not an archive").unwrap();
    // A folder that holds other books is passed over without a word.
    std::fs::create_dir(books.join("book-2 extras")).unwrap();
    write_cbz(&books.join("book-3.cbz"));

    app.open_sibling_async(books.join("book-1.cbz"), 1);
    wait_for_open(&mut app);

    assert_eq!(app.session.opened_path, Some(books.join("book-3.cbz")));
    assert!(app.toast.contains("book-2.cbz"), "{}", app.toast);
    assert!(!app.toast.contains("extras"), "{}", app.toast);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_single_images_bookmark_outlives_the_image_it_is_stored_under() {
    let (mut app, dir) = test_app(None);
    let images = dir.join("images");
    std::fs::create_dir_all(&images).unwrap();
    // The folder was opened with a.jpg, which has gone since.
    let stored = images.join("a.jpg");
    let bookmarked = images.join("b.jpg");
    std::fs::write(&bookmarked, b"x").unwrap();
    let jump = |app: &mut SuiSuiViewApp| {
        app.open_path_for_bookmark(
            stored.clone(),
            "folder".to_owned(),
            1,
            Some("b.jpg".to_owned()),
        );
        wait_for_open(app);
    };

    jump(&mut app);
    assert_eq!(app.session.opened_path.as_ref(), Some(&bookmarked));
    assert!(app.missing_bookmark_files.is_empty());

    // With its own image gone too, only this bookmark is marked.
    std::fs::remove_file(&bookmarked).unwrap();
    jump(&mut app);
    assert!(app.toast.contains("b.jpg"), "{}", app.toast);
    assert!(app.missing_bookmark_files.is_empty());
    assert!(app
        .missing_bookmark_pages
        .contains(&stored.to_string_lossy(), "b.jpg"));

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

fn test_dir() -> PathBuf {
    let serial = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "suisuiview-opening-test-{}-{serial}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn test_app(startup_open: Option<StartupOpen>) -> (SuiSuiViewApp, PathBuf) {
    let dir = test_dir();
    let app = SuiSuiViewApp::new(
        AppRuntime::new(egui::Context::default(), StartupReveal::HostManaged),
        StateStore::open_in(&dir),
        None,
        None,
        startup_open,
    );
    (app, dir)
}

/// Opens a book directly, with or without a record of it.
fn install(app: &mut SuiSuiViewApp, reading_position: Option<ReadingPosition>) {
    let source: SharedSource = Arc::new(TestSource::new(3));
    let path = source.source_path().to_path_buf();
    app.install_source(
        source,
        None,
        PreparedBookState {
            adoption: BookRecordAdoption::NotNeeded,
            reading_position,
            has_page_bookmarks: false,
            record_unavailable: false,
        },
        OpenOrigin::ZipCbz,
        path,
        None,
        NavigationDirection::Forward,
        None,
        None,
    );
}

fn paint_viewer(app: &mut SuiSuiViewApp, size: egui::Vec2) {
    let ctx = app.egui_ctx.clone();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };
    let _ = ctx.run(input, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| app.show_viewer(ui, ctx));
    });
}

fn wait_for_open(app: &mut SuiSuiViewApp) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.loader_pending {
        app.drain_source_task();
        app.drain_loader_events();
        assert!(Instant::now() < deadline, "the open did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn write_cbz(path: &Path) {
    use std::io::Write;

    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    zip.start_file("001.png", zip::write::SimpleFileOptions::default())
        .unwrap();
    // A book is known by its contents, so each gets its own.
    zip.write_all(path.to_string_lossy().as_bytes()).unwrap();
    zip.finish().unwrap();
}

fn reading_position(last_page: usize, last_page_name: Option<&str>) -> ReadingPosition {
    ReadingPosition {
        last_page,
        last_page_name: last_page_name.map(str::to_owned),
        reading_direction: ReadingDirection::default(),
        fit_mode: FitMode::default(),
        manual_zoom: None,
        view_mode: None,
        strip_offset_frac: None,
        smart_spread_phase: 0,
        updated_at: 0,
    }
}

struct TestSource {
    source_path: PathBuf,
    page_names: Vec<String>,
}

impl TestSource {
    fn new(page_count: usize) -> Self {
        Self::with_names(
            (0..page_count)
                .map(|index| format!("{index}.jpg"))
                .collect(),
        )
    }

    fn with_names(page_names: Vec<impl Into<String>>) -> Self {
        Self {
            source_path: PathBuf::from("book"),
            page_names: page_names.into_iter().map(Into::into).collect(),
        }
    }
}

impl BookSource for TestSource {
    fn title(&self) -> &str {
        "test"
    }

    fn source_path(&self) -> &Path {
        &self.source_path
    }

    fn book_id(&self) -> &str {
        "test"
    }

    fn page_count(&self) -> usize {
        self.page_names.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.page_names.get(index).map(String::as_str)
    }

    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(Vec::new())
    }
}
