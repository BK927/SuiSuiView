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
