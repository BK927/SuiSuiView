//! The first-start import, concurrency, damage recovery and migrations.
//!
//! "The JSON reader" below is what the 1.0 build did with the same files:
//! `serde_json` for each `books\<id>.json` and the tolerant reader for
//! `state.json`. The imported database must answer every question exactly as
//! those files did.

use super::records;
use super::schema::{self, Migration};
use super::startup::{ImportRecord, StartupProblem, IMPORT_RECORD_KEY};
use crate::state::bookmarks::page_bookmark_entries_for_book;
use crate::state::tolerant::parse_persisted_state;
use crate::state::{
    AppSettings, BookRecord, FastStartFailureNotice, FitMode, Language, PageBookmark,
    PageBookmarkEntry, PersistedState, ReadingDirection, ReadingPosition, StateStore,
    WindowPlacement,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use suisuiview_source::profile::STATE_DATABASE_FILE;

fn unique_base(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join("suisuiview-tests").join(format!(
        "storage-{label}-{stamp}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn remove_base(base: &Path) {
    assert!(base.starts_with(std::env::temp_dir()));
    let _ = fs::remove_dir_all(base);
}

fn database(data: &Path) -> PathBuf {
    data.join(STATE_DATABASE_FILE)
}

fn hex_id(kind: &str, index: usize) -> String {
    format!(
        "{kind}:{:064x}",
        (index as u128 + 1) * 0x9e37_79b9_7f4a_7c15
    )
}

const BASE_TIME: u64 = 1_765_000_000_000_000_000;

/// A record with every field the 1.0 format can carry, varied by `index`.
fn varied_record(index: usize) -> BookRecord {
    let kind = ["zip", "folder-v3", "plugin", "folder-v2"][index % 4];
    let book_id = hex_id(kind, index);
    let updated_at = BASE_TIME + index as u64 * 1_000_003;
    let mut known_paths: Vec<String> = (0..index % 4)
        .map(|copy| format!(r"D:\만화\시리즈 {index}\권 {copy}.cbz"))
        .collect();
    if index.is_multiple_of(17) {
        // A last known path that is empty: not a recent-menu entry.
        known_paths.push(String::new());
    }
    let mut path_positions = BTreeMap::new();
    for (slot, path) in known_paths
        .iter()
        .filter(|path| !path.is_empty())
        .chain(std::iter::once(&format!("C:/elsewhere/{index}.zip")))
        .enumerate()
    {
        path_positions.insert(
            path.clone(),
            ReadingPosition {
                last_page: (index * 3 + slot) % 250,
                last_page_name: (!index.is_multiple_of(5))
                    .then(|| format!("chapter {slot}/{index:03}.webp")),
                reading_direction: if index.is_multiple_of(2) {
                    ReadingDirection::RightToLeft
                } else {
                    ReadingDirection::LeftToRight
                },
                fit_mode: FitMode::ALL[(index + slot) % FitMode::ALL.len()],
                manual_zoom: index.is_multiple_of(3).then_some(1.25 + slot as f32 * 0.1),
                view_mode: index.is_multiple_of(4).then(|| "vertical_strip".to_owned()),
                strip_offset_frac: index
                    .is_multiple_of(4)
                    .then_some(0.375 + index as f32 / 7.0),
                smart_spread_phase: (index % 2) as u8,
                updated_at: updated_at - slot as u64,
            },
        );
    }
    let page_bookmarks = if index.is_multiple_of(7) {
        let source = known_paths
            .first()
            .cloned()
            .unwrap_or_else(|| format!("C:/elsewhere/{index}.zip"));
        vec![
            PageBookmark {
                page: 40,
                source_path: source.clone(),
                title: format!("나중 {index}"),
                page_name: None,
                pinned: false,
                created_at: BASE_TIME,
                updated_at: BASE_TIME + 5,
            },
            PageBookmark {
                page: 2,
                source_path: source,
                title: "Pinned \"quote\" mark".to_owned(),
                page_name: Some("002.png".to_owned()),
                pinned: true,
                created_at: BASE_TIME + 1,
                updated_at: BASE_TIME + 9,
            },
            // A legacy bookmark without a source path: kept on the record,
            // never listed in the catalog.
            PageBookmark {
                page: 7,
                source_path: String::new(),
                title: "Legacy".to_owned(),
                page_name: Some("007.png".to_owned()),
                pinned: false,
                created_at: 3,
                updated_at: 4,
            },
        ]
    } else {
        Vec::new()
    };
    BookRecord {
        book_id,
        title: format!("책 {index} – テスト"),
        last_page: index % 250,
        last_page_name: (!index.is_multiple_of(5)).then(|| format!("{index:03}.jpg")),
        total_pages: 250 + index % 9,
        known_paths,
        reading_direction: if index.is_multiple_of(2) {
            ReadingDirection::RightToLeft
        } else {
            ReadingDirection::LeftToRight
        },
        fit_mode: FitMode::ALL[index % FitMode::ALL.len()],
        manual_zoom: index.is_multiple_of(3).then_some(0.8),
        view_mode: index.is_multiple_of(4).then(|| "vertical_strip".to_owned()),
        strip_offset_frac: index.is_multiple_of(4).then_some(0.5),
        smart_spread_phase: (index % 2) as u8,
        path_positions,
        page_bookmarks,
        updated_at,
    }
}

fn varied_state() -> PersistedState {
    let mut settings = AppSettings {
        language: Language::KoKr,
        show_status_bar: true,
        top_bar_pinned: false,
        single_instance: true,
        enabled_plugins: vec!["rar".to_owned()],
        manual_cache_mb: 512,
        ..AppSettings::default()
    };
    settings.normalize_product_choices();
    PersistedState {
        version: 4,
        settings,
        window: WindowPlacement {
            inner_size: Some([1111.5, 777.25]),
            outer_position: Some([-1900.0, 30.0]),
            outer_position_px: Some([-2850, 45]),
            normal_rect_px: Some([-2850, 45, -1183, 1210]),
            maximized: true,
        },
        fast_start_failure: Some(FastStartFailureNotice {
            id: "notice-1".to_owned(),
            stage: "wgpu_prewarm".to_owned(),
            ..Default::default()
        }),
    }
}

struct LegacyFixture {
    state_text: String,
    records: BTreeMap<String, BookRecord>,
    redirects: BTreeMap<String, String>,
}

/// Writes a 1.0 profile into `data`: `state.json` (with a value from another
/// build), `books/<id>.json` per record, finished and unfinished re-keys, and
/// the derived files 1.0 kept beside them.
fn write_legacy_profile(data: &Path, books: usize) -> LegacyFixture {
    let books_dir = data.join("books");
    fs::create_dir_all(&books_dir).unwrap();
    let mut state = serde_json::to_value(varied_state()).unwrap();
    state["settings"]["top_bar_wgpu_upscale_methods"] =
        serde_json::json!(["Auto", "RemovedInThisBuild"]);
    let state_text = serde_json::to_string_pretty(&state).unwrap();
    fs::write(data.join("state.json"), &state_text).unwrap();

    let mut records = BTreeMap::new();
    for index in 0..books {
        let record = varied_record(index);
        write_record_file(&books_dir, &record);
        records.insert(record.book_id.clone(), record);
    }

    // Finished re-keys: the old file is gone and a redirect remains. The
    // last one could not delete its old file.
    let mut redirects = BTreeMap::new();
    for (slot, index) in [books + 1, books + 2, books + 3].into_iter().enumerate() {
        let old = hex_id("folder-v3", index);
        let new = records.keys().nth(slot % records.len()).unwrap().clone();
        let stem = super::legacy::book_file_stem(&old);
        fs::write(books_dir.join(format!("{stem}.redirect")), &new).unwrap();
        if slot == 2 {
            let mut leftover = varied_record(index);
            leftover.book_id = old.clone();
            write_record_file(&books_dir, &leftover);
        }
        redirects.insert(old, new);
    }

    for (name, text) in [
        (".catalog-revision", "12"),
        (".bookmark-revision", "4"),
        (".recent-revision", "9"),
        (".write.lock", ""),
    ] {
        fs::write(books_dir.join(name), text).unwrap();
    }
    for name in [
        "bookmark-index.json",
        "book-path-index.json",
        "recent-books-index.json",
    ] {
        fs::write(data.join(name), "{\"version\":1,\"entries\":[]}").unwrap();
    }
    LegacyFixture {
        state_text,
        records,
        redirects,
    }
}

fn write_record_file(books_dir: &Path, record: &BookRecord) {
    let stem = super::legacy::book_file_stem(&record.book_id);
    fs::write(
        books_dir.join(format!("{stem}.json")),
        serde_json::to_string_pretty(record).unwrap(),
    )
    .unwrap();
}

/// Every file under `dir` with its bytes, for proving nothing was changed.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).unwrap().flatten() {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                pending.push(path);
            } else {
                files.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn legacy_files(data: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    snapshot(data)
        .into_iter()
        .filter(|(path, _)| {
            !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(STATE_DATABASE_FILE)
        })
        .collect()
}

fn as_json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap()
}

fn import_record(store: &StateStore) -> ImportRecord {
    let text = store
        .db
        .read(|tx| Ok(records::read_meta(tx, IMPORT_RECORD_KEY)?))
        .unwrap()
        .expect("the database records how it started");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn import_of_a_1_0_profile_matches_the_json_reader_field_by_field() {
    let base = unique_base("import-equality");
    let fixture = write_legacy_profile(&base, 240);
    let before = legacy_files(&base);

    let store = StateStore::open_in(&base);

    // Settings, window and notice: what the tolerant reader makes of
    // state.json, normalized as every load normalizes it.
    let mut expected_state = parse_persisted_state(&fixture.state_text).unwrap();
    expected_state.settings.normalize_product_choices();
    assert_eq!(store.state.settings, expected_state.settings);
    assert_eq!(store.state.window, expected_state.window);
    assert_eq!(
        store.state.fast_start_failure,
        expected_state.fast_start_failure
    );
    assert_eq!(
        store.settings().top_bar_wgpu_upscale_methods,
        expected_state.settings.top_bar_wgpu_upscale_methods
    );

    // Every record, field by field, from the files the JSON reader parses.
    for record in fixture.records.values() {
        let stem = super::legacy::book_file_stem(&record.book_id);
        let text = fs::read_to_string(base.join("books").join(format!("{stem}.json"))).unwrap();
        let from_json: BookRecord = serde_json::from_str(&text).unwrap();
        let stored = store.book_record(&record.book_id).expect("imported record");
        assert_eq!(as_json(&stored), as_json(&from_json), "{}", record.book_id);
        for (path, position) in &from_json.path_positions {
            let resumed = store
                .reading_position(&record.book_id, Path::new(path), false)
                .unwrap();
            assert_eq!(as_json(&resumed), as_json(position));
        }
        let newest = from_json
            .path_positions
            .values()
            .max_by_key(|position| position.updated_at)
            .cloned();
        let by_identity = store.reading_position(&record.book_id, Path::new("anywhere"), true);
        assert_eq!(as_json(&by_identity), as_json(&newest));
    }
    let all = store.load_all_book_records();
    assert_eq!(all.len(), fixture.records.len());

    // Retired identities stay retired.
    for (old, new) in &fixture.redirects {
        assert!(store.book_record(old).is_none());
        assert_eq!(store.stored_redirect(old).as_deref(), Some(new.as_str()));
    }

    // Recent books: newest first, only records whose last location is set.
    let mut expected_recent: Vec<&BookRecord> = fixture
        .records
        .values()
        .filter(|record| {
            record
                .known_paths
                .last()
                .is_some_and(|path| !path.is_empty())
        })
        .collect();
    expected_recent.sort_by_key(|record| std::cmp::Reverse(record.updated_at));
    let recent: Vec<String> = store
        .recent_books(40)
        .into_iter()
        .map(|record| record.book_id)
        .collect();
    let expected_ids: Vec<String> = expected_recent
        .iter()
        .take(40)
        .map(|record| record.book_id.clone())
        .collect();
    assert_eq!(recent, expected_ids);

    // The bookmark catalog lists the same entries.
    let mut expected_entries: Vec<PageBookmarkEntry> = fixture
        .records
        .values()
        .flat_map(page_bookmark_entries_for_book)
        .collect();
    let mut entries = store.try_all_page_bookmarks().unwrap();
    let key =
        |entry: &PageBookmarkEntry| (entry.book_id.clone(), as_json(&entry.bookmark).to_string());
    expected_entries.sort_by_key(key);
    entries.sort_by_key(key);
    assert_eq!(entries, expected_entries);
    assert_eq!(store.all_page_bookmark_count(), expected_entries.len());

    let record = import_record(&store);
    assert_eq!(record.source, "json-1.0");
    assert!(record.settings);
    assert_eq!(record.books, fixture.records.len());
    assert_eq!(record.redirects, fixture.redirects.len());
    assert_eq!(
        record.bookmarks,
        fixture
            .records
            .values()
            .map(|record| record.page_bookmarks.len())
            .sum::<usize>()
    );
    assert!(record.notes.is_empty(), "{:?}", record.notes);

    drop(all);
    drop(store);
    assert_eq!(
        legacy_files(&base),
        before,
        "the 1.0 files must stay untouched"
    );
    remove_base(&base);
}

#[test]
fn timestamps_beyond_i64_round_trip_exactly() {
    let base = unique_base("timestamps");
    let store = StateStore::open_in(&base);
    let mut record = varied_record(7);
    record.updated_at = u64::MAX - 5;
    for position in record.path_positions.values_mut() {
        position.updated_at = u64::MAX;
    }
    record.page_bookmarks[0].created_at = u64::MAX;
    store
        .db
        .write(|tx| Ok(records::write_record(tx, &record, None)?))
        .unwrap();
    store.books.borrow_mut().records.clear();

    let stored = store.book_record(&record.book_id).unwrap();
    assert_eq!(as_json(&stored), as_json(&record));
    drop(store);
    remove_base(&base);
}

#[test]
fn import_runs_once_and_later_json_changes_are_not_imported() {
    let base = unique_base("import-once");
    write_legacy_profile(&base, 12);
    let mut store = StateStore::open_in(&base);
    let first = import_record(&store);
    let mut settings = store.settings().clone();
    settings.show_filename_overlay = true;
    store.update_settings(settings).unwrap();
    drop(store);

    // A downgraded 1.0 build keeps writing its own files.
    let mut state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(base.join("state.json")).unwrap()).unwrap();
    state["settings"]["show_filename_overlay"] = false.into();
    state["settings"]["show_status_bar"] = false.into();
    fs::write(base.join("state.json"), state.to_string()).unwrap();
    let late = varied_record(500);
    write_record_file(&base.join("books"), &late);
    let before = legacy_files(&base);

    let store = StateStore::open_in(&base);
    assert!(store.settings().show_filename_overlay);
    assert!(store.settings().show_status_bar);
    assert!(store.book_record(&late.book_id).is_none());
    assert_eq!(import_record(&store), first);
    drop(store);
    assert_eq!(legacy_files(&base), before);
    remove_base(&base);
}

#[test]
fn an_unreadable_json_file_is_skipped_with_a_note_and_kept() {
    let base = unique_base("import-unreadable");
    let fixture = write_legacy_profile(&base, 10);
    let books = base.join("books");
    let truncated = hex_id("zip", 900);
    let truncated_file = books.join(format!(
        "{}.json",
        super::legacy::book_file_stem(&truncated)
    ));
    fs::write(&truncated_file, b"{ \"book_id\": \"zip:").unwrap();
    let mut misnamed = varied_record(901);
    misnamed.book_id = hex_id("zip", 902);
    let misnamed_file = books.join(format!(
        "{}.json",
        super::legacy::book_file_stem(&hex_id("zip", 901))
    ));
    fs::write(&misnamed_file, serde_json::to_string(&misnamed).unwrap()).unwrap();
    fs::write(books.join("zip_0123.redirect"), "").unwrap();
    let before = legacy_files(&base);

    let store = StateStore::open_in(&base);

    for record in fixture.records.values() {
        assert!(store.book_record(&record.book_id).is_some());
    }
    assert!(store.book_record(&truncated).is_none());
    assert!(store.book_record(&misnamed.book_id).is_none());
    let notes = import_record(&store).notes;
    let file_name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        notes
            .iter()
            .any(|note| note.contains(&file_name(&truncated_file))),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|note| note.contains(&file_name(&misnamed_file))),
        "{notes:?}"
    );
    assert!(
        notes.iter().any(|note| note.contains("zip_0123.redirect")),
        "{notes:?}"
    );
    // Notes name files only: ids are content hashes, never titles or paths.
    assert!(notes
        .iter()
        .all(|note| !note.contains("책") && !note.contains("D:")));
    drop(store);
    assert_eq!(legacy_files(&base), before);
    remove_base(&base);
}

