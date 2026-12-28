#[test]
fn adopt_record_for_path_rekeys_an_edited_folder_and_keeps_bookmarks() {
    let mut store = test_store("adopt-record-path");
    let folder = Path::new("C:/books/edited-folder");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder:before",
            title: "Edited Folder",
            last_page: 12,
            last_page_name: Some("013.jpg"),
            total_pages: 40,
            path: folder,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitWidth,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    store
        .upsert_page_bookmark("folder:before", folder, 12, "Scene", Some("013.jpg".into()))
        .unwrap();

    // One image was added, so the content fingerprint is a different book id.
    assert_eq!(
        store.adopt_record_for_path("folder:after", folder).unwrap(),
        BookRecordAdoption::Adopted
    );

    let adopted = store.book_record("folder:after").expect("re-keyed record");
    assert_eq!(adopted.last_page, 12);
    assert_eq!(adopted.last_page_name.as_deref(), Some("013.jpg"));
    assert_eq!(adopted.page_bookmarks.len(), 1);
    assert_eq!(adopted.page_bookmarks[0].title, "Scene");
    // The old id must not linger, or `page_bookmarks` would list the book twice.
    assert!(store.book_record("folder:before").is_none());
}

#[test]
fn adopt_record_reloads_the_source_before_rekeying() {
    let base = unique_base("adopt-record-fresh-source");
    let folder = Path::new("C:/books/edited-folder");
    let mut first = store_at(&base);
    first
        .upsert_book_record(BookRecordInput {
            book_id: "folder:before",
            title: "Edited Folder",
            last_page: 2,
            last_page_name: Some("003.jpg"),
            total_pages: 8,
            path: folder,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    assert!(first.book_record("folder:before").is_some());

    let mut second = store_at(&base);
    second
        .upsert_page_bookmark(
            "folder:before",
            folder,
            5,
            "Other window",
            Some("006.jpg".into()),
        )
        .unwrap();

    assert_eq!(
        first.adopt_record_for_path("folder:after", folder).unwrap(),
        BookRecordAdoption::Adopted
    );
    let reopened = store_at(&base);
    let adopted = reopened.book_record("folder:after").unwrap();
    assert_eq!(adopted.page_bookmarks.len(), 1);
    assert_eq!(adopted.page_bookmarks[0].title, "Other window");
    assert!(reopened.book_record("folder:before").is_none());
}

#[test]
fn stale_cross_process_resume_write_cannot_recreate_a_retired_identity() {
    let base = unique_base("adopt-stale-resume-redirect");
    let folder = Path::new("C:/books/edited-folder");
    let mut migrator = store_at(&base);
    migrator
        .upsert_book_record(BookRecordInput {
            book_id: "folder:before",
            title: "Edited Folder",
            last_page: 2,
            last_page_name: Some("003.jpg"),
            total_pages: 10,
            path: folder,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    migrator
        .upsert_page_bookmark(
            "folder:before",
            folder,
            2,
            "Manual mark",
            Some("003.jpg".into()),
        )
        .unwrap();

    let mut stale = store_at(&base);
    assert!(stale.upsert_book_record_deferred(BookRecordInput {
        book_id: "folder:before",
        title: "Edited Folder",
        last_page: 7,
        last_page_name: Some("008.jpg"),
        total_pages: 10,
        path: folder,
        reading_direction: ReadingDirection::RightToLeft,
        fit_mode: FitMode::FitWidth,
        manual_zoom: None,
        view_mode: None,
        strip_offset_frac: None,
        smart_spread_phase: 0,
    }));

    assert_eq!(
        migrator
            .adopt_record_for_path("folder-v2:after", folder)
            .unwrap(),
        BookRecordAdoption::Adopted
    );
    stale.flush().unwrap();

    let reopened = store_at(&base);
    assert!(reopened.book_record("folder:before").is_none());
    let adopted = reopened.book_record("folder-v2:after").unwrap();
    assert_eq!(adopted.last_page, 2);
    assert_eq!(adopted.last_page_name.as_deref(), Some("003.jpg"));
    assert_eq!(adopted.page_bookmarks.len(), 1);
    assert_eq!(
        reopened.stored_redirect("folder:before").as_deref(),
        Some("folder-v2:after")
    );
}

#[test]
fn stale_cross_process_manual_write_reports_the_retired_record_instead_of_recreating_it() {
    let base = unique_base("adopt-stale-manual-redirect");
    let folder = Path::new("C:/books/edited-folder");
    let mut migrator = store_at(&base);
    migrator
        .upsert_book_record(BookRecordInput {
            book_id: "folder:before",
            title: "Edited Folder",
            last_page: 2,
            last_page_name: None,
            total_pages: 10,
            path: folder,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    let mut stale = store_at(&base);
    assert!(stale.book_record("folder:before").is_some());

    assert_eq!(
        migrator
            .adopt_record_for_path("folder-v2:after", folder)
            .unwrap(),
        BookRecordAdoption::Adopted
    );
    let error = stale
        .upsert_page_bookmark("folder:before", folder, 5, "Stale mark", None)
        .unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    let reopened = store_at(&base);
    assert!(reopened.book_record("folder:before").is_none());
    assert!(reopened.page_bookmarks("folder-v2:after").is_empty());
}

#[test]
fn returning_to_an_old_content_identity_reactivates_it_without_a_redirect_cycle() {
    let base = unique_base("adopt-content-id-round-trip");
    let folder = Path::new("C:/books/edited-folder");
    let mut store = store_at(&base);
    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder-v2:a",
            title: "Folder A",
            last_page: 2,
            last_page_name: Some("003.jpg"),
            total_pages: 10,
            path: folder,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    assert_eq!(
        store.adopt_record_for_path("folder-v2:b", folder).unwrap(),
        BookRecordAdoption::Adopted
    );
    assert_eq!(
        store.adopt_record_for_path("folder-v2:a", folder).unwrap(),
        BookRecordAdoption::Adopted
    );

    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder-v2:a",
            title: "Folder A again",
            last_page: 6,
            last_page_name: Some("007.jpg"),
            total_pages: 10,
            path: folder,
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitWidth,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    store
        .upsert_page_bookmark("folder-v2:a", folder, 6, "Round trip mark", None)
        .unwrap();

    let reopened = store_at(&base);
    let active = reopened.book_record("folder-v2:a").unwrap();
    assert_eq!(active.last_page, 6);
    assert_eq!(active.page_bookmarks.len(), 1);
    assert!(reopened.stored_redirect("folder-v2:a").is_none());
    assert_eq!(
        reopened.stored_redirect("folder-v2:b").as_deref(),
        Some("folder-v2:a")
    );
}

#[test]
fn a_copy_of_retired_content_saves_again_when_it_is_opened_elsewhere() {
    let base = unique_base("adopt-retired-copy");
    let original = Path::new("C:/books/original");
    let backup = Path::new("D:/backup/original");
    fn position<'a>(book_id: &'a str, page: usize, path: &'a Path) -> BookRecordInput<'a> {
        BookRecordInput {
            book_id,
            title: "Copied folder",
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
        }
    }
    let mut store = store_at(&base);
    store
        .upsert_book_record(position("folder:full", 2, original))
        .unwrap();
    // Deleting a page changes the original folder's identity and retires the
    // old one, which the untouched backup copy still has.
    assert_eq!(
        store
            .adopt_record_for_path("folder:edited", original)
            .unwrap(),
        BookRecordAdoption::Adopted
    );
    assert!(store.stored_redirect("folder:full").is_some());

    assert_eq!(
        store.adopt_record_for_path("folder:full", backup).unwrap(),
        BookRecordAdoption::NotNeeded
    );
    store
        .upsert_book_record(position("folder:full", 7, backup))
        .unwrap();
    store
        .upsert_page_bookmark("folder:full", backup, 7, "Backup mark", None)
        .unwrap();

    let reopened = store_at(&base);
    assert!(reopened.stored_redirect("folder:full").is_none());
    let copy = reopened.book_record("folder:full").unwrap();
    assert_eq!(copy.last_page, 7);
    assert_eq!(copy.page_bookmarks.len(), 1);
    // The edited original keeps the record that moved to it.
    let edited = reopened.book_record("folder:edited").unwrap();
    assert_eq!(edited.last_page, 2);
    assert!(edited.page_bookmarks.is_empty());
}

#[test]
fn adopt_record_leaves_an_unreadable_candidate_untouched() {
    let base = unique_base("adopt-record-error");
    let folder = Path::new("C:/books/edited-folder");
    let mut store = store_at(&base);
    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder:before",
            title: "Edited Folder",
            last_page: 2,
            last_page_name: Some("003.jpg"),
            total_pages: 8,
            path: folder,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    assert!(store.book_record("folder:before").is_some());

    // A row another build left with a value this one cannot decode.
    let conn = rusqlite::Connection::open(&store.path).unwrap();
    conn.execute(
        "UPDATE books SET total_pages = 'eight' WHERE book_id = 'folder:before'",
        [],
    )
    .unwrap();

    // Path discovery skips records it cannot read, so an unreadable record is
    // never re-keyed, merged or rewritten.
    let adoption = store.adopt_record_for_path("folder:after", folder).unwrap();
    assert_eq!(adoption, BookRecordAdoption::NotNeeded);
    assert!(store.book_record("folder:after").is_none());
    let total: String = conn
        .query_row(
            "SELECT total_pages FROM books WHERE book_id = 'folder:before'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(total, "eight");
}

#[test]
fn adopt_record_merges_into_a_destination_for_another_path() {
    let base = unique_base("adopt-record-destination-race");
    let old_path = Path::new("C:/books/edited-folder");
    let destination_path = Path::new("D:/books/destination");
    let mut first = store_at(&base);
    first
        .upsert_book_record(BookRecordInput {
            book_id: "folder:before",
            title: "Old",
            last_page: 2,
            last_page_name: None,
            total_pages: 8,
            path: old_path,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    assert!(first.book_record("folder:after").is_none());

    let mut second = store_at(&base);
    second
        .upsert_book_record(BookRecordInput {
            book_id: "folder:after",
            title: "Destination",
            last_page: 6,
            last_page_name: None,
            total_pages: 12,
            path: destination_path,
            reading_direction: ReadingDirection::RightToLeft,
            fit_mode: FitMode::FitWidth,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();
    second
        .upsert_page_bookmark(
            "folder:after",
            destination_path,
            6,
            "Destination manual mark",
            None,
        )
        .unwrap();

    assert_eq!(
        first
            .adopt_record_for_path("folder:after", old_path)
            .unwrap(),
        BookRecordAdoption::Adopted
    );
    let reopened = store_at(&base);
    let destination = reopened.book_record("folder:after").unwrap();
    assert_eq!(destination.title, "Destination");
    assert!(destination
        .path_positions
        .contains_key(old_path.to_string_lossy().as_ref()));
    assert!(destination
        .path_positions
        .contains_key(destination_path.to_string_lossy().as_ref()));
    assert_eq!(destination.page_bookmarks.len(), 1);
    assert_eq!(
        destination.page_bookmarks[0].title,
        "Destination manual mark"
    );
    assert!(reopened.book_record("folder:before").is_none());
}

#[test]
fn adopt_record_for_path_does_nothing_when_the_id_already_resolves() {
    let mut store = test_store("adopt-record-existing");
    let folder = Path::new("C:/books/intact-folder");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder:intact",
            title: "Intact",
            last_page: 3,
            last_page_name: None,
            total_pages: 10,
            path: folder,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    assert_eq!(
        store
            .adopt_record_for_path("folder:intact", folder)
            .unwrap(),
        BookRecordAdoption::NotNeeded
    );
    assert_eq!(store.book_record("folder:intact").unwrap().last_page, 3);
}

#[test]
fn adopt_record_for_path_ignores_records_from_other_paths() {
    let mut store = test_store("adopt-record-other-path");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder:elsewhere",
            title: "Elsewhere",
            last_page: 7,
            last_page_name: None,
            total_pages: 20,
            path: Path::new("C:/books/elsewhere"),
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    assert_eq!(
        store
            .adopt_record_for_path("folder:new", Path::new("C:/books/unrelated"),)
            .unwrap(),
        BookRecordAdoption::NotNeeded
    );
    assert!(store.book_record("folder:new").is_none());
    assert!(store.book_record("folder:elsewhere").is_some());
}

#[test]
fn adopt_record_does_not_trust_a_moved_legacy_fingerprint_without_path_proof() {
    let mut store = test_store("adopt-moved-legacy");
    let old_path = Path::new("C:/books/old-location");
    let moved_path = Path::new("D:/books/new-location");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder:legacy",
            title: "Legacy Folder",
            last_page: 4,
            last_page_name: Some("005.jpg"),
            total_pages: 10,
            path: old_path,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
        })
        .unwrap();

    assert_eq!(
        store
            .adopt_record_for_path("folder-v2:new", moved_path)
            .unwrap(),
        BookRecordAdoption::NotNeeded
    );
    assert!(store.book_record("folder:legacy").is_some());
    assert!(store.book_record("folder-v2:new").is_none());
}

#[test]
fn adopt_record_refuses_to_move_other_copy_scopes() {
    let mut store = test_store("adopt-multiple-scopes");
    let first_path = Path::new("C:/books/copy-a");
    let second_path = Path::new("D:/books/copy-b");
    for (path, page) in [(first_path, 2), (second_path, 6)] {
        store
            .upsert_book_record(BookRecordInput {
                book_id: "folder:shared",
                title: "Copied Folder",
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
    store
        .upsert_page_bookmark("folder:shared", second_path, 6, "Other copy mark", None)
        .unwrap();

    assert_eq!(
        store
            .adopt_record_for_path("folder-v2:edited-a", first_path)
            .unwrap(),
        BookRecordAdoption::Conflict
    );
    let source = store.book_record("folder:shared").unwrap();
    assert_eq!(source.path_positions.len(), 2);
    assert_eq!(source.page_bookmarks.len(), 1);
    assert!(store.book_record("folder-v2:edited-a").is_none());
}

fn save_mark(store: &mut StateStore, book_id: &str, path: &str, page: usize, name: Option<&str>) {
    store
        .upsert_page_bookmark(
            book_id,
            Path::new(path),
            page,
            format!("{book_id} {page}"),
            name.map(str::to_owned),
        )
        .unwrap();
}

/// Opening a folder through one of its images stores the image's path in the
/// folder's record. It is the same book, so its places move along.
#[test]
fn a_folder_also_opened_through_an_image_moves_whole_when_it_changes() {
    let base = unique_base("adopt-folder-and-image");
    let (folder, image) = ("C:/books/f", "C:/books/f/003.jpg");
    let mut store = store_at(&base);
    save_page(&mut store, "folder:before", folder, 12);
    save_page(&mut store, "folder:before", image, 2);
    save_mark(&mut store, "folder:before", folder, 12, Some("013.jpg"));
    save_mark(&mut store, "folder:before", image, 4, Some("005.jpg"));

    // It must keep working for every later change, too.
    for book_id in ["folder-v2:after", "folder-v2:again"] {
        assert_eq!(
            store
                .adopt_record_for_path(book_id, Path::new(folder))
                .unwrap(),
            BookRecordAdoption::Adopted
        );
        let record = store_at(&base).book_record(book_id).unwrap();
        assert_eq!(record.path_positions[folder].last_page, 12);
        assert_eq!(record.path_positions[image].last_page, 2);
        assert_eq!(record.known_paths, [image, folder]);
        let mut marks: Vec<(&str, Option<&str>)> = record
            .page_bookmarks
            .iter()
            .map(|mark| (mark.source_path.as_str(), mark.page_name.as_deref()))
            .collect();
        marks.sort_unstable();
        assert_eq!(marks, [(folder, Some("013.jpg")), (image, Some("005.jpg"))]);
    }
    assert!(store.book_record("folder:before").is_none());
    drop(store);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_changed_folder_opened_through_an_image_first_still_gets_its_places_back() {
    let base = unique_base("adopt-image-first");
    let (folder, image) = ("C:/books/f", "C:/books/f/003.jpg");
    let mut store = store_at(&base);
    save_page(&mut store, "folder:before", folder, 12);
    save_page(&mut store, "folder:before", image, 2);
    save_mark(&mut store, "folder:before", image, 2, Some("003.jpg"));
    save_mark(&mut store, "folder:before", image, 4, Some("005.jpg"));
    // Saved before bookmarks remembered page names.
    save_mark(&mut store, "folder:before", image, 3, None);

    // The image proves nothing about the whole folder.
    assert_eq!(
        store
            .adopt_record_for_path("folder-v2:after", Path::new(image))
            .unwrap(),
        BookRecordAdoption::Conflict
    );
    save_page(&mut store, "folder-v2:after", image, 3);
    save_mark(&mut store, "folder-v2:after", image, 3, Some("003.jpg"));

    assert_eq!(
        store
            .adopt_record_for_path("folder-v2:after", Path::new(folder))
            .unwrap(),
        BookRecordAdoption::Adopted
    );
    let record = store.book_record("folder-v2:after").unwrap();
    assert_eq!(record.path_positions[folder].last_page, 12);
    assert_eq!(record.path_positions[image].last_page, 3);
    assert_eq!(record.known_paths, [image, folder]);
    let mut marks: Vec<(Option<&str>, &str)> = record
        .page_bookmarks
        .iter()
        .map(|mark| (mark.page_name.as_deref(), mark.title.as_str()))
        .collect();
    marks.sort_unstable();
    // The page marked in both records keeps the mark of the open book.
    assert_eq!(
        marks,
        [
            (None, "folder:before 3"),
            (Some("003.jpg"), "folder-v2:after 3"),
            (Some("005.jpg"), "folder:before 4"),
        ]
    );
    assert!(record
        .page_bookmarks
        .iter()
        .all(|mark| mark.source_path == image));
    drop(store);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn only_images_directly_in_a_folder_belong_to_its_scope() {
    let base = unique_base("adopt-folder-scope");
    let mut store = store_at(&base);
    // A copy in a subfolder, an image of that copy and one beside the folder.
    for (index, other) in ["f/copy", "f/copy/003.jpg", "003.jpg"].iter().enumerate() {
        let root = format!("C:/books/{index}");
        let folder = format!("{root}/f");
        let before = format!("folder:before-{index}");
        save_page(&mut store, &before, &folder, 12);
        save_page(&mut store, &before, &format!("{root}/{other}"), 2);
        assert_eq!(
            store
                .adopt_record_for_path(&format!("folder-v2:after-{index}"), Path::new(&folder))
                .unwrap(),
            BookRecordAdoption::Conflict,
            "{other}"
        );
        assert_eq!(store.book_record(&before).unwrap().path_positions.len(), 2);
    }
    drop(store);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn adopt_record_keeps_both_records_when_current_path_bookmarks_conflict() {
    let mut store = test_store("adopt-manual-conflict");
    let folder = Path::new("C:/books/folder");
    for (book_id, page) in [("folder:legacy", 2), ("folder-v2:new", 4)] {
        store
            .upsert_book_record(BookRecordInput {
                book_id,
                title: "Folder",
                last_page: page,
                last_page_name: None,
                total_pages: 10,
                path: folder,
                reading_direction: ReadingDirection::LeftToRight,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    }
    store
        .upsert_page_bookmark("folder:legacy", folder, 2, "Legacy mark", None)
        .unwrap();

    // The destination already owns this path, so nothing is re-keyed into it.
    assert_eq!(
        store
            .adopt_record_for_path("folder-v2:new", folder)
            .unwrap(),
        BookRecordAdoption::NotNeeded
    );
    assert_eq!(store.page_bookmarks("folder:legacy").len(), 1);
    assert!(store.page_bookmarks("folder-v2:new").is_empty());
}

#[test]
fn adopt_record_does_not_pick_the_newest_of_ambiguous_candidates() {
    let mut store = test_store("adopt-ambiguous");
    let folder = Path::new("C:/books/folder");
    for (book_id, page) in [("folder:first", 1), ("folder:second", 7)] {
        store
            .upsert_book_record(BookRecordInput {
                book_id,
                title: "Folder",
                last_page: page,
                last_page_name: None,
                total_pages: 10,
                path: folder,
                reading_direction: ReadingDirection::LeftToRight,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    }

    assert_eq!(
        store
            .adopt_record_for_path("folder-v2:new", folder)
            .unwrap(),
        BookRecordAdoption::Ambiguous
    );
    assert!(store.book_record("folder:first").is_some());
    assert!(store.book_record("folder:second").is_some());
    assert!(store.book_record("folder-v2:new").is_none());
}

#[test]
fn manual_only_adoption_does_not_invent_an_automatic_resume_position() {
    let mut store = test_store("adopt-manual-domain-only");
    let folder = Path::new("C:/books/folder");
    store
        .upsert_book_record(BookRecordInput {
            book_id: "folder:legacy",
            title: "Folder",
            last_page: 8,
            last_page_name: Some("009.jpg"),
            total_pages: 10,
            path: folder,
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitWidth,
            manual_zoom: Some(1.5),
            view_mode: Some("double"),
            strip_offset_frac: None,
            smart_spread_phase: 1,
        })
        .unwrap();
    store
        .upsert_page_bookmark(
            "folder:legacy",
            folder,
            8,
            "Manual mark",
            Some("009.jpg".into()),
        )
        .unwrap();
    store
        .mutate_book_record("folder:legacy", |record| {
            record.path_positions.clear();
            ((), true)
        })
        .unwrap();

    assert_eq!(
        store
            .adopt_record_for_path("folder-v2:new", folder)
            .unwrap(),
        BookRecordAdoption::Adopted
    );
    let adopted = store.book_record("folder-v2:new").unwrap();
    assert_eq!(adopted.page_bookmarks.len(), 1);
    assert_eq!(adopted.last_page, 0);
    assert_eq!(adopted.last_page_name, None);
    assert_eq!(adopted.reading_direction, ReadingDirection::RightToLeft);
    assert_eq!(adopted.fit_mode, FitMode::FitPage);
    assert_eq!(adopted.manual_zoom, None);
    assert_eq!(adopted.view_mode, None);
    assert_eq!(adopted.smart_spread_phase, 0);
}

#[test]
fn manual_bookmark_shell_does_not_create_an_automatic_resume_position() {
    let mut store = test_store("manual-bookmark-shell");
    let folder = Path::new("C:/books/folder");

    store
        .ensure_book_record_shell("folder-v2:manual", "Folder", 10)
        .unwrap();
    store
        .upsert_page_bookmark(
            "folder-v2:manual",
            folder,
            7,
            "Manual mark",
            Some("008.jpg".into()),
        )
        .unwrap();

    let record = store.book_record("folder-v2:manual").unwrap();
    assert!(record.known_paths.is_empty());
    assert!(record.path_positions.is_empty());
    assert_eq!(record.page_bookmarks.len(), 1);
    assert!(store
        .reading_position("folder-v2:manual", folder, true)
        .is_none());
    assert!(store
        .reading_position("folder-v2:manual", folder, false)
        .is_none());
}

#[test]
fn metadata_shell_flushes_an_existing_deferred_automatic_position() {
    let base = unique_base("metadata-shell-pending-resume");
    let mut store = store_at(&base);
    let folder = Path::new("C:/books/folder");
    assert!(store.upsert_book_record_deferred(BookRecordInput {
        book_id: "folder-v2:pending",
        title: "Folder",
        last_page: 5,
        last_page_name: Some("006.jpg"),
        total_pages: 10,
        path: folder,
        reading_direction: ReadingDirection::LeftToRight,
        fit_mode: FitMode::FitWidth,
        manual_zoom: None,
        view_mode: None,
        strip_offset_frac: None,
        smart_spread_phase: 0,
    }));

    store
        .ensure_book_record_shell("folder-v2:pending", "Folder", 10)
        .unwrap();

    let reopened = store_at(&base);
    let position = reopened
        .reading_position("folder-v2:pending", folder, false)
        .unwrap();
    assert_eq!(position.last_page, 5);
    assert_eq!(position.last_page_name.as_deref(), Some("006.jpg"));
}

/// The newer of two saved positions wins, so a clock that was wrong once must
/// not make every later position lose.
#[test]
fn a_position_saved_after_the_clock_was_set_back_is_kept() {
    let base = unique_base("clock-set-back");
    let path = Path::new("C:/books/clock.cbz");
    let save = |store: &mut StateStore, last_page| {
        store
            .upsert_book_record(BookRecordInput {
                book_id: "clock",
                title: "Clock",
                last_page,
                last_page_name: None,
                total_pages: 40,
                path,
                reading_direction: ReadingDirection::LeftToRight,
                fit_mode: FitMode::FitPage,
                manual_zoom: None,
                view_mode: None,
                strip_offset_frac: None,
                smart_spread_phase: 0,
            })
            .unwrap();
    };
    let mut store = store_at(&base);
    save(&mut store, 5);
    let next_year = super::super::now_unix_nanos() + 365 * 24 * 60 * 60 * 1_000_000_000;
    {
        let mut books = store.books.borrow_mut();
        let record = books.records.get_mut("clock").unwrap();
        record.updated_at = next_year;
        for position in record.path_positions.values_mut() {
            position.updated_at = next_year;
        }
    }
    save(&mut store, 9);
    let saved = store.book_record("clock").unwrap();
    assert_eq!(saved.last_page, 9);
    assert!(saved.updated_at > next_year);
    assert!(saved
        .path_positions
        .values()
        .all(|position| position.updated_at > next_year));
}
