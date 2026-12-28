use super::{
    adjacent_seed_matches_successor, prepare_seeded_first_page,
    should_skip_memory_aware_adjacent_seed, should_skip_memory_aware_adjacent_seed_source,
    AdjacentSeedCache, ADJACENT_SEED_LARGE_SOURCE_BYTES, ADJACENT_SEED_LARGE_SOURCE_LONG_EDGE,
};
use crate::app::opening::{OpenFailureAction, OpenOrigin};
use crate::app::runtime::{AppRuntime, StartupReveal};
use crate::app::SuiSuiViewApp;
use crate::core::source::{BookSource, SharedSource, SourceError};
use crate::core::state::StateStore;
use crate::core::worker::{DecodeOptions, NavigationDirection};
use image::{codecs::png::PngEncoder, ColorType, ImageEncoder};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn saved_fit_width_requires_a_larger_seed_than_inherited_fit_page() {
    let view = super::SeedTargetView {
        fit_mode: crate::core::state::FitMode::FitPage,
        manual_zoom: 1.0,
        page_viewport: egui::vec2(1600.0, 1000.0),
        pixels_per_point: 1.0,
    };
    let inherited = super::seed_target_long_edge_from_dimensions(4096, 6144, 2048, Some(view));
    let destination = super::seed_target_long_edge_from_dimensions(
        4096,
        6144,
        2048,
        Some(super::SeedTargetView {
            fit_mode: crate::core::state::FitMode::FitWidth,
            ..view
        }),
    );
    assert!(destination > inherited);
    assert_eq!(
        destination,
        super::target_long_edge_for_view(
            crate::core::state::FitMode::FitWidth,
            1.0,
            view.page_viewport,
            1.0,
            &[super::OriginalPageSize {
                width: 4096.0,
                height: 6144.0
            }],
        )
    );
}

#[test]
fn adjacent_seed_successor_match_requires_path_and_direction() {
    let current = Path::new("book-1.cbz");
    let successor = Path::new("book-2.cbz");

    assert!(adjacent_seed_matches_successor(
        current,
        successor,
        1,
        current,
        Some(successor),
        1,
    ));
    assert!(!adjacent_seed_matches_successor(
        current,
        Path::new("book-3.cbz"),
        1,
        current,
        Some(successor),
        1,
    ));
    assert!(!adjacent_seed_matches_successor(
        current,
        successor,
        -1,
        current,
        Some(successor),
        1,
    ));
}

#[test]
fn adjacent_seed_direction_match_keeps_existing_sibling_behavior() {
    assert!(adjacent_seed_matches_successor(
        Path::new("book-1.cbz"),
        Path::new("book-2.cbz"),
        1,
        Path::new("book-1.cbz"),
        None,
        1,
    ));
}

#[test]
fn memory_aware_adjacent_seed_skips_8192px_sources() {
    let bytes = png_bytes(ADJACENT_SEED_LARGE_SOURCE_LONG_EDGE, 1);

    assert!(should_skip_memory_aware_adjacent_seed(&bytes));
}

#[test]
fn memory_aware_adjacent_seed_keeps_smaller_sources() {
    let bytes = png_bytes(ADJACENT_SEED_LARGE_SOURCE_LONG_EDGE - 1, 1);

    assert!(!should_skip_memory_aware_adjacent_seed(&bytes));
}

#[test]
fn memory_aware_adjacent_seed_keeps_unknown_dimensions() {
    assert!(!should_skip_memory_aware_adjacent_seed(b"not an image"));
}

#[test]
fn memory_aware_adjacent_seed_skips_large_known_source_bytes() {
    let source = TestSource {
        byte_size: Some(ADJACENT_SEED_LARGE_SOURCE_BYTES),
        bytes: Vec::new(),
    };

    assert!(should_skip_memory_aware_adjacent_seed_source(&source, 0));
}

#[test]
fn memory_aware_adjacent_seed_keeps_large_bytes_with_smaller_dimensions() {
    let source = TestSource {
        byte_size: Some(ADJACENT_SEED_LARGE_SOURCE_BYTES),
        bytes: png_bytes(ADJACENT_SEED_LARGE_SOURCE_LONG_EDGE - 1, 1),
    };

    assert!(!should_skip_memory_aware_adjacent_seed_source(&source, 0));
}

#[test]
fn memory_aware_adjacent_seed_keeps_small_or_unknown_source_bytes() {
    let small = TestSource {
        byte_size: Some(ADJACENT_SEED_LARGE_SOURCE_BYTES - 1),
        bytes: Vec::new(),
    };
    let unknown = TestSource {
        byte_size: None,
        bytes: Vec::new(),
    };

    assert!(!should_skip_memory_aware_adjacent_seed_source(&small, 0));
    assert!(!should_skip_memory_aware_adjacent_seed_source(&unknown, 0));
}

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![0; width as usize * height as usize * 4];
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(&pixels, width, height, ColorType::Rgba8.into())
        .expect("test PNG should encode");
    bytes
}

struct TestSource {
    byte_size: Option<u64>,
    bytes: Vec<u8>,
}

impl BookSource for TestSource {
    fn title(&self) -> &str {
        "test"
    }

    fn source_path(&self) -> &Path {
        Path::new("test")
    }