#[test]
fn an_unreadable_state_json_starts_from_defaults_and_is_kept() {
    let base = unique_base("import-unreadable-state");
    let fixture = write_legacy_profile(&base, 3);
    fs::write(base.join("state.json"), b"{ truncated").unwrap();
    let before = legacy_files(&base);

    let store = StateStore::open_in(&base);
    let mut defaults = AppSettings::default();
    defaults.normalize_product_choices();
    assert_eq!(store.settings(), &defaults);
    assert_eq!(store.load_all_book_records().len(), fixture.records.len());
    let record = import_record(&store);
    assert!(!record.settings);
    assert!(record
        .notes
        .iter()
        .any(|note| note.starts_with("state.json")));
    drop(store);
    assert_eq!(legacy_files(&base), before);
    remove_base(&base);
}

#[test]
fn an_interrupted_1_0_re_key_is_completed_by_the_import() {
    let base = unique_base("import-journal");
    let books = base.join("books");
    fs::create_dir_all(&books).unwrap();
    let old = varied_record(1);
    let mut intended = varied_record(2);
    intended.title = "Journaled destination".to_owned();
    write_record_file(&books, &old);
    write_record_file(&books, &varied_record(2));
    fs::write(
        books.join(".identity-migration.json"),
        serde_json::to_string(&serde_json::json!({
            "old_book_id": old.book_id,
            "new_book_id": intended.book_id,
            "destination": intended,
        }))
        .unwrap(),
    )
    .unwrap();

    let store = StateStore::open_in(&base);
    assert!(store.book_record(&old.book_id).is_none());
    assert_eq!(
        store.book_record(&intended.book_id).unwrap().title,
        "Journaled destination"
    );
    assert_eq!(
        store.stored_redirect(&old.book_id).as_deref(),
        Some(intended.book_id.as_str())
    );
    // The journal itself stays where 1.0 left it.
    assert!(books.join(".identity-migration.json").is_file());
    drop(store);
    remove_base(&base);
}

