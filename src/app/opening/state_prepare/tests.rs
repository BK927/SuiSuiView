use super::{PreparedSourceContext, SuiSuiViewApp};
use crate::app::opening::{OpenFailureAction, OpenOrigin};
use crate::app::runtime::{AppRuntime, StartupReveal};
use crate::core::source::{BookSource, SharedSource, SourceError};
use crate::core::state::StateStore;
use crate::core::worker::NavigationDirection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

fn test_app() -> (SuiSuiViewApp, PathBuf) {
    let serial = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "suisuiview-state-prepare-test-{}-{serial}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = egui::Context::default();
    let app = SuiSuiViewApp::new(
        AppRuntime::new(ctx, StartupReveal::HostManaged),
        StateStore::open_in(&dir),
        None,
        None,
        None,
    );
    (app, dir)
}

fn retry_context(path: PathBuf) -> PreparedSourceContext {
    PreparedSourceContext {
        path,
        origin: OpenOrigin::Folder,
        initial_direction: NavigationDirection::Forward,
        view_fallback: None,
        explicit_page: None,
        failure_action: OpenFailureAction::KeepCurrent,
        seeded_page: None,
        seeded_followup_page: None,
        discovery_attempt: 1,
    }
}

fn drain_retry_loader(app: &mut SuiSuiViewApp) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.drain_loader_events();
        if !app.retry_loader.pending() {
            return;
        }
        assert!(Instant::now() < deadline, "retry loader did not finish");
        std::thread::yield_now();
    }
}

struct PanickingBook {
    path: PathBuf,
}

impl BookSource for PanickingBook {
    fn title(&self) -> &str {
        "panicking"
    }

    fn source_path(&self) -> &Path {
        &self.path
    }

    fn book_id(&self) -> &str {
        panic!("synthetic retry loader failure")
    }

    fn page_count(&self) -> usize {
        1
    }

    fn page_name(&self, _index: usize) -> Option<&str> {
        Some("page.png")
    }

    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(Vec::new())
    }
}

struct WorkingBook {
    path: PathBuf,
}

impl BookSource for WorkingBook {
    fn title(&self) -> &str {
        "working"
    }

    fn source_path(&self) -> &Path {
        &self.path
    }

    fn book_id(&self) -> &str {
        "working-retry-book"
    }

    fn page_count(&self) -> usize {
        1
    }

    fn page_name(&self, _index: usize) -> Option<&str> {
        Some("page.png")
    }

    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(Vec::new())
    }
}

