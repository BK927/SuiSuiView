//! Release-only synthetic benchmarks for the stored library. Each one starts
//! from a 1.0-format profile on disk, so the first store also measures the
//! one-time import. Run with
//! `cargo test --release -p suisuiview-state --lib synthetic_ -- --ignored --nocapture --test-threads=1`.

use crate::state::{
    BookRecord, BookRecordAdoptionHint, FitMode, PageBookmark, PersistedState, ReadingDirection,
    ReadingPosition, StateStore,
};
use std::collections::BTreeMap;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const BENCHMARK_SAMPLES: usize = 21;

fn unique_base(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join("suisuiview-tests").join(format!(
        "storage-bench-{label}-{stamp}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn simple_record(index: usize, path: String) -> BookRecord {
    BookRecord {
        book_id: format!("synthetic:{index:08x}"),
        title: format!("Synthetic Book {index}"),
        last_page: index % 200,
        last_page_name: None,
        total_pages: 200,
        known_paths: vec![path],
        reading_direction: ReadingDirection::RightToLeft,
        fit_mode: FitMode::FitPage,
        manual_zoom: None,
        view_mode: None,
        strip_offset_frac: None,
        smart_spread_phase: 0,
        path_positions: BTreeMap::new(),
        page_bookmarks: Vec::new(),
        upscale_probe: None,
        updated_at: index as u64 + 1,
    }
}

/// Writes `records` as a 1.0 profile: `state.json` and `books/<id>.json`.
fn write_json_profile(base: &Path, records: impl IntoIterator<Item = BookRecord>) {
    let books_dir = base.join("books");
    fs::create_dir_all(&books_dir).unwrap();
    fs::write(
        base.join("state.json"),
        serde_json::to_string_pretty(&PersistedState::default()).unwrap(),
    )
    .unwrap();
    for record in records {
        let stem = super::legacy::book_file_stem(&record.book_id);
        fs::write(
            books_dir.join(format!("{stem}.json")),
            serde_json::to_string_pretty(&record).unwrap(),
        )
        .unwrap();
    }
}

fn percentiles(mut samples_us: Vec<u128>) -> serde_json::Value {
    samples_us.sort_unstable();
    let p95_index = (samples_us.len() * 95 / 100).min(samples_us.len() - 1);
    serde_json::json!({
        "median_us": samples_us[samples_us.len() / 2],
        "p95_us": samples_us[p95_index],
        "max_us": samples_us[samples_us.len() - 1],
    })
}

#[test]
#[ignore = "release-only synthetic performance probe; run explicitly with --ignored"]
fn synthetic_book_record_catalog_benchmark() {
    const RECORDS: usize = 1_000;
    let base = unique_base("catalog");
    write_json_profile(
        &base,
        (0..RECORDS)
            .map(|index| simple_record(index, format!("C:/synthetic/books/{index:08x}.cbz"))),
    );
    drop(StateStore::open_in(&base));

    let mut samples_us = Vec::with_capacity(BENCHMARK_SAMPLES);
    for _ in 0..BENCHMARK_SAMPLES {
        let store = StateStore::open_in(&base);
        let started = Instant::now();
        let records = black_box(store.load_all_book_records());
        samples_us.push(started.elapsed().as_micros());
        assert_eq!(records.len(), RECORDS);
    }
    let mut report = percentiles(samples_us);
    report["benchmark"] = "synthetic_book_record_catalog".into();
    report["records"] = RECORDS.into();
    report["samples"] = BENCHMARK_SAMPLES.into();
    println!("{report}");
    let _ = fs::remove_dir_all(base);
}

/// The same whole-library question asked again on an already-warm store, once
/// per frame for as long as the bookmark popover is open.
#[test]
#[ignore = "release-only synthetic performance probe; run explicitly with --ignored"]
fn synthetic_warm_bookmark_count_benchmark() {
    const RECORDS: usize = 1_000;
    let base = unique_base("bookmark-count");
    write_json_profile(
        &base,
        (0..RECORDS).map(|index| {
            let path = format!("C:/synthetic/books/{index:08x}.cbz");
            let mut record = simple_record(index, path.clone());
            record.page_bookmarks = vec![PageBookmark {
                page: index % 200,
                source_path: path,
                title: format!("Synthetic bookmark {index}"),
                page_name: Some(format!("chapter/page-{index:04}.jpg")),
                pinned: false,
                created_at: index as u64,
                updated_at: index as u64,
            }];
            record
        }),
    );
    let store = StateStore::open_in(&base);
    assert_eq!(store.all_page_bookmark_count(), RECORDS);

    let mut samples_us = Vec::with_capacity(BENCHMARK_SAMPLES);
    for _ in 0..BENCHMARK_SAMPLES {
        let started = Instant::now();
        let count = black_box(store.all_page_bookmark_count());
        samples_us.push(started.elapsed().as_micros());
        assert_eq!(count, RECORDS);
    }
    let mut report = percentiles(samples_us);
    report["benchmark"] = "synthetic_warm_bookmark_count".into();
    report["records"] = RECORDS.into();
    report["samples"] = BENCHMARK_SAMPLES.into();
    println!("{report}");
    drop(store);
    let _ = fs::remove_dir_all(base);
}

#[test]
#[ignore = "synthetic release benchmark for indexed bookmarks, path adoption, and recent books"]
fn synthetic_indexed_bookmark_and_adoption_benchmark() {
    const TOTAL_BOOKS: usize = 2_000;
    const BOOKMARKED_BOOKS: usize = 30;
    const ADOPTION_LOOKUPS: usize = 50;

    let base = unique_base("bench-2000");
    write_json_profile(
        &base,
        (0..TOTAL_BOOKS).map(|index| {
            let path = format!("C:/synthetic/library/book-{index:04}.cbz");
            let mut record = simple_record(index, path.clone());
            if index < BOOKMARKED_BOOKS {
                record.page_bookmarks.push(PageBookmark {
                    page: index % 40,
                    source_path: path,
                    title: format!("Mark {index}"),
                    page_name: Some(format!("{index:03}.jpg")),
                    pinned: false,
                    created_at: 100,
                    updated_at: 100 + index as u64,
                });
            }
            record
        }),
    );

    // First start: the one-time import.
    let t_import = Instant::now();
    let store = StateStore::open_in(&base);
    let import_ms = elapsed_ms(t_import);

    // The first question on a new background store (its connection opens).
    let t_cold_bm = Instant::now();
    let cold_bm = store
        .fork_for_background()
        .try_all_page_bookmarks()
        .unwrap();
    let cold_bm_ms = elapsed_ms(t_cold_bm);
    assert_eq!(cold_bm.len(), BOOKMARKED_BOOKS);

    // A second background store, as the bookmark list makes each time.
    let t_warm_bm = Instant::now();
    let warm_bm = black_box(
        store
            .fork_for_background()
            .try_all_page_bookmarks()
            .unwrap(),
    );
    let warm_mem_bm_ms = elapsed_ms(t_warm_bm);
    assert_eq!(warm_bm.len(), BOOKMARKED_BOOKS);

    // A later session of the same profile.
    let fresh_proc = StateStore::open_in(&base);
    let t_disk_bm = Instant::now();
    let disk_bm = black_box(
        fresh_proc
            .fork_for_background()
            .try_all_page_bookmarks()
            .unwrap(),
    );
    let disk_idx_bm_ms = elapsed_ms(t_disk_bm);
    assert_eq!(disk_bm.len(), BOOKMARKED_BOOKS);

    let t_cold_adopt = Instant::now();
    let h0 = store
        .fork_for_background()
        .discover_book_record_adoption("zip:brand-new-0", Path::new("C:/synthetic/new/0.cbz"))
        .unwrap();
    let cold_adopt_ms = elapsed_ms(t_cold_adopt);
    assert!(matches!(h0, BookRecordAdoptionHint::NotFound { .. }));

    let t_50_adopt = Instant::now();
    for i in 1..=ADOPTION_LOOKUPS {
        let path = format!("C:/synthetic/new/{i}.cbz");
        let id = format!("zip:brand-new-{i}");
        let hint = black_box(
            store
                .fork_for_background()
                .discover_book_record_adoption(&id, Path::new(&path))
                .unwrap(),
        );
        assert!(matches!(hint, BookRecordAdoptionHint::NotFound { .. }));
    }
    let warm_50_adopt_ms = elapsed_ms(t_50_adopt);

    let t_disk_adopt = Instant::now();
    let hd = black_box(
        fresh_proc
            .fork_for_background()
            .discover_book_record_adoption("zip:brand-new-x", Path::new("C:/synthetic/new/x.cbz"))
            .unwrap(),
    );
    let disk_adopt_ms = elapsed_ms(t_disk_adopt);
    assert!(matches!(hd, BookRecordAdoptionHint::NotFound { .. }));

    let t_cold_recent = Instant::now();
    let r0 = store.recent_books(8);
    let cold_recent_ms = elapsed_ms(t_cold_recent);
    assert_eq!(r0.len(), 8);

    let t_disk_recent = Instant::now();
    let r1 = black_box(fresh_proc.recent_books(8));
    let disk_recent_ms = elapsed_ms(t_disk_recent);
    assert_eq!(r1.len(), 8);

    println!(
        "{}",
        serde_json::json!({
            "benchmark": "synthetic_indexed_bookmark_and_adoption",
            "total_books": TOTAL_BOOKS,
            "bookmarked_books": BOOKMARKED_BOOKS,
            "first_start_import_ms": round(import_ms),
            "cold_bookmark_build_ms": round(cold_bm_ms),
            "warm_mem_bookmark_ms": round(warm_mem_bm_ms),
            "disk_index_bookmark_ms": round(disk_idx_bm_ms),
            "cold_adoption_build_ms": round(cold_adopt_ms),
            "warm_50_new_book_adoptions_ms": round(warm_50_adopt_ms),
            "disk_index_adoption_ms": round(disk_adopt_ms),
            "cold_recent_build_ms": round(cold_recent_ms),
            "disk_index_recent_8_ms": round(disk_recent_ms),
        })
    );
    drop(store);
    drop(fresh_proc);
    let _ = fs::remove_dir_all(base);
}

fn synthetic_book_path(index: usize) -> String {
    format!(
        "C:/synthetic/library/series-{:03}/book-{index:05}.cbz",
        index % 300
    )
}

/// A resume position each and two bookmarks on every twentieth book; the same
/// data the JSON-era version of this benchmark wrote.
fn synthetic_10k_record(index: usize) -> BookRecord {
    let path = synthetic_book_path(index);
    let position = ReadingPosition {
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
    let mut record = simple_record(index, path.clone());
    record.last_page_name = position.last_page_name.clone();
    record.path_positions = BTreeMap::from([(path.clone(), position)]);
    if index.is_multiple_of(20) {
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
    record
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
    write_json_profile(&base, (0..TOTAL_BOOKS).map(synthetic_10k_record));

    let t_import = Instant::now();
    drop(black_box(StateStore::open_in(&base)));
    let import_ms = elapsed_ms(t_import);
    let database_bytes = fs::metadata(base.join(suisuiview_source::profile::STATE_DATABASE_FILE))
        .map_or(0, |metadata| metadata.len());
    let json_bytes: u64 = fs::read_dir(base.join("books"))
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum();

    let t_load = Instant::now();
    let store = black_box(StateStore::open_in(&base));
    let load_ms = elapsed_ms(t_load);

    let t_recent = Instant::now();
    let recent = black_box(store.recent_books(8));
    let first_recent_ms = elapsed_ms(t_recent);
    assert_eq!(recent.len(), 8);

    let t_count = Instant::now();
    let count = black_box(store.all_page_bookmark_count());
    let first_bookmark_count_ms = elapsed_ms(t_count);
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
    let first_open_ms = elapsed_ms(t_first_open);
    assert!(first.reading_position.is_some());

    let mut samples = Vec::with_capacity(LOOKUPS);
    for lookup in 0..LOOKUPS {
        let index = (lookup * 7919) % TOTAL_BOOKS;
        let started = Instant::now();
        let prepared = open(&mut store, index);
        samples.push(elapsed_ms(started));
        assert!(prepared.reading_position.is_some());
    }
    samples.sort_by(f64::total_cmp);

    let t_new = Instant::now();
    let hint = store
        .fork_for_background()
        .discover_book_record_adoption("zip:not-in-library", Path::new("C:/synthetic/new.cbz"))
        .unwrap();
    let new_book_discovery_ms = elapsed_ms(t_new);
    assert!(matches!(hint, BookRecordAdoptionHint::NotFound { .. }));

    // A later session of the same profile.
    drop(store);
    let t_second_load = Instant::now();
    let second = black_box(StateStore::open_in(&base));
    let second_load_ms = elapsed_ms(t_second_load);
    let t_second_recent = Instant::now();
    assert_eq!(black_box(second.recent_books(8)).len(), 8);
    let second_recent_ms = elapsed_ms(t_second_recent);
    let t_second_count = Instant::now();
    assert_eq!(
        black_box(second.all_page_bookmark_count()),
        TOTAL_BOOKS / 20 * 2
    );
    let second_count_ms = elapsed_ms(t_second_count);
    let t_second_new = Instant::now();
    let hint = second
        .fork_for_background()
        .discover_book_record_adoption("zip:not-in-library-2", Path::new("C:/synthetic/new2.cbz"))
        .unwrap();
    let second_new_ms = elapsed_ms(t_second_new);
    assert!(matches!(hint, BookRecordAdoptionHint::NotFound { .. }));

    println!(
        "{}",
        serde_json::json!({
            "benchmark": "synthetic_10k_startup_and_open_path",
            "total_books": TOTAL_BOOKS,
            "first_start_import_ms": round(import_ms),
            "database_bytes": database_bytes,
            "json_books_bytes": json_bytes,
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
    drop(second);
    let _ = fs::remove_dir_all(base);
}