#[test]
fn an_empty_profile_starts_empty_and_writes_no_json() {
    let base = unique_base("empty-profile");
    let mut store = StateStore::open_in(&base);
    assert_eq!(import_record(&store).source, "empty");
    store.update_top_bar_pinned(false).unwrap();
    drop(store);
    let names: Vec<String> = fs::read_dir(&base)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names
            .iter()
            .all(|name| name.starts_with(STATE_DATABASE_FILE)),
        "{names:?}"
    );
    assert!(!StateStore::open_in(&base).settings().top_bar_pinned);
    remove_base(&base);
}

const RACE_CHILD_ENV: &str = "SUISUIVIEW_STORAGE_RACE_CHILD";
const RACE_CHILDREN: usize = 3;
const RACE_BOOKS: usize = 1_500;

/// Child half of `processes_racing_the_first_start_import_once`: wait for the
/// starting signal, open the profile, report what it found.
#[test]
fn first_start_race_child() {
    let Some(base) = std::env::var_os(RACE_CHILD_ENV) else {
        return;
    };
    let base = PathBuf::from(base);
    fs::write(base.join(format!("ready-{}", std::process::id())), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !base.join("go").exists() {
        assert!(
            Instant::now() < deadline,
            "the parent never started the race"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let store = StateStore::open_in(&base.join("data"));
    let books = store.load_all_book_records().len();
    let import = import_record(&store);
    println!(
        "RACE {} {} {} {}",
        std::process::id(),
        books,
        import.import_id,
        store.settings().show_status_bar
    );
}

#[test]
fn processes_racing_the_first_start_import_once() {
    let base = unique_base("race");
    let data = base.join("data");
    let fixture = write_legacy_profile(&data, RACE_BOOKS);
    let before = legacy_files(&data);
    let children: Vec<_> = (0..RACE_CHILDREN)
        .map(|_| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "state::storage::tests::first_start_race_child",
                    "--nocapture",
                ])
                .env(RACE_CHILD_ENV, &base)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(60);
    while fs::read_dir(&base)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("ready-"))
        .count()
        < RACE_CHILDREN
    {
        assert!(Instant::now() < deadline, "children did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::write(base.join("go"), "").unwrap();

    let mut reports = Vec::new();
    for child in children {
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let line = stdout
            .lines()
            .find_map(|line| line.find("RACE ").map(|at| line[at..].to_owned()))
            .unwrap_or_else(|| panic!("no report in {stdout}"));
        let fields: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        reports.push(fields);
    }

    let import_ids: Vec<&str> = reports.iter().map(|fields| fields[3].as_str()).collect();
    assert!(
        import_ids.iter().all(|id| *id == import_ids[0]),
        "{reports:?}"
    );
    let builders = reports
        .iter()
        .filter(|fields| import_ids[0].ends_with(&format!("-{}", fields[1])))
        .count();
    assert_eq!(builders, 1, "exactly one process imports: {reports:?}");
    for fields in &reports {
        assert_eq!(fields[2], fixture.records.len().to_string(), "{reports:?}");
        assert_eq!(fields[4], "true", "{reports:?}");
    }
    let leftovers: Vec<String> = fs::read_dir(&data)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".import-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert_eq!(legacy_files(&data), before);
    remove_base(&base);
}

#[test]
fn a_damaged_database_is_set_aside_and_rebuilt_from_the_json_originals() {
    let base = unique_base("damaged");
    let fixture = write_legacy_profile(&base, 6);
    let mut store = StateStore::open_in(&base);
    store.update_top_bar_pinned(true).unwrap();
    drop(store);
    let garbage = b"this is not a database, it is what a bad sync left behind".repeat(80);
    fs::write(database(&base), &garbage).unwrap();

    let store = StateStore::open_in(&base);

    assert_eq!(store.load_all_book_records().len(), fixture.records.len());
    let record = import_record(&store);
    assert!(record.recovered_from_unreadable);
    assert_eq!(record.source, "json-1.0");
    let aside: Vec<PathBuf> = fs::read_dir(&base)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("suisuiview.db.unreadable-")
        })
        .collect();
    assert_eq!(aside.len(), 1, "{aside:?}");
    assert_eq!(fs::read(&aside[0]).unwrap(), garbage);
    // The app names the kept file, at this start only.
    let kept_as = aside[0].file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        store.startup_problem(),
        Some(&StartupProblem::DatabaseReplaced { kept_as })
    );
    assert_eq!(store.fork_for_background().startup_problem(), None);
    drop(store);
    assert_eq!(StateStore::open_in(&base).startup_problem(), None);
    remove_base(&base);
}