#[test]
fn retry_loader_panic_clears_loading_and_reports_failure() {
    let (mut app, dir) = test_app();
    let path = dir.join("book.cbz");
    let source: SharedSource = Arc::new(PanickingBook { path: path.clone() });

    app.retry_prepared_source_open(source, None, retry_context(path.clone()));
    assert!(app.loader_pending);

    drain_retry_loader(&mut app);

    assert!(!app.loader_pending);
    assert!(!app.retry_loader.pending());
    let expected = app.i18n().with_vars(
        "status.open_failed",
        &[
            ("path", path.display().to_string()),
            ("error", "Background read stopped unexpectedly".to_owned()),
        ],
    );
    assert_eq!(app.status, expected);
    assert!(app.session.source.is_none());

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn retry_loader_ignores_stale_result() {
    let (mut app, dir) = test_app();
    let path = dir.join("book.cbz");
    let source: SharedSource = Arc::new(WorkingBook { path: path.clone() });

    app.retry_prepared_source_open(source, None, retry_context(path));
    let opening_status = app.status.clone();
    app.loader_generation = app.loader_generation.wrapping_add(1);

    drain_retry_loader(&mut app);

    assert!(app.loader_pending);
    assert_eq!(app.status, opening_status);
    assert!(app.session.source.is_none());

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn retry_loader_ignores_stale_failure() {
    let (mut app, dir) = test_app();
    let path = dir.join("book.cbz");
    let source: SharedSource = Arc::new(PanickingBook { path: path.clone() });

    app.retry_prepared_source_open(source, None, retry_context(path));
    let opening_status = app.status.clone();
    app.loader_generation = app.loader_generation.wrapping_add(1);

    drain_retry_loader(&mut app);

    assert!(app.loader_pending);
    assert_eq!(app.status, opening_status);
    assert!(app.session.source.is_none());

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

struct IdentifiedBook {
    path: PathBuf,
    id: &'static str,
}

impl BookSource for IdentifiedBook {
    fn title(&self) -> &str {
        self.id
    }

    fn source_path(&self) -> &Path {
        &self.path
    }

    fn book_id(&self) -> &str {
        self.id
    }

    fn page_count(&self) -> usize {
        10
    }

    fn page_name(&self, _index: usize) -> Option<&str> {
        Some("page.png")
    }

    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(Vec::new())
    }
}

fn save_position(app: &mut SuiSuiViewApp, book_id: &str, path: &Path, page: usize) {
    use crate::core::state::{BookRecordInput, FitMode, ReadingDirection};
    app.store
        .upsert_book_record(BookRecordInput {
            book_id,
            title: "Book",
            last_page: page,
            last_page_name: None,
            total_pages: 10,
            path,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
}

fn open_identified(app: &mut SuiSuiViewApp, id: &'static str, path: &Path, origin: OpenOrigin) {
    let source: SharedSource = Arc::new(IdentifiedBook {
        path: path.to_path_buf(),
        id,
    });
    let prepared = super::prepare_source_open(&app.store, source, None, origin, path, true);
    app.finish_prepared_source_open(
        prepared,
        PreparedSourceContext {
            origin,
            ..retry_context(path.to_path_buf())
        },
    );
}

#[test]
fn a_replaced_archive_is_a_new_book_unless_the_reader_wants_it_continued() {
    for (origin, continue_replaced, expected) in [
        (OpenOrigin::ZipCbz, false, 0),
        (OpenOrigin::ZipCbz, true, 7),
        // A folder changes its identity whenever an image is added or deleted.
        (OpenOrigin::Folder, false, 7),
    ] {
        let (mut app, dir) = test_app();
        let mut settings = app.store.settings().clone();
        settings.continue_replaced_archive = continue_replaced;
        app.store.update_settings(settings).unwrap();
        let path = dir.join("1.zip");
        save_position(&mut app, "book:old", &path, 7);

        open_identified(&mut app, "book:new", &path, origin);
        assert_eq!(app.session.current_page, expected, "{continue_replaced}");
        // Either way the old contents keep or hand over their record whole.
        assert_eq!(
            app.store.book_record("book:old").map(|book| book.last_page),
            (expected == 0).then_some(7)
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_book_opens_without_its_history_and_does_not_overwrite_it() {
    let (mut app, dir) = test_app();
    let path = dir.join("book.cbz");
    save_position(&mut app, "book:kept", &path, 7);
    let source: SharedSource = Arc::new(IdentifiedBook {
        path: path.clone(),
        id: "book:kept",
    });
    app.finish_prepared_source_open(
        super::PreparedSourceOpen {
            source,
            forced_page: None,
            adoption_hint: Err("the database is damaged".to_owned()),
            speculative_reading_position: None,
        },
        PreparedSourceContext {
            origin: OpenOrigin::ZipCbz,
            // The retries are over.
            discovery_attempt: super::MAX_BOOK_DISCOVERY_ATTEMPTS,
            ..retry_context(path.clone())
        },
    );
    assert_eq!(app.session.book_id.as_deref(), Some("book:kept"));
    assert_eq!(app.session.current_page, 0);

    app.session.current_page = 2;
    app.persist_reading_position();
    app.flush_deferred_state_save();
    assert_eq!(app.store.book_record("book:kept").unwrap().last_page, 7);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
