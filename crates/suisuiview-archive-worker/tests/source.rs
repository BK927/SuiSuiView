//! The viewer's `RarSource` with this worker binary, on libarchive's test
//! archives. They hold no images, so most tests treat every file as a page.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use suisuiview_source::source::{BookSource, RarSource, SourceError};

const WORKER: &str = env!("CARGO_BIN_EXE_suisuiview-archive-worker");

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn every_file(name: &str) -> RarSource {
    RarSource::open_every_file_with_worker(fixture(name), WORKER).unwrap()
}

fn message(error: SourceError) -> String {
    match error {
        SourceError::Unsupported(message)
        | SourceError::Archive {
            detail: message, ..
        } => message,
        other => panic!("expected an unsupported-file error, got {other:?}"),
    }
}

fn read_all(source: &RarSource, order: impl Iterator<Item = usize>) -> Vec<(usize, Vec<u8>)> {
    let mut pages: Vec<_> = order
        .map(|page| (page, source.read_page(page).unwrap()))
        .collect();
    pages.sort_by_key(|(page, _)| *page);
    pages
}

#[test]
fn a_solid_book_reads_the_same_in_any_order() {
    let source = every_file("test_read_format_rar5_solid.rar");
    let names: Vec<_> = (0..source.page_count())
        .map(|page| source.page_name(page).unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "test.bin",
            "test1.bin",
            "test2.bin",
            "test3.bin",
            "test4.bin",
            "test5.bin",
            "test6.bin"
        ]
    );
    assert!(source.book_id().starts_with("rar:"));
    let forward = read_all(&source, 0..7);
    let backward = read_all(&source, (0..7).rev());
    assert_eq!(forward, backward);
    for (page, bytes) in &forward {
        assert_eq!(Some(bytes.len() as u64), source.page_byte_size(*page));
    }
    // A separate source reads the same bytes with its own worker.
    let other = source.reopen_for_independent_reads().unwrap().unwrap();
    assert_eq!(other.book_id(), source.book_id());
    assert_eq!(other.read_page(6).unwrap(), forward[6].1);
    // A page prefix is the whole page, and the worker decodes the entries
    // before it in a solid archive.
    assert!(!source.reads_page_prefix_cheaply());
}

#[test]
fn rar4_and_rar5_books_with_the_same_files_differ_only_by_content() {
    let rar5 = every_file("test_read_format_rar5_multiple_files.rar");
    let solid = every_file("test_read_format_rar5_multiple_files_solid.rar");
    // Same names, sizes and CRCs: the same book, whatever the packing.
    assert_eq!(rar5.book_id(), solid.book_id());
    for page in 0..rar5.page_count() {
        assert_eq!(
            rar5.read_page(page).unwrap(),
            solid.read_page(page).unwrap()
        );
    }
    let rar4 = every_file("test_read_format_rar_compress_normal.rar");
    assert_ne!(rar4.book_id(), rar5.book_id());
    assert!(rar4.read_page(0).unwrap().starts_with(b"<!DOCTYPE"));
}

#[test]
fn non_ascii_names_survive() {
    let source = every_file("test_read_format_rar5_unicode.rar");
    assert_eq!(source.page_name(0), Some("\u{1f44b}\u{1f30e}.txt"));
    let rar4 = every_file("test_read_format_rar_unicode.rar");
    let display: Vec<_> = (0..rar4.page_count())
        .map(|page| rar4.page_display_name(page).unwrap().into_owned())
        .collect();
    assert!(
        display.contains(&"abcdefghijklmnopqrsテスト.txt".to_owned()),
        "{display:?}"
    );
    assert!(display
        .iter()
        .any(|name| name == "表だよ/漢字長いファイル名long-filename-in-漢字.txt"));
}

/// A book deleted while open: pages the open archive still reaches read as
/// before, the others fail one by one with a reason.
#[test]
fn a_book_deleted_while_open_fails_page_by_page() {
    let name = "test_read_format_rar5_solid.rar";
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("rar-source");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}-deleted-{name}", std::process::id()));
    std::fs::copy(fixture(name), &path).unwrap();
    let expected = read_all(&every_file(name), 0..7);
    let source = RarSource::open_every_file_with_worker(&path, WORKER).unwrap();
    assert_eq!(source.read_page(3).unwrap(), expected[3].1);

    std::fs::remove_file(&path).unwrap();
    for (page, bytes) in expected.iter().rev() {
        match source.read_page(*page) {
            Ok(read) => assert_eq!(&read, bytes, "page {page}"),
            Err(error) => {
                let text = message(error);
                assert!(text.contains("could not be read"), "page {page}: {text}");
            }
        }
    }
    assert!(source.reopen_for_independent_reads().is_err());
}

#[test]
fn encrypted_and_damaged_pages_fail_alone() {
    let source = every_file("test_read_format_rar5_encrypted.rar");
    let results: Vec<_> = (0..source.page_count())
        .map(|page| source.read_page(page))
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 2);
    for error in results.into_iter().filter_map(Result::err) {
        assert!(message(error).contains("password-protected"));
    }

    let damaged = every_file("test_read_format_rar5_bad_tables.rar");
    let error = message(damaged.read_page(0).unwrap_err());
    assert!(error.contains("damaged"), "{error}");
}

#[test]
fn books_the_reader_cannot_open_say_why() {
    for (name, expected) in [
        (
            "test_read_format_rar_encryption_header.rar",
            "password-protected",
        ),
        (
            "test_read_format_rar5_encrypted_filenames.rar",
            "password-protected",
        ),
        ("test_rar_multivolume_single_file.part1.rar", "multi-volume"),
        (
            "test_read_format_rar5_multiarchive_solid.part01.rar",
            "multi-volume",
        ),
        ("test_read_format_rar4_solid_encrypted.rar", "solid"),
        ("test_read_format_rar5_truncated_huff.rar", "damaged"),
    ] {
        let error = RarSource::open_with_worker(fixture(name), WORKER)
            .err()
            .unwrap();
        let text = message(error);
        assert!(text.contains(expected), "{name}: {text}");
        assert!(!text.contains("fixtures"), "no paths: {text}");
    }
    // Text files are not pages.
    let error = RarSource::open_with_worker(fixture("test_read_format_rar5_stored.rar"), WORKER)
        .err()
        .unwrap();
    assert!(matches!(error, SourceError::NoPages(_)));
}