/// The next start then finds the damage again and can say so.
#[test]
fn a_damaged_database_goes_back_when_no_new_one_can_be_made() {
    let base = unique_base("damaged-stuck");
    drop(StateStore::open_in(&base));
    let garbage = b"garbage".repeat(1000);
    fs::write(database(&base), &garbage).unwrap();
    // A folder in the way of the file the new database is built in.
    let staging = base.join(format!("suisuiview.db.import-{}", std::process::id()));
    fs::create_dir(&staging).unwrap();

    let store = StateStore::open_in(&base);
    assert!(matches!(
        store.startup_problem(),
        Some(StartupProblem::Unavailable { .. })
    ));
    assert_eq!(fs::read(database(&base)).unwrap(), garbage);
    drop(store);

    fs::remove_dir(&staging).unwrap();
    let store = StateStore::open_in(&base);
    assert!(matches!(
        store.startup_problem(),
        Some(StartupProblem::DatabaseReplaced { .. })
    ));
    drop(store);
    remove_base(&base);
}

#[test]
fn a_damaged_database_without_json_starts_an_empty_profile() {
    let base = unique_base("damaged-empty");
    drop(StateStore::open_in(&base));
    fs::write(database(&base), b"garbage".repeat(1000)).unwrap();

    let store = StateStore::open_in(&base);
    assert!(store.load_all_book_records().is_empty());
    let record = import_record(&store);
    assert!(record.recovered_from_unreadable);
    assert_eq!(record.source, "empty");
    drop(store);
    remove_base(&base);
}

