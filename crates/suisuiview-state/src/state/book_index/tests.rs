use super::*;
use crate::state::{
    BookRecord, BookRecordAdoption, BookRecordAdoptionHint, BookRecordInput, FitMode, PageBookmark,
    PersistedState, ReadingDirection, StateStore,
};
use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn unique_base(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join("suisuiview-tests").join(format!(
        "book-index-{label}-{stamp}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn store_at(base: &Path) -> StateStore {
    StateStore {
        path: base.join("state.json"),
        books_dir: base.join("books"),
        state: PersistedState::default(),
        pending_books: BTreeMap::new(),
        state_dirty: false,
        books: Default::default(),
        shared_index: Default::default(),
    }
}

#[test]
fn bookmark_index_rebuilds_from_corrupt_file_and_tracks_mutations() {
    let base = unique_base("corrupt-and-mutate");
    let mut store = store_at(&base);
    let path = Path::new("C:/synthetic/indexed-book.cbz");
    store
        .ensure_book_record_shell("zip:idx-1", "Indexed Book", 50)
        .unwrap();
    store
        .upsert_page_bookmark("zip:idx-1", path, 5, "Page 6", Some("006.jpg".into()))
        .unwrap();

    let entries = store.fork_for_background().try_all_page_bookmarks().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].bookmark.page, 5);
    assert!(bookmark_index_path(&store.books_dir).is_file());

    // Corrupt disk index and open a brand-new store: rebuild must recover cleanly.
    fs::write(bookmark_index_path(&store.books_dir), b"{ corrupt!").unwrap();
    let fresh = store_at(&base);
    let recovered = fresh.try_all_page_bookmarks().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].book_id, "zip:idx-1");

    // Clear removes entries and keeps index in sync.
    assert_eq!(store.clear_all_page_bookmarks().unwrap(), 1);
    assert!(store
        .fork_for_background()
        .try_all_page_bookmarks()
        .unwrap()
        .is_empty());
    let _ = fs::remove_dir_all(base);
}

#[test]
fn path_index_finds_adoption_candidate_and_updates_after_rekey() {
    let base = unique_base("path-index-rekey");
    let mut store = store_at(&base);
    let folder = Path::new("C:/synthetic/my-manga-folder");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder-v2:old",
            title: "Manga",
            last_page: 12,
            last_page_name: Some("013.jpg"),
            total_pages: 40,
            path: folder,
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    let bg = store.fork_for_background();
    let hint = bg
        .discover_book_record_adoption("folder-v3:new", folder)
        .unwrap();
    assert!(matches!(
        hint,
        BookRecordAdoptionHint::Candidate { ref book_id, .. } if book_id == "folder-v2:old"
    ));
    let prepared = store
        .prepare_book_for_open_from_hint("folder-v3:new", folder, true, hint)
        .unwrap();
    assert_eq!(prepared.adoption, BookRecordAdoption::Adopted);
    assert!(!prepared.has_page_bookmarks);

    // Fresh open of an unrelated path should return NotFound via the warm path index.
    let other = Path::new("C:/synthetic/brand-new-folder");
    let miss = store
        .fork_for_background()
        .discover_book_record_adoption("folder-v3:other", other)
        .unwrap();
    assert!(matches!(miss, BookRecordAdoptionHint::NotFound { .. }));
    let _ = fs::remove_dir_all(base);
}

