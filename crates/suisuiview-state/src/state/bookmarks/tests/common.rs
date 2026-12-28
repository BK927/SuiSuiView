#[test]
fn a_record_with_the_old_upscaler_measurement_still_loads() {
    let record: super::BookRecord = serde_json::from_str(
        r#"{"book_id":"b","title":"T","last_page":4,"total_pages":10,"known_paths":["p"],"reading_direction":"RightToLeft","fit_mode":"FitPage","upscale_probe":{"winner":"cunny_4x12_soft","neural_score":0.91,"fsr_score":0.93,"pages":3,"version":2},"updated_at":1}"#,
    )
    .unwrap();
    assert_eq!(record.last_page, 4);
}

#[test]
fn view_mode_and_strip_offset_round_trip_and_default_when_absent() {
    use super::BookRecord;

    let base = r#"{"book_id":"b","title":"T","last_page":0,"total_pages":10,"known_paths":["p"],"reading_direction":"RightToLeft","fit_mode":"FitPage","updated_at":1"#;

    // Legacy records without the fields still load, defaulting both to None.
    let without: BookRecord = serde_json::from_str(&(base.to_owned() + "}")).unwrap();
    assert!(without.view_mode.is_none());
    assert!(without.strip_offset_frac.is_none());

    // Present values survive a serialize/deserialize round-trip.
    let with_view = base.to_owned() + r#","view_mode":"vertical_strip","strip_offset_frac":0.375}"#;
    let record: BookRecord = serde_json::from_str(&with_view).unwrap();
    let reloaded: BookRecord =
        serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
    assert_eq!(reloaded.view_mode.as_deref(), Some("vertical_strip"));
    assert_eq!(reloaded.strip_offset_frac, Some(0.375));
}

#[test]
fn page_bookmarks_add_and_remove() {
    let mut store = test_store("page-bookmarks");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "book-1",
            title: "Book One",
            last_page: 0,
            last_page_name: None,
            total_pages: 20,
            path: Path::new("C:/books/book-1"),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    let source_path = Path::new("C:/books/book-1");
    store
        .upsert_page_bookmark(
            "book-1",
            source_path,
            4,
            "Middle",
            Some("page-005.jpg".to_owned()),
        )
        .unwrap();
    store
        .upsert_page_bookmark(
            "book-1",
            source_path,
            1,
            "Start",
            Some("page-002.jpg".to_owned()),
        )
        .unwrap();

    let bookmarks = store.page_bookmarks("book-1");
    assert_eq!(bookmarks[0].page, 1);
    assert_eq!(bookmarks[1].page, 4);
    assert_eq!(bookmarks[1].page_name.as_deref(), Some("page-005.jpg"));
    assert_eq!(bookmarks[1].source_path, "C:/books/book-1");

    store
        .remove_page_bookmark("book-1", source_path, 4, Some("page-005.jpg"))
        .unwrap();
    assert!(!store.has_page_bookmark("book-1", source_path, 4, Some("page-005.jpg")));
    assert!(store.has_page_bookmark("book-1", source_path, 1, Some("page-002.jpg")));

    assert_eq!(
        store.clear_page_bookmarks("book-1", source_path).unwrap(),
        1
    );
    assert!(store.page_bookmarks("book-1").is_empty());
    assert_eq!(
        store.clear_page_bookmarks("book-1", source_path).unwrap(),
        0
    );
}

#[test]
fn page_bookmarks_are_scoped_by_source_path() {
    let mut store = test_store("page-bookmark-path-scope");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "book-1",
            title: "Book One",
            last_page: 0,
            last_page_name: None,
            total_pages: 20,
            path: Path::new("C:/books/first/book.cbz"),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    let first = Path::new("C:/books/first/book.cbz");
    let second = Path::new("D:/moved/book.cbz");
    store
        .upsert_page_bookmark("book-1", first, 4, "First", Some("004.jpg".to_owned()))
        .unwrap();
    store
        .upsert_page_bookmark("book-1", second, 4, "Second", Some("004.jpg".to_owned()))
        .unwrap();

    assert!(store.has_page_bookmark("book-1", first, 4, Some("004.jpg")));
    assert!(store.has_page_bookmark("book-1", second, 4, Some("004.jpg")));
    assert_eq!(store.page_bookmark_entries("book-1", first).len(), 1);
    assert_eq!(store.page_bookmark_entries("book-1", second).len(), 1);

    store
        .remove_page_bookmark("book-1", first, 4, Some("004.jpg"))
        .unwrap();

    assert!(!store.has_page_bookmark("book-1", first, 4, Some("004.jpg")));
    assert!(store.has_page_bookmark("book-1", second, 4, Some("004.jpg")));
}

