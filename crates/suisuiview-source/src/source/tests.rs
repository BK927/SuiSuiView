mod lzma;
mod compression;

use super::{
    classify_path, cmp_natural, open_source_from_path, read_file_bounded, BookSource, FolderSource,
    PageReadCompression, PageReadSourceKind, SourceError, SourceKind, ZipCbzSource,
};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;

#[test]
fn zip_book_id_survives_path_and_filename_changes() {
    let dir = temp_test_dir("same-cbz-id");
    let first = dir.join("first.cbz");
    let second = dir.join("renamed.cbz");

    write_test_zip(&first);
    fs::copy(&first, &second).unwrap();

    let first_source = ZipCbzSource::open(&first).unwrap();
    let second_source = ZipCbzSource::open(&second).unwrap();

    assert_eq!(first_source.book_id(), second_source.book_id());
}

#[test]
fn folder_book_id_uses_bounded_content_identity_not_only_name_and_size() {
    let first = temp_test_dir("folder-content-id-first");
    let second = temp_test_dir("folder-content-id-second");
    fs::write(first.join("page.jpg"), b"same-length-A").unwrap();
    fs::write(second.join("page.jpg"), b"same-length-B").unwrap();

    let first_source = FolderSource::open(&first).unwrap();
    let second_source = FolderSource::open(&second).unwrap();

    assert_ne!(first_source.book_id(), second_source.book_id());
}

#[test]
fn folder_identity_uses_the_v3_fingerprint() {
    let dir = temp_test_dir("folder-v3-id");
    fs::write(dir.join("page.jpg"), b"synthetic image contents").unwrap();

    let source = FolderSource::open(&dir).unwrap();

    assert!(source.book_id().starts_with("folder-v3:"));
}