    fn book_id(&self) -> &str {
        "test"
    }

    fn page_count(&self) -> usize {
        1
    }

    fn page_name(&self, _index: usize) -> Option<&str> {
        Some("page.png")
    }

    fn page_file_path(&self, _index: usize) -> Option<PathBuf> {
        None
    }

    fn page_byte_size(&self, _index: usize) -> Option<u64> {
        self.byte_size
    }

    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(self.bytes.clone())
    }

    fn read_page_prefix(&self, _index: usize, max_bytes: usize) -> Result<Vec<u8>, SourceError> {
        Ok(self.bytes[..self.bytes.len().min(max_bytes)].to_vec())
    }
}
static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

fn test_app() -> (SuiSuiViewApp, PathBuf) {
    let serial = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "suisuiview-adjacent-seed-test-{}-{serial}-{stamp}",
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

fn seeded_cache(base_path: PathBuf, path: PathBuf, source: SharedSource) -> AdjacentSeedCache {
    let decode = DecodeOptions::default();
    let target_long_edge = 1024;
    let seeded_page =
        prepare_seeded_first_page(source.as_ref(), 0, target_long_edge, decode, false, None)
            .expect("test seed should prepare");
    AdjacentSeedCache {
        base_path,
        path,
        direction: 1,
        origin: OpenOrigin::Folder,
        source,
        forced_page: None,
        target_long_edge,
        decode,
        seeded_page,
        seeded_followup_page: None,
    }
}

#[test]
fn the_book_after_a_deleted_archive_opens_from_its_seed() {
    let (mut app, dir) = test_app();
    let deleted = dir.join("book-1.cbz");
    let next = dir.join("book-2.cbz");
    let source: SharedSource = Arc::new(TestSource {
        byte_size: None,
        bytes: png_bytes(2, 2),
    });
    let mut cache = seeded_cache(deleted.clone(), next.clone(), source);
    cache.decode = app.decode_options();
    app.session.target_long_edge = cache.target_long_edge;
    app.adjacent_seed_cache.push(cache);

    // The delete has let go of the archive, so no book is open.
    assert!(app.session.source.is_none());
    let taken =
        app.take_adjacent_seed_for_successor(&deleted, &next, NavigationDirection::Forward, None);

    assert_eq!(taken.map(|cache| cache.path), Some(next));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

fn install_seeded_open(app: &mut SuiSuiViewApp, cache: AdjacentSeedCache) {
    let view_fallback = app.open_view_fallback();
    app.install_adjacent_seed_cache(
        cache,
        NavigationDirection::Forward,
        view_fallback,
        None,
        OpenFailureAction::KeepCurrent,
    );
}

fn drain_seeded_loader(app: &mut SuiSuiViewApp) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.drain_loader_events();
        if !app.seeded_loader.pending() {
            return;
        }
        assert!(Instant::now() < deadline, "seeded loader did not finish");
        std::thread::yield_now();
    }
}

struct PanickingBook {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl BookSource for PanickingBook {
    fn title(&self) -> &str {
        "panicking"
    }

    fn source_path(&self) -> &Path {
        &self.path
    }

    fn book_id(&self) -> &str {
        panic!("synthetic seeded loader failure")
    }

    fn page_count(&self) -> usize {
        1
    }

    fn page_name(&self, _index: usize) -> Option<&str> {
        Some("page.png")
    }

    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(self.bytes.clone())
    }
}

#[test]
fn seeded_loader_panic_clears_loading_and_reports_failure() {
    let (mut app, dir) = test_app();
    let base = dir.join("base.cbz");
    let path = dir.join("book.cbz");
    let source: SharedSource = Arc::new(PanickingBook {
        path: path.clone(),
        bytes: png_bytes(2, 2),
    });

    install_seeded_open(&mut app, seeded_cache(base, path.clone(), source));
    assert!(app.loader_pending);

    drain_seeded_loader(&mut app);

    assert!(!app.loader_pending);
    assert!(!app.seeded_loader.pending());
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
fn seeded_loader_ignores_stale_result() {
    let (mut app, dir) = test_app();
    let base = dir.join("base.cbz");
    let path = dir.join("book.cbz");
    let source: SharedSource = Arc::new(TestSource {
        byte_size: None,
        bytes: png_bytes(2, 2),
    });

    install_seeded_open(&mut app, seeded_cache(base, path, source));
    let opening_status = app.status.clone();
    app.loader_generation = app.loader_generation.wrapping_add(1);

    drain_seeded_loader(&mut app);

    assert!(app.loader_pending);
    assert_eq!(app.status, opening_status);
    assert!(app.session.source.is_none());

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn seeded_loader_ignores_stale_failure() {
    let (mut app, dir) = test_app();
    let base = dir.join("base.cbz");
    let path = dir.join("book.cbz");
    let source: SharedSource = Arc::new(PanickingBook {
        path: path.clone(),
        bytes: png_bytes(2, 2),
    });

    install_seeded_open(&mut app, seeded_cache(base, path, source));
    let opening_status = app.status.clone();
    app.loader_generation = app.loader_generation.wrapping_add(1);

    drain_seeded_loader(&mut app);

    assert!(app.loader_pending);
    assert_eq!(app.status, opening_status);
    assert!(app.session.source.is_none());

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