#[test]
fn a_damaged_database_in_use_elsewhere_is_left_alone() {
    let base = unique_base("damaged-in-use");
    write_legacy_profile(&base, 2);
    drop(StateStore::open_in(&base));
    let garbage = b"garbage".repeat(1000);
    fs::write(database(&base), &garbage).unwrap();
    // Another instance still has the file open (SQLite shares it for reading
    // and writing, not for renaming).
    let holder = rusqlite::Connection::open(database(&base)).unwrap();

    let mut store = StateStore::open_in(&base);
    assert!(matches!(
        store.startup_problem(),
        Some(StartupProblem::Unavailable { .. })
    ));
    assert!(store.load_all_book_records().is_empty());
    assert!(store.update_top_bar_pinned(false).is_err());
    assert_eq!(fs::read(database(&base)).unwrap(), garbage);

    drop(store);
    drop(holder);
    let store = StateStore::open_in(&base);
    assert!(import_record(&store).recovered_from_unreadable);
    drop(store);
    remove_base(&base);
}

#[test]
fn an_unreadable_app_state_document_is_kept_aside_and_replaced() {
    let base = unique_base("bad-document");
    drop(StateStore::open_in(&base));
    {
        let conn = rusqlite::Connection::open(database(&base)).unwrap();
        records::write_app_state(&conn, "{ not json").unwrap();
    }

    let mut store = StateStore::open_in(&base);
    let mut defaults = AppSettings::default();
    defaults.normalize_product_choices();
    assert_eq!(store.settings(), &defaults);
    assert_eq!(
        store.startup_problem(),
        Some(&StartupProblem::SettingsReset)
    );
    store.update_top_bar_pinned(false).unwrap();
    let kept: Vec<String> = {
        let conn = rusqlite::Connection::open(database(&base)).unwrap();
        let mut statement = conn
            .prepare("SELECT value FROM meta WHERE key LIKE 'app_state.unreadable-%'")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    assert_eq!(kept, ["{ not json"]);
    drop(store);
    remove_base(&base);
}

/// Settings added after a document was written (the default-app hint, the
/// slideshow interval, the external editor and image tools) load with their
/// defaults, and the settings the document holds are kept.
#[test]
fn an_app_state_document_without_newer_settings_loads_their_defaults() {
    let base = unique_base("older-document");
    drop(StateStore::open_in(&base));
    {
        let mut state = PersistedState::default();
        state.settings.top_bar_pinned = !AppSettings::default().top_bar_pinned;
        let mut document = serde_json::to_value(&state).unwrap();
        let settings = document["settings"].as_object_mut().unwrap();
        for key in [
            "default_app_hint_shown",
            "slideshow_interval_secs",
            "external_editor_path",
            "tool_programs",
            "upscale_tool",
            "catalog_as_list",
        ] {
            assert!(settings.remove(key).is_some(), "{key}");
        }
        let conn = rusqlite::Connection::open(database(&base)).unwrap();
        records::write_app_state(&conn, &document.to_string()).unwrap();
    }

    let store = StateStore::open_in(&base);
    let settings = store.settings();
    assert_eq!(
        settings.top_bar_pinned,
        !AppSettings::default().top_bar_pinned
    );
    assert!(!settings.default_app_hint_shown);
    assert_eq!(settings.slideshow_interval_secs, 5);
    assert!(settings.external_editor_path.is_empty());
    assert!(settings.tool_programs.is_empty());
    assert!(settings.upscale_tool.is_empty());
    drop(store);
    remove_base(&base);
}

#[test]
fn an_orphaned_wal_is_moved_out_of_the_new_database_s_way() {
    let base = unique_base("orphan-wal");
    let fixture = write_legacy_profile(&base, 4);
    fs::write(
        base.join("suisuiview.db-wal"),
        b"frames of a database that is gone",
    )
    .unwrap();

    let store = StateStore::open_in(&base);
    assert_eq!(store.load_all_book_records().len(), fixture.records.len());
    let orphans = fs::read_dir(&base)
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("suisuiview.db-wal.orphan-")
        })
        .count();
    assert_eq!(orphans, 1);
    drop(store);
    remove_base(&base);
}