#[test]
fn folder_sample_indices_span_first_to_last_and_cap_at_eight() {
    assert_eq!(super::folder_sample_indices(0), Vec::<usize>::new());
    assert_eq!(super::folder_sample_indices(5), vec![0, 1, 2, 3, 4]);
    let many = super::folder_sample_indices(200);
    assert_eq!(many.len(), 8);
    assert_eq!(many[0], 0);
    assert_eq!(*many.last().unwrap(), 199);
    assert!(many.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn folder_book_id_separates_bundle_sharing_first_pages_from_single_volume() {
    let single = temp_test_dir("folder-v3-single-vol");
    let bundle = temp_test_dir("folder-v3-bundle-vol");
    for i in 0..10 {
        let name = format!("page-{i:03}.jpg");
        let body = format!("shared-first-volume-page-{i:03}");
        fs::write(single.join(&name), &body).unwrap();
        fs::write(bundle.join(&name), &body).unwrap();
    }
    for i in 10..24 {
        fs::write(bundle.join(format!("page-{i:03}.jpg")), format!("extra-{i}")).unwrap();
    }
    let single_src = FolderSource::open(&single).unwrap();
    let bundle_src = FolderSource::open(&bundle).unwrap();
    assert_ne!(single_src.book_id(), bundle_src.book_id());
}

#[test]
fn bounded_file_read_rechecks_size_after_the_folder_scan() {
    let dir = temp_test_dir("folder-read-growth");
    let path = dir.join("page.jpg");
    fs::write(&path, b"four").unwrap();
    let source = FolderSource::open(&dir).unwrap();
    fs::write(&path, b"ninebytes").unwrap();

    let error = read_file_bounded(&path, 0, 8).unwrap_err();

    assert!(matches!(error, SourceError::Unsupported(_)));
    assert_eq!(source.page_byte_size(0), Some(4));
}

#[test]
fn bounded_file_read_accepts_the_exact_limit() {
    let dir = temp_test_dir("folder-read-limit");
    let path = dir.join("page.jpg");
    fs::write(&path, b"12345678").unwrap();

    assert_eq!(read_file_bounded(&path, 0, 8).unwrap(), b"12345678");
}

#[test]
fn folder_book_id_survives_copying_the_same_contents() {
    let first = temp_test_dir("folder-copy-id-first");
    let second = temp_test_dir("folder-copy-id-second");
    fs::write(first.join("page.jpg"), b"synthetic image contents").unwrap();
    fs::copy(first.join("page.jpg"), second.join("page.jpg")).unwrap();

    let first_source = FolderSource::open(&first).unwrap();
    let second_source = FolderSource::open(&second).unwrap();

    assert_eq!(first_source.book_id(), second_source.book_id());
}

#[test]
fn folder_book_id_samples_the_middle_of_large_same_size_pages() {
    let first = temp_test_dir("folder-large-id-first");
    let second = temp_test_dir("folder-large-id-second");
    let mut first_bytes = vec![b'x'; 20 * 1024];
    let mut second_bytes = first_bytes.clone();
    first_bytes[10 * 1024] = b'A';
    second_bytes[10 * 1024] = b'B';
    fs::write(first.join("page.jpg"), first_bytes).unwrap();
    fs::write(second.join("page.jpg"), second_bytes).unwrap();

    let first_source = FolderSource::open(&first).unwrap();
    let second_source = FolderSource::open(&second).unwrap();

    assert_ne!(first_source.book_id(), second_source.book_id());
}

#[test]
fn zip_source_filters_metadata_and_non_images() {
    let dir = temp_test_dir("zip-filter");
    let archive = dir.join("book.cbz");
    write_test_zip(&archive);

    let source = ZipCbzSource::open(&archive).unwrap();

    assert_eq!(source.page_count(), 3);
    assert_eq!(source.page_name(0), Some("chapter/page-001.jpg"));
    assert_eq!(source.page_name(1), Some("chapter/page-2.jpg"));
    assert_eq!(source.page_name(2), Some("chapter/page-10.jpg"));
}

const CHAPTERS: [&str; 4] = [
    "Chapter 1/001.jpg",
    "Chapter 1 Extra/001.jpg",
    "Chapter 1.5/001.jpg",
    "Chapter 2/001.jpg",
];

fn page_names(source: &dyn BookSource) -> Vec<String> {
    (0..source.page_count())
        .map(|index| source.page_name(index).unwrap().to_owned())
        .collect()
}

#[test]
fn zip_chapters_read_in_folder_order_under_their_old_book_id() {
    let dir = temp_test_dir("zip-chapter-order");
    let path = dir.join("book.cbz");
    write_stored_zip(&path, &CHAPTERS);

    let source = ZipCbzSource::open(&path).unwrap();

    assert_eq!(page_names(&source), CHAPTERS);
    for (index, name) in CHAPTERS.iter().enumerate() {
        assert_eq!(source.read_page(index).unwrap(), name.as_bytes());
    }
    // Reading positions and bookmarks are saved under the id over this order.
    let mut pages = source.pages.clone();
    pages.sort_by(|a, b| cmp_natural(&a.name, &b.name));
    assert_ne!(pages[0].name, CHAPTERS[0]);
    assert_eq!(source.book_id(), super::zip_book_id(&pages));
    drop(source);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn folder_chapters_read_in_folder_order_under_their_old_book_id() {
    let dir = temp_test_dir("folder-chapter-order");
    for name in CHAPTERS {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, name).unwrap();
    }

    let source = FolderSource::open(&dir).unwrap();

    assert_eq!(page_names(&source), CHAPTERS);
    let mut pages = Vec::new();
    super::collect_folder_pages(&dir, &dir, &mut pages).unwrap();
    pages.sort_by(|a, b| cmp_natural(&a.relative_name, &b.relative_name));
    assert_ne!(pages[0].relative_name, CHAPTERS[0]);
    assert_eq!(source.book_id(), super::folder_book_id(&pages));

    let refreshed = source.refresh_snapshot().unwrap().unwrap();
    assert_eq!(page_names(refreshed.as_ref()), CHAPTERS);
    assert_eq!(refreshed.book_id(), source.book_id());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_zip_opens_its_hidden_pages_only_when_it_has_no_others() {
    let dir = temp_test_dir("zip-hidden-folder");
    let open = |names: &[&str]| {
        let path = dir.join("book.cbz");
        write_stored_zip(&path, names);
        ZipCbzSource::open(&path)
    };

    let source = open(&[".hack GU v01/001.jpg", ".hack GU v01/._001.jpg"]).unwrap();
    assert_eq!(page_names(&source), [".hack GU v01/001.jpg"]);
    drop(source);
    let source = open(&["cover.jpg", ".thumbs/cover.jpg"]).unwrap();
    assert_eq!(page_names(&source), ["cover.jpg"]);
    drop(source);
    assert!(matches!(
        open(&["__MACOSX/._001.jpg", "notes.txt"]),
        Err(SourceError::NoPages(_))
    ));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn system_codec_formats_are_not_indexed_without_backend() {
    // With WIC, HEIC opens as an image and the Windows codec decides per page.
    let heic = if suisuiview_foundation::formats::WIC_DECODE {
        SourceKind::SingleImage
    } else {
        SourceKind::Unsupported
    };
    assert_eq!(classify_path(Path::new("photo.heic")), heic);
    assert_eq!(classify_path(Path::new("photo.nef")), heic);
    let avif = if suisuiview_foundation::formats::is_image_page_name("candidate.avif") {
        SourceKind::SingleImage
    } else {
        SourceKind::Unsupported
    };
    assert_eq!(classify_path(Path::new("candidate.avif")), avif);
}

#[test]
fn rar_books_open_like_zip_books_only_with_the_reader() {
    let reader = suisuiview_foundation::formats::is_rar_book_extension("rar");
    for name in ["book.rar", "book.CBR"] {
        assert_eq!(
            classify_path(Path::new(name)),
            if reader {
                SourceKind::ZipCbz
            } else {
                SourceKind::UnsupportedRar
            },
            "{name}"
        );
    }
    // A `.cbr` that holds ZIP data opens as the ZIP book it is.
    let dir = temp_test_dir("cbr-holding-zip");
    let cbr = dir.join("book.cbr");
    write_test_zip(&cbr);
    let opened = open_source_from_path(&cbr);
    if reader {
        let (source, _) = opened.unwrap();
        assert_eq!(source.page_count(), 3);
        assert!(source.book_id().starts_with("zip:"));
    } else {
        assert!(opened.is_err());
    }
    // Neither RAR nor ZIP.
    let text = dir.join("notes.cbr");
    fs::write(&text, b"not an archive").unwrap();
    let error = open_source_from_path(&text).err().unwrap();
    if reader {
        assert!(
            error.to_string().contains("neither a RAR nor a ZIP"),
            "{error}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn psd_is_indexed_and_ai_depends_on_native_feature() {
    assert_eq!(
        classify_path(Path::new("preview.psd")),
        SourceKind::SingleImage
    );
    assert_eq!(
        classify_path(Path::new("document.pdf")),
        SourceKind::Unsupported
    );
    assert_eq!(
        classify_path(Path::new("art.ai")),
        if cfg!(feature = "native-ai") {
            SourceKind::SingleImage
        } else {
            SourceKind::Unsupported
        }
    );
}

#[test]
fn folder_zip_and_cbz_report_same_pages_for_same_set() {
    let dir = temp_test_dir("source-kind-counts");
    let folder = dir.join("pages");
    fs::create_dir_all(&folder).unwrap();
    for name in ["page-10.jpg", "page-2.png", "page-001.webp"] {
        fs::write(folder.join(name), b"image-placeholder").unwrap();
    }

    let zip_path = dir.join("pages.zip");
    let cbz_path = dir.join("pages.cbz");
    write_three_page_zip(&zip_path);
    fs::copy(&zip_path, &cbz_path).unwrap();

    let folder_source = FolderSource::open(&folder).unwrap();
    let zip_source = ZipCbzSource::open(&zip_path).unwrap();
    let cbz_source = ZipCbzSource::open(&cbz_path).unwrap();

    assert_eq!(folder_source.page_count(), 3);
    assert_eq!(zip_source.page_count(), 3);
    assert_eq!(cbz_source.page_count(), 3);
    assert_eq!(folder_source.page_name(0), Some("page-001.webp"));
    assert_eq!(zip_source.page_name(0), Some("chapter/page-001.jpg"));
}

#[test]
fn opening_single_image_indexes_only_direct_siblings() {
    let dir = temp_test_dir("single-image-direct-siblings");
    fs::write(dir.join("page-002.png"), b"image-placeholder").unwrap();
    fs::write(dir.join("page-001.jpg"), b"image-placeholder").unwrap();
    let nested = dir.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("page-003.png"), b"image-placeholder").unwrap();
    fs::create_dir_all(dir.join("cover.jpg")).unwrap();

    let (source, forced_page) = open_source_from_path(&dir.join("page-002.png")).unwrap();

    assert_eq!(source.page_count(), 2);
    assert_eq!(source.page_name(0), Some("page-001.jpg"));
    assert_eq!(source.page_name(1), Some("page-002.png"));
    assert_eq!(forced_page, Some(1));
}

#[test]
fn opening_missing_single_image_does_not_fall_back_to_a_sibling() {
    let dir = temp_test_dir("missing-single-image");
    fs::write(dir.join("page-001.jpg"), b"image-placeholder").unwrap();
    let missing = dir.join("page-002.jpg");

    let result = open_source_from_path(&missing);

    assert!(matches!(
        result,
        Err(SourceError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
    ));
}

#[test]
fn opening_an_image_excluded_from_the_folder_index_returns_an_error() {
    let dir = temp_test_dir("unindexed-single-image");
    fs::write(dir.join("page-001.jpg"), b"image-placeholder").unwrap();
    let excluded = dir.join(".hidden-page.jpg");
    fs::write(&excluded, b"image-placeholder").unwrap();

    let result = open_source_from_path(&excluded);

    assert!(matches!(
        result,
        Err(SourceError::Unsupported(message))
            if message.contains("not an indexed page") && message.contains(".hidden-page.jpg")
    ));
}

#[test]
fn page_path_lookup_does_not_match_the_same_name_in_another_folder() {
    let first = temp_test_dir("same-name-first");
    let second = temp_test_dir("same-name-second");
    fs::write(first.join("page.jpg"), b"first").unwrap();
    fs::write(second.join("page.jpg"), b"second").unwrap();
    let source = FolderSource::open_direct(&first).unwrap();

    assert_eq!(source.page_index_for_path(&second.join("page.jpg")), None);
}

#[cfg(windows)]
#[test]
fn opening_single_image_accepts_windows_path_case_differences() {
    let dir = temp_test_dir("single-image-path-case");
    fs::write(dir.join("Page-001.PNG"), b"image-placeholder").unwrap();

    let (source, forced_page) = open_source_from_path(&dir.join("page-001.png")).unwrap();

    assert_eq!(source.page_count(), 1);
    assert_eq!(source.page_name(0), Some("Page-001.PNG"));
    assert_eq!(forced_page, Some(0));
}

#[test]
fn page_display_path_uses_real_files_for_folders_and_virtual_paths_for_archives() {
    let dir = temp_test_dir("page-paths");
    let folder = dir.join("pages");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("page-001.jpg"), b"image-placeholder").unwrap();
    let archive = dir.join("book.cbz");
    write_test_zip(&archive);

    let folder_source = FolderSource::open(&folder).unwrap();
    let zip_source = ZipCbzSource::open(&archive).unwrap();

    assert_eq!(
        folder_source.page_file_path(0),
        Some(folder.join("page-001.jpg"))
    );
    assert_eq!(
        zip_source.page_display_path(0),
        Some(format!("{}::chapter/page-001.jpg", archive.display()))
    );
}

#[test]
fn folder_refresh_keeps_its_cache_session_but_a_new_open_does_not() {
    let dir = temp_test_dir("folder-cache-session");
    fs::write(dir.join("page-001.jpg"), b"image-placeholder").unwrap();

    let source = FolderSource::open(&dir).unwrap();
    let initial_instance = source.source_instance_id();
    let initial_cache = source.source_cache_id();
    let refreshed = source.refresh_snapshot().unwrap().unwrap();
    let reopened = FolderSource::open(&dir).unwrap();

    assert_ne!(refreshed.source_instance_id(), initial_instance);
    assert_eq!(refreshed.source_cache_id(), initial_cache);
    assert_ne!(reopened.source_cache_id(), initial_cache);
}

#[test]
fn zip_page_read_hint_reports_compression_and_sizes() {
    let dir = temp_test_dir("zip-read-hint");
    let archive = dir.join("book.cbz");
    let file = File::create(&archive).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("stored/page-001.jpg", stored).unwrap();
    zip.write_all(b"stored").unwrap();
    zip.start_file("deflated/page-002.jpg", deflated).unwrap();
    zip.write_all(b"deflated deflated deflated").unwrap();
    zip.finish().unwrap();

    let source = ZipCbzSource::open(&archive).unwrap();
    let stored_hint = source.page_read_hint(1).unwrap();
    let deflated_hint = source.page_read_hint(0).unwrap();

    assert_eq!(stored_hint.source_kind, PageReadSourceKind::ZipCbz);
    assert_eq!(stored_hint.compression_method, PageReadCompression::Stored);
    assert_eq!(stored_hint.compression_state(), "stored");
    assert_eq!(stored_hint.uncompressed_size, Some(6));
    assert_eq!(stored_hint.compressed_size, Some(6));

    assert_eq!(deflated_hint.source_kind, PageReadSourceKind::ZipCbz);
    assert_eq!(
        deflated_hint.compression_method,
        PageReadCompression::Deflated
    );
    assert_eq!(deflated_hint.compression_state(), "compressed");
    assert_eq!(deflated_hint.uncompressed_size, Some(26));
}

#[test]
fn zip_background_reader_is_independent_and_snapshot_compatible() {
    let dir = temp_test_dir("zip-independent-reader");
    let archive = dir.join("book.cbz");
    write_test_zip(&archive);
    let source = ZipCbzSource::open(&archive).unwrap();

    assert!(!source.supports_concurrent_page_reads());
    let reopened = source
        .reopen_for_independent_reads()
        .unwrap()
        .expect("ZIP sources provide a separate reader");
    assert_eq!(reopened.book_id(), source.book_id());
    assert_eq!(reopened.page_count(), source.page_count());
    assert_eq!(reopened.read_page(0).unwrap(), source.read_page(0).unwrap());
}

#[test]
fn folder_sources_allow_concurrent_page_reads() {
    let dir = temp_test_dir("folder-concurrent-reader");
    fs::write(dir.join("page.jpg"), b"synthetic image contents").unwrap();
    let source = FolderSource::open(&dir).unwrap();

    assert!(source.supports_concurrent_page_reads());
    assert!(source.reopen_for_independent_reads().unwrap().is_none());
}

#[test]
fn a_damaged_header_of_another_entry_does_not_keep_an_archive_closed() {
    let dir = temp_test_dir("zip-damaged-entry");
    let archive = dir.join("book.cbz");
    write_test_zip(&archive);
    let mut bytes = std::fs::read(&archive).unwrap();
    // The text file's own header, not its entry in the central directory.
    let name = b"chapter/readme.txt";
    let at = bytes
        .windows(name.len())
        .position(|window| window == name)
        .unwrap();
    let header = at - 30;
    assert_eq!(&bytes[header..header + 4], b"PK\x03\x04");
    bytes[header..header + 4].fill(0);
    std::fs::write(&archive, bytes).unwrap();

    let source = ZipCbzSource::open(&archive).unwrap();
    assert_eq!(source.page_count(), 3);
    assert_eq!(source.read_page(0).unwrap(), b"one");
}

fn write_test_zip(path: &Path) {
    let file = File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    for (name, bytes) in [
        ("chapter/page-10.jpg", b"ten".as_slice()),
        ("chapter/page-2.jpg", b"two".as_slice()),
        ("chapter/page-001.jpg", b"one".as_slice()),
        ("chapter/readme.txt", b"skip".as_slice()),
        ("__MACOSX/chapter/._page-3.jpg", b"skip".as_slice()),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }

    zip.finish().unwrap();
}

/// Entries in reverse order, each holding its own name.
fn write_stored_zip(path: &Path, names: &[&str]) {
    let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for name in names.iter().rev() {
        zip.start_file(*name, options).unwrap();
        zip.write_all(name.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

fn write_three_page_zip(path: &Path) {
    let file = File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    for name in [
        "chapter/page-10.jpg",
        "chapter/page-2.png",
        "chapter/page-001.jpg",
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(b"image-placeholder").unwrap();
    }

    zip.finish().unwrap();
}

fn temp_test_dir(name: &str) -> std::path::PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("suisuiview-{name}-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
#[ignore = "synthetic release benchmark comparing folder-v3 8-page open vs all-page sampling"]
fn synthetic_folder_v3_open_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;

    const PAGES: usize = 200;
    const SAMPLES: usize = 21;

    let dir = temp_test_dir("folder-v3-bench");
    let payload = vec![0xA5u8; 32 * 1024];
    for idx in 0..PAGES {
        fs::write(dir.join(format!("page-{idx:04}.jpg")), &payload).unwrap();
    }

    let mut v3_us = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let t = Instant::now();
        let src = black_box(FolderSource::open(&dir).unwrap());
        v3_us.push(t.elapsed().as_micros());
        assert_eq!(src.page_count(), PAGES);
    }
    v3_us.sort_unstable();

    let mut all_sample_us = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let t = Instant::now();
        let mut pages = Vec::new();
        super::collect_folder_pages(&dir, &dir, &mut pages).unwrap();
        let mut acc = 0u64;
        for page in &pages {
            if let Some(sample) = super::folder_page_content_sample(&page.path, page.byte_size) {
                acc = acc.wrapping_add(u64::from(sample[0]));
            }
        }
        black_box(acc);
        all_sample_us.push(t.elapsed().as_micros());
    }
    all_sample_us.sort_unstable();

    let p95_idx = (SAMPLES * 95 / 100).min(SAMPLES - 1);
    println!(
        "{}",
        serde_json::json!({
            "benchmark": "synthetic_folder_v3_open",
            "pages": PAGES,
            "samples": SAMPLES,
            "v3_median_us": v3_us[SAMPLES / 2],
            "v3_p95_us": v3_us[p95_idx],
            "all_pages_sample_median_us": all_sample_us[SAMPLES / 2],
            "all_pages_sample_p95_us": all_sample_us[p95_idx],
        })
    );
    let _ = fs::remove_dir_all(dir);
}