#[test]
#[ignore = "synthetic release benchmark for indexed bookmarks, path adoption, and recent books"]
fn synthetic_indexed_bookmark_and_adoption_benchmark() {
    const TOTAL_BOOKS: usize = 2_000;
    const BOOKMARKED_BOOKS: usize = 30;
    const ADOPTION_LOOKUPS: usize = 50;

    let base = unique_base("bench-2000");
    let books_dir = base.join("books");
    fs::create_dir_all(&books_dir).unwrap();
    for index in 0..TOTAL_BOOKS {
        let mut record = BookRecord {
            book_id: format!("synthetic:{index:08x}"),
            title: format!("Synthetic Book {index}"),
            last_page: index % 200,
            last_page_name: None,
            total_pages: 200,
            known_paths: vec![format!("C:/synthetic/library/book-{index:04}.cbz")],
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
            path_positions: BTreeMap::new(),
            page_bookmarks: Vec::new(),
            upscale_probe: None,
            updated_at: (index as u64) + 1,
        };
        if index < BOOKMARKED_BOOKS {
            record.page_bookmarks.push(PageBookmark {
                page: index % 40,
                source_path: format!("C:/synthetic/library/book-{index:04}.cbz"),
                title: format!("Mark {index}"),
                page_name: Some(format!("{index:03}.jpg")),
                pinned: false,
                created_at: 100,
                updated_at: 100 + index as u64,
            });
        }
        let text = serde_json::to_string(&record).unwrap();
        fs::write(books_dir.join(format!("synthetic_{index:08x}.json")), text).unwrap();
    }

    // Cold first build (reads 2,000 raw files once and writes indexes)
    let store = store_at(&base);
    let t_cold_bm = Instant::now();
    let cold_bm = store
        .fork_for_background()
        .try_all_page_bookmarks()
        .unwrap();
    let cold_bm_ms = t_cold_bm.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cold_bm.len(), BOOKMARKED_BOOKS);

    // Warm in-memory hit (fork_for_background shares SharedBookCatalogIndex)
    let t_warm_mem_bm = Instant::now();
    let warm_bm = black_box(
        store
            .fork_for_background()
            .try_all_page_bookmarks()
            .unwrap(),
    );
    let warm_mem_bm_ms = t_warm_mem_bm.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(warm_bm.len(), BOOKMARKED_BOOKS);

    // Fresh process reading from persisted bookmark-index.json
    let fresh_proc = store_at(&base);
    let t_disk_idx_bm = Instant::now();
    let disk_bm = black_box(
        fresh_proc
            .fork_for_background()
            .try_all_page_bookmarks()
            .unwrap(),
    );
    let disk_idx_bm_ms = t_disk_idx_bm.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(disk_bm.len(), BOOKMARKED_BOOKS);

    // Cold path index build on 1st new book, then 50 rapid new-book adoption lookups
    let t_cold_adopt = Instant::now();
    let h0 = store
        .fork_for_background()
        .discover_book_record_adoption("zip:brand-new-0", Path::new("C:/synthetic/new/0.cbz"))
        .unwrap();
    let cold_adopt_ms = t_cold_adopt.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(h0, BookRecordAdoptionHint::NotFound { .. }));

    let t_50_adopt = Instant::now();
    for i in 1..=ADOPTION_LOOKUPS {
        let p = format!("C:/synthetic/new/{i}.cbz");
        let id = format!("zip:brand-new-{i}");
        let h = black_box(
            store
                .fork_for_background()
                .discover_book_record_adoption(&id, Path::new(&p))
                .unwrap(),
        );
        assert!(matches!(h, BookRecordAdoptionHint::NotFound { .. }));
    }
    let warm_50_adopt_ms = t_50_adopt.elapsed().as_secs_f64() * 1000.0;

    // Fresh process disk path-index load
    let t_disk_adopt = Instant::now();
    let hd = black_box(
        fresh_proc
            .fork_for_background()
            .discover_book_record_adoption("zip:brand-new-x", Path::new("C:/synthetic/new/x.cbz"))
            .unwrap(),
    );
    let disk_adopt_ms = t_disk_adopt.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(hd, BookRecordAdoptionHint::NotFound { .. }));

    // Recent books (cold build -> warm disk index)
    let t_cold_recent = Instant::now();
    let r0 = store.recent_books(8);
    let cold_recent_ms = t_cold_recent.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(r0.len(), 8);

    let t_disk_recent = Instant::now();
    let r1 = black_box(fresh_proc.recent_books(8));
    let disk_recent_ms = t_disk_recent.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(r1.len(), 8);

    println!(
        "{}",
        serde_json::json!({
            "benchmark": "synthetic_indexed_bookmark_and_adoption",
            "total_books": TOTAL_BOOKS,
            "bookmarked_books": BOOKMARKED_BOOKS,
            "cold_bookmark_build_ms": (cold_bm_ms * 100.0).round() / 100.0,
            "warm_mem_bookmark_ms": (warm_mem_bm_ms * 1000.0).round() / 1000.0,
            "disk_index_bookmark_ms": (disk_idx_bm_ms * 100.0).round() / 100.0,
            "cold_adoption_build_ms": (cold_adopt_ms * 100.0).round() / 100.0,
            "warm_50_new_book_adoptions_ms": (warm_50_adopt_ms * 100.0).round() / 100.0,
            "disk_index_adoption_ms": (disk_adopt_ms * 100.0).round() / 100.0,
            "cold_recent_build_ms": (cold_recent_ms * 100.0).round() / 100.0,
            "disk_index_recent_8_ms": (disk_recent_ms * 100.0).round() / 100.0,
        })
    );
    let _ = fs::remove_dir_all(base);
}