#[test]
fn reading_position_can_use_identity_or_exact_path() {
    let mut store = test_store("reading-position-policy");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "book-1",
            title: "Book One",
            last_page: 2,
            last_page_name: Some("002.jpg"),
            total_pages: 20,
            path: Path::new("C:/books/book.cbz"),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    store
        .upsert_book_record(BookRecordInput {
            book_id: "book-1",
            title: "Book One",
            last_page: 7,
            last_page_name: Some("007.jpg"),
            total_pages: 20,
            path: Path::new("D:/moved/book.cbz"),
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::Manual,
            manual_zoom: Some(1.5),
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    let original = store
        .reading_position("book-1", Path::new("C:/books/book.cbz"), false)
        .unwrap();
    let identity = store
        .reading_position("book-1", Path::new("C:/books/book.cbz"), true)
        .unwrap();

    assert_eq!(original.last_page, 2);
    assert_eq!(original.last_page_name.as_deref(), Some("002.jpg"));
    assert_eq!(identity.last_page, 7);
    assert_eq!(identity.last_page_name.as_deref(), Some("007.jpg"));
    assert_eq!(identity.reading_direction, ReadingDirection::LeftToRight);
    assert_eq!(identity.manual_zoom, Some(1.5));
}

/// Looking at the cover of a folder must not lose the place in it.
#[test]
fn one_image_does_not_move_the_place_of_its_folder() {
    let mut store = test_store("place-of-a-folder");
    let place = |store: &StateStore, path: &str| {
        let position = store.reading_position("folder-1", Path::new(path), true);
        position.unwrap().last_page
    };
    let folder = "C:/books/folder";
    let cover = "C:/books/folder/001.jpg";

    // Known only through its images, the folder goes on from the last one.
    save_page(&mut store, "folder-1", cover, 12);
    assert_eq!(place(&store, folder), 12);

    save_page(&mut store, "folder-1", folder, 15);
    save_page(&mut store, "folder-1", cover, 0);
    assert_eq!(place(&store, folder), 15);
    // Moved elsewhere it is still the same book, also after a look at a page
    // in the new place.
    let moved = "D:/moved/folder";
    assert_eq!(place(&store, moved), 15);
    save_page(&mut store, "folder-1", "D:/moved/folder/002.jpg", 1);
    assert_eq!(place(&store, moved), 15);
    // A copy inside the folder has a place of its own.
    save_page(&mut store, "folder-1", "C:/books/folder/copy", 18);
    assert_eq!(place(&store, "C:/books/folder/copy"), 18);
    // An image opens the way the book was seen last.
    save_page(&mut store, "folder-1", cover, 0);
    assert_eq!(place(&store, "C:/books/folder/003.jpg"), 0);

    // The open itself asks once more, inside its transaction.
    let background = store.fork_for_background();
    let hint = background
        .discover_book_record_adoption("folder-1", Path::new(folder))
        .unwrap();
    let prepared = store
        .prepare_book_for_open_from_hint("folder-1", Path::new(folder), true, hint)
        .unwrap();
    assert_eq!(prepared.reading_position.unwrap().last_page, 18);

    // Named like an image, it is a folder all the same.
    save_page(&mut store, "folder-2", "C:/art/poster.psd", 9);
    save_page(&mut store, "folder-2", "C:/art/poster.psd/001.jpg", 0);
    let poster = store.reading_position("folder-2", Path::new("C:/art/poster.psd"), true);
    assert_eq!(poster.unwrap().last_page, 9);
}

#[test]
fn all_page_bookmarks_and_clear_all_keep_book_records() {
    let mut store = test_store("all-page-bookmarks");
    for (book_id, path) in [
        ("book-1", "C:/books/book-1"),
        ("book-2", "C:/books/book-2.cbz"),
    ] {
        store
            .upsert_book_record(BookRecordInput {
                book_id,
                title: book_id,
                last_page: 0,
                last_page_name: None,
                total_pages: 20,
                path: Path::new(path),
                reading_direction: ReadingDirection::RightToLeft,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    }
    store
        .upsert_page_bookmark(
            "book-1",
            Path::new("C:/books/book-1"),
            0,
            "Cover",
            Some("cover.png".to_owned()),
        )
        .unwrap();
    store
        .upsert_page_bookmark(
            "book-2",
            Path::new("C:/books/book-2.cbz"),
            3,
            "Page",
            Some("chapter/page.jpg".to_owned()),
        )
        .unwrap();

    let entries = store.all_page_bookmarks();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().any(|entry| entry.book_id == "book-1"));
    assert_eq!(store.clear_all_page_bookmarks().unwrap(), 2);
    assert!(store.all_page_bookmarks().is_empty());
    assert!(store.book_record("book-1").is_some());
    assert_eq!(store.clear_all_page_bookmarks().unwrap(), 0);
}

#[test]
fn settings_default_hides_status_bar() {
    assert!(!AppSettings::default().show_status_bar);
}

#[test]
fn settings_default_pins_top_bar() {
    assert!(AppSettings::default().top_bar_pinned);
}

#[test]
fn settings_default_resumes_by_file_identity() {
    assert!(AppSettings::default().resume_by_file_identity);
}

#[test]
fn settings_default_keeps_transition_off_for_parity() {
    assert!(!AppSettings::default().transition_effect);
    assert_eq!(
        AppSettings::default().page_transition_style,
        super::super::PageTransitionStyle::SlideFade
    );
}

#[test]
fn book_records_persist_across_store_instances() {
    let base = unique_base("persist-across");
    let mut store = store_at(&base);
    store
        .upsert_book_record(BookRecordInput {
            book_id: "book-1",
            title: "Book One",
            last_page: 5,
            last_page_name: Some("006.webp"),
            total_pages: 20,
            path: Path::new("C:/books/book-1.zip"),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    let reopened = store_at(&base);
    let position = reopened
        .reading_position("book-1", Path::new("C:/books/book-1.zip"), true)
        .expect("record persisted to its own file");
    assert_eq!(position.last_page, 5);
    assert_eq!(position.last_page_name.as_deref(), Some("006.webp"));
}

#[test]
fn cached_book_records_still_reflect_writes_and_deletions() {
    // The store keeps parsed records in memory so the bookmark popover does not
    // re-read every book file each frame. The cache must never answer with what
    // the file no longer says.
    let base = unique_base("record-cache");
    let mut store = store_at(&base);
    for (book_id, path) in [
        ("book-1", "C:/books/book-1.zip"),
        ("book-2", "C:/books/book-2.cbz"),
    ] {
        store
            .upsert_book_record(BookRecordInput {
                book_id,
                title: book_id,
                last_page: 0,
                last_page_name: None,
                total_pages: 20,
                path: Path::new(path),
                reading_direction: ReadingDirection::RightToLeft,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    }
    store
        .upsert_page_bookmark(
            "book-1",
            Path::new("C:/books/book-1.zip"),
            0,
            "Cover",
            Some("cover.png".to_owned()),
        )
        .unwrap();
    // Populate the whole-library cache, then keep mutating behind it.
    assert_eq!(store.all_page_bookmarks().len(), 1);

    store
        .upsert_page_bookmark("book-2", Path::new("C:/books/book-2.cbz"), 7, "Later", None)
        .unwrap();
    assert_eq!(
        store.all_page_bookmarks().len(),
        2,
        "a book written after the scan must still show up"
    );
    assert!(store.has_page_bookmark("book-2", Path::new("C:/books/book-2.cbz"), 7, None));

    store
        .remove_page_bookmark(
            "book-1",
            Path::new("C:/books/book-1.zip"),
            0,
            Some("cover.png"),
        )
        .unwrap();
    assert_eq!(store.all_page_bookmarks().len(), 1);
    assert!(!store.has_page_bookmark(
        "book-1",
        Path::new("C:/books/book-1.zip"),
        0,
        Some("cover.png")
    ));

    // The cache is not a substitute for the file: a fresh store sees the same.
    let reopened = store_at(&base);
    assert_eq!(reopened.all_page_bookmarks().len(), 1);
}

#[test]
fn immediate_write_keeps_another_books_deferred_update_pending() {
    let base = unique_base("switch-flush");
    let mut store = store_at(&base);
    let changed = store.upsert_book_record_deferred(BookRecordInput {
        book_id: "book-1",
        title: "Book One",
        last_page: 3,
        last_page_name: None,
        total_pages: 10,
        path: Path::new("C:/books/one.zip"),
        reading_direction: ReadingDirection::RightToLeft,
        fit_mode: FitMode::FitPage,
        manual_zoom: None,
        view_mode: None,
        strip_offset_frac: None,
        smart_spread_phase: 0,
    });
    assert!(changed);

    // Saving book-2 must not make book-1's failure part of book-2's result.
    store
        .upsert_book_record(BookRecordInput {
            book_id: "book-2",
            title: "Book Two",
            last_page: 1,
            last_page_name: None,
            total_pages: 10,
            path: Path::new("C:/books/two.zip"),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    let reopened = store_at(&base);
    assert!(reopened.book_record("book-1").is_none());
    assert_eq!(reopened.book_record("book-2").unwrap().last_page, 1);

    // The independent deferred write remains available to the normal timer or
    // shutdown flush instead of being discarded when another book is saved.
    store.flush().unwrap();
    let reopened = store_at(&base);
    assert_eq!(reopened.book_record("book-1").unwrap().last_page, 3);
    assert_eq!(reopened.book_record("book-2").unwrap().last_page, 1);
}

#[test]
fn recent_books_filters_pathless_resume_records_before_applying_the_limit() {
    let base = unique_base("recent-pathless-limit");
    let mut store = store_at(&base);
    for index in 0..2 {
        let book_id = format!("kept-{index}");
        let path = format!("C:/books/kept-{index}.cbz");
        store
            .upsert_book_record(BookRecordInput {
                book_id: &book_id,
                title: "Kept recent location",
                last_page: 0,
                last_page_name: None,
                total_pages: 1,
                path: Path::new(&path),
                reading_direction: ReadingDirection::RightToLeft,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    }

    store.state.settings.remember_recent_locations = false;
    for index in 0..10 {
        let book_id = format!("resume-only-{index}");
        let path = format!("C:/books/resume-only-{index}.cbz");
        store
            .upsert_book_record(BookRecordInput {
                book_id: &book_id,
                title: "Automatic resume only",
                last_page: 1,
                last_page_name: Some("002.jpg"),
                total_pages: 2,
                path: Path::new(&path),
                reading_direction: ReadingDirection::RightToLeft,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    }

    let recent = store.recent_books(8);
    assert_eq!(recent.len(), 2);
    assert!(recent
        .iter()
        .all(|record| record.book_id.starts_with("kept-") && !record.known_paths.is_empty()));
}

/// The menu shows a book's last path, so opening a known one puts it there.
#[test]
fn recent_books_offer_the_path_opened_last() {
    let base = unique_base("recent-reopened-path");
    let mut store = store_at(&base);
    for path in ["C:/a/003.jpg", "C:/a/005.jpg", "C:/a/003.jpg"] {
        save_page(&mut store, "folder:a", path, 2);
    }
    for store in [&store, &store_at(&base)] {
        assert_eq!(
            store.recent_books(8)[0].known_paths,
            ["C:/a/005.jpg", "C:/a/003.jpg"]
        );
    }

    // Eight paths are kept, and the first one is in use again.
    for copy in [0, 1, 2, 3, 4, 5, 6, 7, 0, 8] {
        save_page(&mut store, "zip:b", &format!("C:/{copy}.cbz"), 2);
    }
    assert_eq!(
        store_at(&base).recent_books(8)[0].known_paths,
        [2, 3, 4, 5, 6, 7, 0, 8].map(|copy| format!("C:/{copy}.cbz"))
    );
    drop(store);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn archive_page_name_cleanup_finds_resume_paths_when_recent_locations_are_disabled() {
    let base = unique_base("archive-name-cleanup-path-position");
    let mut store = store_at(&base);
    store.state.settings.remember_recent_locations = false;
    store
        .upsert_book_record(BookRecordInput {
            book_id: "archive-resume-only",
            title: "Archive resume only",
            last_page: 2,
            last_page_name: Some("003.jpg"),
            total_pages: 4,
            path: Path::new("C:/books/resume-only.cbz"),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    let before = store.book_record("archive-resume-only").unwrap();
    assert!(before.known_paths.is_empty());
    assert_eq!(store.clear_archive_page_names().unwrap(), 2);

    let after = store.book_record("archive-resume-only").unwrap();
    assert_eq!(after.last_page, 2);
    assert!(after.last_page_name.is_none());
    assert!(after
        .path_positions
        .values()
        .all(|position| position.last_page_name.is_none()));
}

#[test]
fn archive_page_name_cleanup_covers_7z_books_and_keeps_folders() {
    let base = unique_base("archive-name-cleanup-7z");
    let mut store = store_at(&base);
    for (book_id, path) in [
        ("comic-7z", "C:/books/comic.CB7"),
        ("generic-7z", "C:/books/pages.7z"),
        ("folder", "C:/books/folder"),
    ] {
        store
            .upsert_book_record(BookRecordInput {
                book_id,
                title: book_id,
                last_page: 1,
                last_page_name: Some("002.jpg"),
                total_pages: 3,
                path: Path::new(path),
                reading_direction: ReadingDirection::RightToLeft,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    }

    let recent = |store: &StateStore| -> Vec<String> {
        store
            .recent_books(8)
            .into_iter()
            .map(|record| record.book_id)
            .collect()
    };
    let order = recent(&store);
    assert_eq!(order, ["folder", "generic-7z", "comic-7z"]);
    // The record's name and its path position's name, for each 7z book.
    assert_eq!(store.clear_archive_page_names().unwrap(), 4);
    // Forgetting names is not reading: the recent books keep their order.
    assert_eq!(recent(&store), order);
    assert_eq!(recent(&store_at(&base)), order);
    for book_id in ["comic-7z", "generic-7z"] {
        let record = store.book_record(book_id).unwrap();
        assert_eq!(record.last_page, 1);
        assert!(record.last_page_name.is_none());
        assert!(record
            .path_positions
            .values()
            .all(|position| position.last_page_name.is_none()));
    }
    let folder = store.book_record("folder").unwrap();
    assert_eq!(folder.last_page_name.as_deref(), Some("002.jpg"));
}

#[test]
fn archive_page_name_cleanup_covers_rar_books() {
    let base = unique_base("archive-name-cleanup-rar");
    let mut store = store_at(&base);
    for (book_id, path) in [
        ("comic-rar", "C:/books/comic.CBR"),
        ("generic-rar", "C:/books/pages.rar"),
    ] {
        store
            .upsert_book_record(BookRecordInput {
                book_id,
                title: book_id,
                last_page: 1,
                last_page_name: Some("002.jpg"),
                total_pages: 3,
                path: Path::new(path),
                reading_direction: ReadingDirection::RightToLeft,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    }

    // The record's name and its path position's name, for each RAR book.
    assert_eq!(store.clear_archive_page_names().unwrap(), 4);
    for book_id in ["comic-rar", "generic-rar"] {
        let record = store.book_record(book_id).unwrap();
        assert_eq!(record.last_page, 1);
        assert!(record.last_page_name.is_none());
        assert!(record
            .path_positions
            .values()
            .all(|position| position.last_page_name.is_none()));
    }
}

#[test]
fn smoke_real_folder_book_resume_round_trip() {
    use suisuiview_source::source::open_source_from_path;

    let base = unique_base("smoke-folder");
    let comic = base.join("comic");
    write_test_png(&comic.join("001.png"), 32, 48);
    write_test_png(&comic.join("002.png"), 40, 40);
    write_test_png(&comic.join("003.png"), 24, 60);

    let (source, _forced) = open_source_from_path(&comic).expect("folder opens");
    assert_eq!(source.page_count(), 3);
    let book_id = source.book_id().to_owned();

    // Same content opened again yields the same identity (crux of the resume bug).
    let (again, _) = open_source_from_path(&comic).expect("folder reopens");
    assert_eq!(again.book_id(), book_id);

    // Save a reading position, then restore it from a fresh store instance.
    let store_dir = base.join("state");
    let mut store = store_at(&store_dir);
    store
        .upsert_book_record(BookRecordInput {
            book_id: &book_id,
            title: source.title(),
            last_page: 2,
            last_page_name: source.page_name(2),
            total_pages: source.page_count(),
            path: source.source_path(),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    let reopened = store_at(&store_dir);
    assert_eq!(
        reopened
            .reading_position(&book_id, source.source_path(), true)
            .expect("resume restored")
            .last_page,
        2
    );

    // Changing the folder contents changes the identity (fresh start, no stale resume).
    write_test_png(&comic.join("004.png"), 30, 30);
    let (edited, _) = open_source_from_path(&comic).expect("folder reopens after edit");
    assert_ne!(edited.book_id(), book_id);
}

#[test]
fn smoke_real_zip_book_resume_round_trip() {
    use suisuiview_source::source::open_source_from_path;

    let base = unique_base("smoke-zip");
    let archive = base.join("book.zip");
    write_test_zip(&archive, &["01.png", "02.png", "03.png"]);

    let (source, _forced) = open_source_from_path(&archive).expect("zip opens");
    assert_eq!(source.page_count(), 3);
    let book_id = source.book_id().to_owned();
    assert!(book_id.starts_with("zip:"));

    let store_dir = base.join("state");
    let mut store = store_at(&store_dir);
    store
        .upsert_book_record(BookRecordInput {
            book_id: &book_id,
            title: source.title(),
            last_page: 1,
            last_page_name: source.page_name(1),
            total_pages: source.page_count(),
            path: source.source_path(),
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    // Reopening the same archive from a fresh store restores the page (by name).
    let reopened = store_at(&store_dir);
    let position = reopened
        .reading_position(&book_id, source.source_path(), true)
        .expect("resume restored");
    assert_eq!(position.last_page, 1);
    assert_eq!(position.last_page_name.as_deref(), Some("02.png"));
}
#[test]
fn bookmark_background_read_reports_io_error_and_retries() {
    let store = test_store("bookmark-read-error");
    let database = store.path.clone();
    let base = database.parent().unwrap().to_path_buf();
    drop(store);
    // An unreadable library must not look like "no bookmarks left".
    let moved = base.join("moved.db");
    fs::rename(&database, &moved).unwrap();
    let background = StateStore {
        path: database.clone(),
        db: super::super::storage::Db::lazy(
            database.clone(),
            super::super::storage::BACKGROUND_BUSY_TIMEOUT,
        ),
        state: Default::default(),
        pending_books: Default::default(),
        state_dirty: false,
        books: Default::default(),
        startup_problem: None,
    };
    assert!(background.try_all_page_bookmarks().is_err());
    fs::rename(&moved, &database).unwrap();
    assert!(background.try_all_page_bookmarks().unwrap().is_empty());
    drop(background);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn bookmark_background_read_reports_malformed_current_record() {
    let store = test_store("bookmark-malformed-record");
    let conn = rusqlite::Connection::open(&store.path).unwrap();
    conn.execute(
        "INSERT INTO books (book_id, title, last_page, total_pages, reading_direction,
             fit_mode, smart_spread_phase, updated_at)
         VALUES ('book-1', 'Book', 'not a page', 2, 'RightToLeft', 'FitPage', 0, 1)",
        [],
    )
    .unwrap();
    assert!(store
        .try_page_bookmark_entries("book-1", Path::new("book.zip"))
        .is_err());
    drop(conn);
    let base = store.path.parent().unwrap().to_path_buf();
    drop(store);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn current_page_star_uses_opened_snapshot_without_database_reads() {
    let store = test_store("bookmark-display-snapshot");
    let record: super::BookRecord = serde_json::from_str(r#"{
        "book_id":"book-1","title":"Book","last_page":0,"total_pages":2,
        "known_paths":["book.zip"],"reading_direction":"RightToLeft","fit_mode":"FitPage","updated_at":1,
        "page_bookmarks":[{"page":0,"source_path":"book.zip","title":"Cover","pinned":false,"created_at":1,"updated_at":1}]
    }"#).unwrap();
    store
        .books
        .borrow_mut()
        .records
        .insert("book-1".to_owned(), record);
    // A stored redirect must not trigger per-frame I/O. Database-aware
    // consumers still resolve it; display uses the last locally
    // opened/mutated snapshot.
    let conn = rusqlite::Connection::open(&store.path).unwrap();
    conn.execute(
        "INSERT INTO book_redirects (old_book_id, new_book_id) VALUES ('book-1', 'book-2')",
        [],
    )
    .unwrap();
    // A legacy bookmark (no page name) still matches by index.
    assert!(store.cached_page_is_bookmarked("book-1", Path::new("book.zip"), 0, Some("001.jpg")));
    assert!(!store.cached_page_is_bookmarked("book-1", Path::new("book.zip"), 1, Some("002.jpg")));
    assert!(store
        .try_page_bookmark_entries("book-1", Path::new("book.zip"))
        .unwrap()
        .is_empty());
    drop(conn);
    let base = store.path.parent().unwrap().to_path_buf();
    drop(store);
    fs::remove_dir_all(base).unwrap();
}