#[test]
fn store_legacy_copy_then_import() {
    let base = unique_base("store-copy-json");
    let free = base.join("Roaming").join("SuiSuiView").join("data");
    let packaged = base.join("Packages").join("LocalState").join("data");
    let fixture = write_legacy_profile(&free, 20);
    let free_before = snapshot(&free);

    // The Store edition's first start: copy, then the first state load.
    assert!(suisuiview_source::package::import_profile_into(&free, &packaged).unwrap());
    let store = StateStore::open_in(&packaged);

    assert_eq!(import_record(&store).source, "json-1.0");
    for record in fixture.records.values() {
        let stored = store.book_record(&record.book_id).unwrap();
        assert_eq!(as_json(&stored), as_json(record));
    }
    assert!(store.settings().show_status_bar);
    drop(store);
    // The free edition's profile is only read.
    assert_eq!(snapshot(&free), free_before);
    assert!(!database(&free).exists());
    remove_base(&base);
}

#[test]
fn store_legacy_copy_of_a_database_profile_uses_the_checked_database() {
    let base = unique_base("store-copy-db");
    let free = base.join("Roaming").join("SuiSuiView").join("data");
    let packaged = base.join("Packages").join("LocalState").join("data");
    let fixture = write_legacy_profile(&free, 5);
    let mut running = StateStore::open_in(&free);
    let book_id = fixture.records.keys().next().unwrap().clone();
    // Written after the import, so only the database has it, and still in
    // the WAL because the free edition is running.
    running.ensure_book_record_shell(&book_id, "x", 9).unwrap();
    running
        .upsert_page_bookmark(&book_id, Path::new("C:/new.cbz"), 4, "After import", None)
        .unwrap();
    assert!(free.join("suisuiview.db-wal").is_file());

    assert!(suisuiview_source::package::import_profile_into(&free, &packaged).unwrap());
    let store = StateStore::open_in(&packaged);

    assert_eq!(import_record(&store).source, "store-copy");
    let marks = store.page_bookmarks(&book_id);
    assert!(
        marks.iter().any(|mark| mark.title == "After import"),
        "{marks:?}"
    );
    let leftovers: Vec<String> = fs::read_dir(&packaged)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("store-import") || name.contains(".import-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    drop(store);
    drop(running);
    remove_base(&base);
}

#[test]
fn a_torn_store_copy_falls_back_to_the_copied_json() {
    let base = unique_base("store-copy-torn");
    let data = base.join("data");
    let fixture = write_legacy_profile(&data, 5);
    fs::write(
        data.join("suisuiview.db.store-import"),
        b"torn".repeat(2000),
    )
    .unwrap();

    let store = StateStore::open_in(&data);
    assert_eq!(import_record(&store).source, "json-1.0");
    assert_eq!(store.load_all_book_records().len(), fixture.records.len());
    assert!(!data.join("suisuiview.db.store-import").exists());
    drop(store);
    remove_base(&base);
}

fn add_rating_column(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "ALTER TABLE books ADD COLUMN rating INTEGER;
         CREATE TABLE reading_sessions (book_id TEXT NOT NULL REFERENCES books (book_id) ON DELETE CASCADE);",
    )
}