/// Startup and open-path costs at a 10,000-book library: the store load, the
/// first recent-books and bookmark-count questions, and the background
/// discovery plus UI finalization that every book open runs.
#[test]
#[ignore = "synthetic release benchmark for a 10k-book startup load and open-path lookup"]
fn synthetic_10k_startup_and_open_path_benchmark() {
    const TOTAL_BOOKS: usize = 10_000;
    const LOOKUPS: usize = 50;

    let base = unique_base("bench-10k");
    write_synthetic_json_profile(&base, TOTAL_BOOKS);

    let t_load = Instant::now();
    let store = black_box(bench_store_load(&base));
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

    let t_recent = Instant::now();
    let recent = black_box(store.recent_books(8));
    let first_recent_ms = t_recent.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(recent.len(), 8);

    let t_count = Instant::now();
    let count = black_box(store.all_page_bookmark_count());
    let first_bookmark_count_ms = t_count.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(count, TOTAL_BOOKS / 20 * 2);

    let mut store = store;
    let open = |store: &mut StateStore, index: usize| {
        let book_id = format!("synthetic:{index:08x}");
        let path = synthetic_book_path(index);
        let hint = store
            .fork_for_background()
            .discover_book_record_adoption(&book_id, Path::new(&path))
            .unwrap();
        let prepared = store
            .prepare_book_for_open_from_hint(&book_id, Path::new(&path), false, hint)
            .unwrap();
        black_box(prepared)
    };

    let t_first_open = Instant::now();
    let first = open(&mut store, 1);
    let first_open_ms = t_first_open.elapsed().as_secs_f64() * 1000.0;
    assert!(first.reading_position.is_some());

    let mut samples = Vec::with_capacity(LOOKUPS);
    for lookup in 0..LOOKUPS {
        let index = (lookup * 7919) % TOTAL_BOOKS;
        let started = Instant::now();
        let prepared = open(&mut store, index);
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
        assert!(prepared.reading_position.is_some());
    }
    samples.sort_by(f64::total_cmp);

    let t_new = Instant::now();
    let hint = store
        .fork_for_background()
        .discover_book_record_adoption("zip:not-in-library", Path::new("C:/synthetic/new.cbz"))
        .unwrap();
    let new_book_discovery_ms = t_new.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(hint, BookRecordAdoptionHint::NotFound { .. }));

    // A later session of the same profile: whatever the first session built
    // on disk is already there.
    drop(store);
    let t_second_load = Instant::now();
    let second = black_box(bench_store_load(&base));
    let second_load_ms = t_second_load.elapsed().as_secs_f64() * 1000.0;
    let t_second_recent = Instant::now();
    assert_eq!(black_box(second.recent_books(8)).len(), 8);
    let second_recent_ms = t_second_recent.elapsed().as_secs_f64() * 1000.0;
    let t_second_count = Instant::now();
    assert_eq!(
        black_box(second.all_page_bookmark_count()),
        TOTAL_BOOKS / 20 * 2
    );
    let second_count_ms = t_second_count.elapsed().as_secs_f64() * 1000.0;
    let t_second_new = Instant::now();
    let hint = second
        .fork_for_background()
        .discover_book_record_adoption("zip:not-in-library-2", Path::new("C:/synthetic/new2.cbz"))
        .unwrap();
    let second_new_ms = t_second_new.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(hint, BookRecordAdoptionHint::NotFound { .. }));

    let round = |value: f64| (value * 1000.0).round() / 1000.0;
    println!(
        "{}",
        serde_json::json!({
            "benchmark": "synthetic_10k_startup_and_open_path",
            "total_books": TOTAL_BOOKS,
            "second_session_load_ms": round(second_load_ms),
            "second_session_recent_8_ms": round(second_recent_ms),
            "second_session_bookmark_count_ms": round(second_count_ms),
            "second_session_new_book_discovery_ms": round(second_new_ms),
            "store_load_ms": round(load_ms),
            "first_recent_8_ms": round(first_recent_ms),
            "first_bookmark_count_ms": round(first_bookmark_count_ms),
            "first_open_lookup_ms": round(first_open_ms),
            "warm_open_lookup_median_ms": round(samples[samples.len() / 2]),
            "warm_open_lookup_max_ms": round(samples[samples.len() - 1]),
            "new_book_discovery_ms": round(new_book_discovery_ms),
        })
    );
    let _ = fs::remove_dir_all(base);
}

fn synthetic_book_path(index: usize) -> String {
    format!(
        "C:/synthetic/library/series-{:03}/book-{index:05}.cbz",
        index % 300
    )
}

/// A 1.0-format profile: `state.json` plus one `books/<id>.json` per book,
/// with a resume position each and two bookmarks on every twentieth book.
fn write_synthetic_json_profile(base: &Path, total: usize) {
    let books_dir = base.join("books");
    fs::create_dir_all(&books_dir).unwrap();
    fs::write(
        base.join("state.json"),
        serde_json::to_string_pretty(&PersistedState::default()).unwrap(),
    )
    .unwrap();
    for index in 0..total {
        let path = synthetic_book_path(index);
        let position = crate::state::ReadingPosition {
            last_page: index % 200,
            last_page_name: Some(format!("{:03}.jpg", index % 200)),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
            updated_at: index as u64 + 1,
        };
        let mut record = BookRecord {
            book_id: format!("synthetic:{index:08x}"),
            title: format!("Synthetic Book {index}"),
            last_page: index % 200,
            last_page_name: position.last_page_name.clone(),
            total_pages: 200,
            known_paths: vec![path.clone()],
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
            path_positions: BTreeMap::from([(path.clone(), position)]),
            page_bookmarks: Vec::new(),
            upscale_probe: None,
            updated_at: index as u64 + 1,
        };
        if index % 20 == 0 {
            for page in [3, 9] {
                record.page_bookmarks.push(PageBookmark {
                    page,
                    source_path: path.clone(),
                    title: format!("Mark {index}/{page}"),
                    page_name: Some(format!("{page:03}.jpg")),
                    pinned: false,
                    created_at: 100,
                    updated_at: 100 + index as u64,
                });
            }
        }
        let text = serde_json::to_string_pretty(&record).unwrap();
        fs::write(
            book_record_path_for_bench(&books_dir, &record.book_id),
            text,
        )
        .unwrap();
    }
}

fn book_record_path_for_bench(books_dir: &Path, book_id: &str) -> PathBuf {
    crate::state::persistence::book_record_path(books_dir, book_id)
}

fn bench_store_load(base: &Path) -> StateStore {
    let mut store = store_at(base);
    store.state = crate::state::tolerant::parse_persisted_state(
        &fs::read_to_string(base.join("state.json")).unwrap(),
    )
    .unwrap();
    store
}