#[test]
fn schema_migrates_forward_and_an_older_build_keeps_a_compatible_database() {
    let base = unique_base("migration");
    let fixture = write_legacy_profile(&base, 8);
    drop(StateStore::open_in(&base));

    let version_2 = [
        Migration {
            to: 1,
            compatible_with: 1,
            apply: |_| unreachable!("version 1 is already applied"),
        },
        Migration {
            to: 2,
            compatible_with: 1,
            apply: add_rating_column,
        },
    ];
    {
        let mut conn = rusqlite::Connection::open(database(&base)).unwrap();
        schema::migrate_with(&mut conn, &version_2, 2).unwrap();
        assert_eq!(schema::read_version(&conn).unwrap(), Some((2, 1)));
        // Migrating again is a no-op.
        schema::migrate_with(&mut conn, &version_2, 2).unwrap();
        conn.execute("UPDATE books SET rating = 5", []).unwrap();
    }

    // This build reads schema 1 and keeps using the additive schema 2.
    let mut store = StateStore::open_in(&base);
    assert_eq!(store.load_all_book_records().len(), fixture.records.len());
    let book_id = fixture.records.keys().next().unwrap().clone();
    store
        .upsert_page_bookmark(&book_id, Path::new("C:/x.cbz"), 1, "Still writable", None)
        .unwrap();
    drop(store);
    let conn = rusqlite::Connection::open(database(&base)).unwrap();
    assert_eq!(schema::read_version(&conn).unwrap(), Some((2, 1)));
    let rating: i64 = conn
        .query_row(
            "SELECT rating FROM books WHERE book_id = ?1",
            [&book_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        rating, 5,
        "an older build must not drop a newer build's column"
    );
    drop(conn);
    remove_base(&base);
}

#[test]
fn a_database_from_an_incompatible_newer_build_is_left_untouched() {
    let base = unique_base("newer-schema");
    write_legacy_profile(&base, 3);
    drop(StateStore::open_in(&base));
    {
        let conn = rusqlite::Connection::open(database(&base)).unwrap();
        conn.execute(
            "UPDATE schema_version SET version = 9, compatible_with = 9",
            [],
        )
        .unwrap();
    }
    let bytes = fs::read(database(&base)).unwrap();

    let mut store = StateStore::open_in(&base);
    assert!(store.load_all_book_records().is_empty());
    assert!(store.update_top_bar_pinned(false).is_err());
    drop(store);
    assert_eq!(fs::read(database(&base)).unwrap(), bytes);
    let aside = fs::read_dir(&base)
        .unwrap()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().contains("unreadable"));
    assert!(!aside);
    remove_base(&base);
}

#[test]
fn a_fork_opens_its_own_connection_without_io_until_used() {
    let base = unique_base("lazy-fork");
    let store = StateStore::open_in(&base);
    let fork = store.fork_for_background();
    assert!(fork.db.conn.borrow().is_none());
    let clone = store.clone();
    assert!(clone.db.conn.borrow().is_none());
    assert_eq!(fork.all_page_bookmark_count(), 0);
    assert!(fork.db.conn.borrow().is_some());
    drop((store, fork, clone));
    remove_base(&base);
}

#[test]
fn forks_reuse_connections_and_the_last_store_closes_them() {
    let base = unique_base("pool");
    let mut store = StateStore::open_in(&base);
    store.update_top_bar_pinned(false).unwrap();
    let first = store.fork_for_background();
    assert_eq!(first.all_page_bookmark_count(), 0);
    drop(first);
    assert_eq!(store.db.pool.0.lock().unwrap().len(), 1);
    let second = store.fork_for_background();
    assert_eq!(second.all_page_bookmark_count(), 0);
    assert!(store.db.pool.0.lock().unwrap().is_empty());
    assert!(base.join("suisuiview.db-wal").exists());

    drop((store, second));
    // Every connection closed, so SQLite checkpointed and removed the WAL:
    // the database file alone holds everything.
    assert!(!base.join("suisuiview.db-wal").exists());
    assert!(!StateStore::open_in(&base).settings().top_bar_pinned);
    remove_base(&base);
}

#[test]
fn a_state_file_in_another_encoding_does_not_block_the_import() {
    let base = unique_base("utf16-state");
    let fixture = write_legacy_profile(&base, 3);
    let utf16: Vec<u8> = "\u{feff}{}"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    fs::write(base.join("state.json"), utf16).unwrap();

    let store = StateStore::open_in(&base);
    assert!(database(&base).is_file());
    assert_eq!(store.load_all_book_records().len(), fixture.records.len());
    drop(store);
    remove_base(&base);
}

/// Open `path` the way a scanner or sync client does: nobody else may read it.
#[cfg(windows)]
fn hold_exclusively(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
#[test]
fn a_book_file_held_by_another_program_postpones_the_import() {
    let base = unique_base("held-book");
    let fixture = write_legacy_profile(&base, 3);
    let book_id = fixture.records.keys().next().unwrap();
    let stem = super::legacy::book_file_stem(book_id);
    let held = hold_exclusively(&base.join("books").join(format!("{stem}.json")));

    // Importing now would leave this book out for good.
    drop(StateStore::open_in(&base));
    assert!(!database(&base).exists());

    drop(held);
    let store = StateStore::open_in(&base);
    assert_eq!(store.load_all_book_records().len(), fixture.records.len());
    drop(store);
    remove_base(&base);
}

#[cfg(windows)]
#[test]
fn a_store_copy_held_by_another_program_is_kept_for_the_next_start() {
    let base = unique_base("held-store-copy");
    let free = base.join("Roaming").join("data");
    let packaged = base.join("LocalState").join("data");
    write_legacy_profile(&free, 2);
    drop(StateStore::open_in(&free));
    assert!(suisuiview_source::package::import_profile_into(&free, &packaged).unwrap());
    let candidate = packaged.join("suisuiview.db.store-import");

    let held = hold_exclusively(&candidate);
    drop(StateStore::open_in(&packaged));
    assert!(candidate.is_file(), "the copy was set aside");
    assert!(!database(&packaged).exists());

    drop(held);
    let store = StateStore::open_in(&packaged);
    assert_eq!(import_record(&store).source, "store-copy");
    drop(store);
    remove_base(&base);
}
