use super::SevenZSource;
use crate::source::{
    classify_path, open_source_from_path, ArchiveProblem, BookSource, PageReadCompression,
    PageReadSourceKind, SourceError, SourceKind,
};
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn temp_dir(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("suisuiview-7z-{name}-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Incompressible bytes, like JPEG data, distinct per seed.
fn page_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Layout {
    Solid,
    OneBlockPerEntry,
}

fn archive_bytes(entries: &[(&str, Vec<u8>)], layout: Layout, method: EncoderMethod) -> Vec<u8> {
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    writer.set_content_methods(vec![EncoderConfiguration::new(method)]);
    writer.set_encrypt_header(false);
    match layout {
        Layout::Solid => {
            let names = entries
                .iter()
                .map(|(name, _)| ArchiveEntry::new_file(name))
                .collect();
            let readers = entries
                .iter()
                .map(|(_, bytes)| Cursor::new(bytes.clone()).into())
                .collect();
            writer.push_archive_entries(names, readers).unwrap();
        }
        Layout::OneBlockPerEntry => {
            for (name, bytes) in entries {
                writer
                    .push_archive_entry(ArchiveEntry::new_file(name), Some(Cursor::new(bytes)))
                    .unwrap();
            }
        }
    }
    writer.finish().unwrap().into_inner()
}

fn write_archive(
    path: &Path,
    entries: &[(&str, Vec<u8>)],
    layout: Layout,
    method: EncoderMethod,
) -> Vec<u8> {
    let bytes = archive_bytes(entries, layout, method);
    fs::write(path, &bytes).unwrap();
    bytes
}

fn numbered_pages(count: usize, len: usize) -> Vec<(String, Vec<u8>)> {
    (0..count)
        .map(|index| {
            (
                format!("pages/{:03}.jpg", index + 1),
                page_bytes(index as u64 + 1, len),
            )
        })
        .collect()
}

fn as_entries(pages: &[(String, Vec<u8>)]) -> Vec<(&str, Vec<u8>)> {
    pages
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.clone()))
        .collect()
}

#[test]
fn pages_sort_naturally_and_skip_hidden_and_non_image_entries() {
    let dir = temp_dir("order");
    let path = dir.join("book.cb7");
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    writer.set_encrypt_header(false);
    writer
        .push_archive_entry::<Cursor<Vec<u8>>>(ArchiveEntry::new_directory("sub"), None)
        .unwrap();
    for (name, seed) in [
        ("page10.jpg", 10),
        ("page2.jpg", 2),
        ("page1.jpg", 1),
        ("__MACOSX/._page1.jpg", 90),
        (".hidden.png", 91),
        ("notes.txt", 92),
        ("sub/page3.png", 3),
    ] {
        writer
            .push_archive_entry(
                ArchiveEntry::new_file(name),
                Some(Cursor::new(page_bytes(seed, 64))),
            )
            .unwrap();
    }
    fs::write(&path, writer.finish().unwrap().into_inner()).unwrap();

    let source = SevenZSource::open(&path).unwrap();
    let names: Vec<_> = (0..source.page_count())
        .map(|index| source.page_name(index).unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        ["page1.jpg", "page2.jpg", "page10.jpg", "sub/page3.png"]
    );
    assert_eq!(source.title(), "book");
    assert_eq!(source.read_page(1).unwrap(), page_bytes(2, 64));
    assert_eq!(
        source.page_display_path(0).unwrap(),
        format!("{}::page1.jpg", path.display())
    );
}

#[test]
fn book_id_survives_rename_and_follows_contents() {
    let dir = temp_dir("identity");
    let pages = numbered_pages(3, 256);
    let first = dir.join("first.cb7");
    write_archive(
        &first,
        &as_entries(&pages),
        Layout::Solid,
        EncoderMethod::LZMA2,
    );
    let renamed = dir.join("moved").join("renamed.7z");
    fs::create_dir_all(renamed.parent().unwrap()).unwrap();
    fs::copy(&first, &renamed).unwrap();

    let mut changed_pages = pages.clone();
    changed_pages[1].1 = page_bytes(99, 256);
    let changed = dir.join("changed.cb7");
    write_archive(
        &changed,
        &as_entries(&changed_pages),
        Layout::Solid,
        EncoderMethod::LZMA2,
    );

    let first = SevenZSource::open(&first).unwrap();
    let renamed = SevenZSource::open(&renamed).unwrap();
    let changed = SevenZSource::open(&changed).unwrap();
    assert!(first.book_id().starts_with("7z:"));
    assert_eq!(first.book_id(), renamed.book_id());
    assert_ne!(first.book_id(), changed.book_id());
}

#[test]
fn solid_pages_read_back_in_any_order() {
    let dir = temp_dir("solid-order");
    let path = dir.join("solid.cb7");
    let pages = numbered_pages(12, 3000);
    write_archive(
        &path,
        &as_entries(&pages),
        Layout::Solid,
        EncoderMethod::LZMA2,
    );
    let source = SevenZSource::open(&path).unwrap();
    assert_eq!(source.page_count(), 12);
    assert_eq!(
        source.page_read_hint(0).unwrap().source_kind,
        PageReadSourceKind::SevenZ
    );
    assert_eq!(
        source.page_read_hint(0).unwrap().compression_method,
        PageReadCompression::Lzma2
    );

    let order = [0, 1, 2, 11, 5, 4, 3, 10, 0, 7, 6, 9, 8, 1];
    for index in order {
        assert_eq!(
            source.read_page(index).unwrap(),
            pages[index].1,
            "page {index}"
        );
    }
    assert_eq!(source.read_page_prefix(3, 10).unwrap(), pages[3].1[..10]);
    // That prefix cost decoding the block up to and through page 3.
    assert!(!source.reads_page_prefix_cheaply());
}

#[test]
fn reading_a_solid_book_front_to_back_decodes_its_block_once() {
    let dir = temp_dir("solid-once");
    let path = dir.join("solid.cb7");
    // 40 MiB of pages, more than the page cache keeps.
    let pages = numbered_pages(40, 1024 * 1024);
    write_archive(
        &path,
        &as_entries(&pages),
        Layout::Solid,
        EncoderMethod::COPY,
    );
    let source = SevenZSource::open(&path).unwrap();

    for (index, (_, bytes)) in pages.iter().enumerate() {
        assert_eq!(&source.read_page(index).unwrap(), bytes, "page {index}");
    }
    assert_eq!(source.stream().block_starts(), 1);

    // Recent pages come from the cache.
    assert_eq!(source.read_page(38).unwrap(), pages[38].1);
    assert_eq!(source.stream().block_starts(), 1);
    // Far behind the decoder and evicted: the block restarts.
    assert_eq!(source.read_page(0).unwrap(), pages[0].1);
    assert_eq!(source.stream().block_starts(), 2);
}

#[test]
fn archive_order_unlike_page_order_still_streams_mostly_forward() {
    // Unpadded names stored in plain string order: page1, page10, page11, ...,
    // page2, page20, ... Natural page order jumps around inside the block.
    let dir = temp_dir("solid-unpadded");
    let path = dir.join("unpadded.cb7");
    let mut names: Vec<String> = (1..=30).map(|index| format!("page{index}.jpg")).collect();
    names.sort();
    let entries: Vec<(&str, Vec<u8>)> = names
        .iter()
        .map(|name| {
            let number: u64 = name[4..name.len() - 4].parse().unwrap();
            (name.as_str(), page_bytes(number, 32 * 1024))
        })
        .collect();
    write_archive(&path, &entries, Layout::Solid, EncoderMethod::COPY);
    let source = SevenZSource::open(&path).unwrap();
    for index in 0..30 {
        assert_eq!(
            source.page_name(index).unwrap(),
            format!("page{}.jpg", index + 1)
        );
        assert_eq!(
            source.read_page(index).unwrap(),
            page_bytes(index as u64 + 1, 32 * 1024)
        );
    }
    // Pages passed on the way stay in the window, so the 30 reads do not
    // restart the block for every page.
    assert!(
        source.stream().block_starts() <= 4,
        "{}",
        source.stream().block_starts()
    );
}

#[test]
fn page_cache_stays_near_its_budget() {
    let dir = temp_dir("budget");
    let path = dir.join("big.cb7");
    let pages = numbered_pages(24, 3 * 1024 * 1024);
    write_archive(
        &path,
        &as_entries(&pages),
        Layout::Solid,
        EncoderMethod::COPY,
    );
    let source = SevenZSource::open(&path).unwrap();
    for index in 0..pages.len() {
        assert_eq!(source.read_page(index).unwrap().len(), 3 * 1024 * 1024);
        assert!(source.stream().cached_bytes() <= 32 * 1024 * 1024 + 3 * 1024 * 1024);
    }
}

#[test]
fn one_block_per_page_archives_read_each_page_directly() {
    let dir = temp_dir("non-solid");
    let path = dir.join("nonsolid.7z");
    let pages = numbered_pages(6, 2048);
    write_archive(
        &path,
        &as_entries(&pages),
        Layout::OneBlockPerEntry,
        EncoderMethod::LZMA2,
    );
    let source = SevenZSource::open(&path).unwrap();
    for index in [5, 0, 3, 1, 4, 2] {
        assert_eq!(source.read_page(index).unwrap(), pages[index].1);
    }
}

#[test]
fn concurrent_readers_each_get_their_own_page() {
    let dir = temp_dir("concurrent");
    let path = dir.join("solid.cb7");
    let pages = Arc::new(numbered_pages(20, 16 * 1024));
    write_archive(
        &path,
        &as_entries(&pages),
        Layout::Solid,
        EncoderMethod::COPY,
    );
    let source = Arc::new(SevenZSource::open(&path).unwrap());
    let handles: Vec<_> = (0..4)
        .map(|worker| {
            let source = source.clone();
            let pages = pages.clone();
            std::thread::spawn(move || {
                for step in 0..20 {
                    let index = (step * 7 + worker * 5) % 20;
                    assert_eq!(source.read_page(index).unwrap(), pages[index].1);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn dropping_the_source_stops_its_parked_decoder() {
    let dir = temp_dir("drop");
    let path = dir.join("solid.cb7");
    let pages = numbered_pages(10, 4096);
    write_archive(
        &path,
        &as_entries(&pages),
        Layout::Solid,
        EncoderMethod::COPY,
    );
    let source = SevenZSource::open(&path).unwrap();
    source.read_page(0).unwrap();
    let shared = source.stream().shared_weak();
    drop(source);
    let deadline = Instant::now() + Duration::from_secs(5);
    while shared.upgrade().is_some() {
        assert!(
            Instant::now() < deadline,
            "decoder thread kept the book alive"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn encrypted_entries_fail_alone_and_name_the_reason() {
    let dir = temp_dir("encrypted");
    let path = dir.join("locked.cb7");
    let entries = [
        ("001.jpg", page_bytes(1, 100)),
        ("002.jpg", page_bytes(2, 100)),
    ];
    fs::write(&path, copy_archive_with_encrypted_second_block(&entries)).unwrap();

    let source = SevenZSource::open(&path).unwrap();
    assert_eq!(source.page_count(), 2);
    assert_eq!(source.read_page(0).unwrap(), entries[0].1);
    let error = source.read_page(1).unwrap_err().to_string();
    assert!(error.contains("encrypted"), "{error}");
}

#[test]
fn encrypted_headers_are_reported_as_password_protected() {
    for error in [
        sevenz_rust2::Error::UnsupportedCompressionMethod("AES256_SHA256".to_owned()),
        sevenz_rust2::Error::PasswordRequired,
    ] {
        let error = super::archive_error(error);
        assert_eq!(
            error.to_string(),
            "This 7Z archive is password-protected; encrypted archives are not supported"
        );
        assert!(
            matches!(
                error,
                SourceError::Archive {
                    problem: ArchiveProblem::Encrypted,
                    ..
                }
            ),
            "{error:?}"
        );
    }
}

#[test]
fn damaged_and_cut_short_archives_are_reported_as_damaged() {
    let cut_short = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
    let cut_short_text = format!("I/O error: {cut_short}");
    for (error, message) in [
        (
            sevenz_rust2::Error::NextHeaderCrcMismatch,
            "7Z archive is damaged: checksum mismatch",
        ),
        (
            sevenz_rust2::Error::Io(cut_short, "".into()),
            cut_short_text.as_str(),
        ),
    ] {
        let error = super::archive_error(error);
        assert_eq!(error.to_string(), message);
        assert!(
            matches!(
                error,
                SourceError::Archive {
                    problem: ArchiveProblem::Damaged,
                    ..
                }
            ),
            "{error:?}"
        );
    }
}

#[test]
fn truncated_archives_fail_to_open_without_panicking() {
    let dir = temp_dir("truncated");
    let pages = numbered_pages(4, 4096);
    let bytes = archive_bytes(&as_entries(&pages), Layout::Solid, EncoderMethod::LZMA2);
    for cut in [0, 5, 32, bytes.len() / 2, bytes.len() - 1] {
        let path = dir.join(format!("cut-{cut}.cb7"));
        fs::write(&path, &bytes[..cut]).unwrap();
        assert!(SevenZSource::open(&path).is_err(), "cut at {cut}");
    }
}

#[test]
fn damaged_solid_data_fails_pages_instead_of_the_reader() {
    let dir = temp_dir("damaged");
    let path = dir.join("damaged.cb7");
    let pages = numbered_pages(6, 8192);
    let mut bytes = archive_bytes(&as_entries(&pages), Layout::Solid, EncoderMethod::LZMA2);
    // Packed data starts after the 32-byte signature header.
    for offset in (40..2_000).step_by(97) {
        bytes[offset] ^= 0x5A;
    }
    fs::write(&path, &bytes).unwrap();

    let source = SevenZSource::open(&path).unwrap();
    let results: Vec<_> = (0..pages.len())
        .map(|index| source.read_page(index))
        .collect();
    assert!(results.iter().any(Result::is_err));
    for (index, result) in results.iter().enumerate() {
        if let Ok(bytes) = result {
            assert_eq!(
                bytes, &pages[index].1,
                "a damaged read returned wrong bytes"
            );
        }
    }
    // Failures are not sticky or hanging: a second pass gives the same answers.
    for (index, first) in results.iter().enumerate() {
        assert_eq!(
            source.read_page(index).is_ok(),
            first.is_ok(),
            "page {index}"
        );
    }
}

#[test]
fn a_page_that_asks_for_a_huge_dictionary_is_refused() {
    let dir = temp_dir("huge-dictionary");
    let path = dir.join("book.cb7");
    let page = page_bytes(3, 900);
    let mut bytes = archive_bytes(
        &[("001.jpg", page.clone())],
        Layout::Solid,
        EncoderMethod::LZMA2,
    );
    fs::write(&path, &bytes).unwrap();
    assert_eq!(
        SevenZSource::open(&path).unwrap().read_page(0).unwrap(),
        page
    );

    // Raise the coder's dictionary to the format's 4 GiB maximum, then repair
    // the header and start-header checksums.
    let field = |bytes: &[u8], at: usize| {
        usize::try_from(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())).unwrap()
    };
    let header = 32 + field(&bytes, 12)..32 + field(&bytes, 12) + field(&bytes, 20);
    // One LZMA2 coder with a one-byte property: 0x21 0x21 0x01 <dictionary>.
    let coder = bytes[header.clone()]
        .windows(3)
        .position(|window| window == [0x21, 0x21, 0x01])
        .expect("a plain LZMA2 coder in the header");
    bytes[header.start + coder + 3] = 40;
    let header_crc = crc32(&bytes[header]).to_le_bytes();
    bytes[28..32].copy_from_slice(&header_crc);
    let start_crc = crc32(&bytes[12..32]).to_le_bytes();
    bytes[8..12].copy_from_slice(&start_crc);
    fs::write(&path, &bytes).unwrap();

    let error = SevenZSource::open(&path)
        .unwrap()
        .read_page(0)
        .unwrap_err()
        .to_string();
    assert!(error.contains("more decoder memory"), "{error}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn pages_over_the_read_limit_are_refused() {
    let dir = temp_dir("limit");
    let path = dir.join("limit.cb7");
    let entries = vec![
        ("001.jpg", page_bytes(1, 500)),
        ("002.jpg", page_bytes(2, 2000)),
    ];
    write_archive(&path, &entries, Layout::Solid, EncoderMethod::LZMA2);
    let source = SevenZSource::open_with_page_limit(&path, 1000).unwrap();
    assert_eq!(source.read_page(0).unwrap(), entries[0].1);
    let error = source.read_page(1).unwrap_err().to_string();
    assert!(error.contains("too large"), "{error}");
}

#[test]
fn archives_without_pages_report_no_pages() {
    let dir = temp_dir("no-pages");
    let path = dir.join("text.7z");
    write_archive(
        &path,
        &[("readme.txt", b"hello".to_vec())],
        Layout::Solid,
        EncoderMethod::LZMA2,
    );
    assert!(matches!(
        SevenZSource::open(&path),
        Err(SourceError::NoPages(_))
    ));
}

#[test]
fn folders_read_in_name_order_and_an_all_hidden_book_still_opens() {
    let dir = temp_dir("folder-order");
    let path = dir.join("chapters.cb7");
    let entries = [
        ("Chapter 1.5/1.jpg", page_bytes(2, 64)),
        ("Chapter 1/1.jpg", page_bytes(1, 64)),
    ];
    write_archive(&path, &entries, Layout::Solid, EncoderMethod::LZMA2);
    let source = SevenZSource::open(&path).unwrap();
    assert_eq!(source.page_name(0), Some("Chapter 1/1.jpg"));
    assert_eq!(source.page_name(1), Some("Chapter 1.5/1.jpg"));
    assert_eq!(source.read_page(0).unwrap(), entries[1].1);

    let path = dir.join("hidden.cb7");
    let entries = [
        (".hack/1.jpg", page_bytes(1, 64)),
        (".hack/._1.jpg", page_bytes(2, 64)),
    ];
    write_archive(&path, &entries, Layout::Solid, EncoderMethod::LZMA2);
    let source = SevenZSource::open(&path).unwrap();
    assert_eq!(source.page_count(), 1);
    assert_eq!(source.page_name(0), Some(".hack/1.jpg"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn seven_zip_paths_open_as_archives_by_signature() {
    let dir = temp_dir("classify");
    let pages = numbered_pages(2, 128);
    let cb7 = dir.join("book.cb7");
    write_archive(
        &cb7,
        &as_entries(&pages),
        Layout::Solid,
        EncoderMethod::LZMA2,
    );
    let mislabeled = dir.join("really-7z.cbz");
    fs::copy(&cb7, &mislabeled).unwrap();

    for path in [&cb7, &mislabeled] {
        assert_eq!(classify_path(path), SourceKind::ZipCbz);
        let (source, page) = open_source_from_path(path).unwrap();
        assert_eq!(page, None);
        assert_eq!(source.page_count(), 2);
        assert_eq!(
            source.page_read_hint(0).unwrap().source_kind,
            PageReadSourceKind::SevenZ
        );
        assert_eq!(source.read_page(1).unwrap(), pages[1].1);
    }
    assert_eq!(classify_path(&dir.join("book.7z")), SourceKind::ZipCbz);
}

/// A two-entry archive with one block per entry and a raw header, written by
/// hand: the first block is COPY, the second carries the 7z AES coder. That is
/// how a password-protected archive with readable names looks to a reader
/// without the password. Entries must be shorter than 128 bytes.
fn copy_archive_with_encrypted_second_block(entries: &[(&str, Vec<u8>); 2]) -> Vec<u8> {
    let sizes: Vec<u8> = entries
        .iter()
        .map(|(_, bytes)| {
            u8::try_from(bytes.len())
                .ok()
                .filter(|&size| size < 0x80)
                .unwrap()
        })
        .collect();
    let mut names = vec![0x00]; // not external
    for (name, _) in entries {
        for unit in name.encode_utf16().chain([0]) {
            names.extend_from_slice(&unit.to_le_bytes());
        }
    }
    let mut header = vec![
        0x01, // Header
        0x04, // MainStreamsInfo
        0x06, 0x00, 0x02, 0x09, sizes[0], sizes[1], 0x00, // PackInfo
        0x07, 0x0B, 0x02, 0x00, // UnpackInfo, two folders
        0x01, 0x01, 0x00, // folder 1: one coder, COPY
        0x01, 0x04, 0x06, 0xF1, 0x07, 0x01, // folder 2: one coder, AES-256 + SHA-256
        0x0C, sizes[0], sizes[1], 0x00, // unpack sizes, end of UnpackInfo
        0x08, 0x0A, 0x01, // SubStreamsInfo: all digests defined
    ];
    for (_, bytes) in entries {
        header.extend_from_slice(&crc32(bytes).to_le_bytes());
    }
    header.extend_from_slice(&[0x00, 0x00]); // end of SubStreamsInfo, MainStreamsInfo
    header.extend_from_slice(&[0x05, 0x02, 0x11, u8::try_from(names.len()).unwrap()]);
    header.extend_from_slice(&names);
    header.extend_from_slice(&[0x00, 0x00]); // end of FilesInfo, Header

    let packed: Vec<u8> = entries
        .iter()
        .flat_map(|(_, bytes)| bytes.clone())
        .collect();
    let mut start_header = Vec::new();
    start_header.extend_from_slice(&(packed.len() as u64).to_le_bytes());
    start_header.extend_from_slice(&(header.len() as u64).to_le_bytes());
    start_header.extend_from_slice(&crc32(&header).to_le_bytes());
    let mut bytes = vec![b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C, 0x00, 0x04];
    bytes.extend_from_slice(&crc32(&start_header).to_le_bytes());
    bytes.extend_from_slice(&start_header);
    bytes.extend_from_slice(&packed);
    bytes.extend_from_slice(&header);
    bytes
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Page-read latency in a real archive, cold and warm, for any built-in
/// archive (compare a CB7 with the same pages in a CBZ). Run with
/// `SUISUIVIEW_BENCH_ARCHIVE=<path> cargo test --release --lib
/// sevenz_page_access_probe -- --ignored --nocapture`.
#[test]
#[ignore = "manual bench; needs SUISUIVIEW_BENCH_ARCHIVE"]
fn sevenz_page_access_probe() {
    let Some(path) = std::env::var_os("SUISUIVIEW_BENCH_ARCHIVE") else {
        return;
    };
    let timed = |label: &str, run: &mut dyn FnMut()| {
        let started = Instant::now();
        run();
        eprintln!(
            "{label}: {:.1} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    };
    let path = PathBuf::from(path);
    let (source, _) = open_source_from_path(&path).unwrap();
    let last = source.page_count() - 1;
    let middle = last / 2;
    timed("open (fresh source)", &mut || {
        open_source_from_path(&path).unwrap();
    });
    timed("cold: last page", &mut || {
        source.read_page(last).unwrap();
    });
    timed("then: first page (behind the decoder)", &mut || {
        source.read_page(0).unwrap();
    });
    timed("then: next page", &mut || {
        source.read_page(1).unwrap();
    });
    timed("then: middle page", &mut || {
        source.read_page(middle).unwrap();
    });
    let mut reads = Vec::new();
    for index in middle + 1..=last {
        let started = Instant::now();
        source.read_page(index).unwrap();
        reads.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    reads.sort_by(f64::total_cmp);
    eprintln!(
        "then: {} sequential reads, p50 {:.2} ms, max {:.2} ms",
        reads.len(),
        reads[reads.len() / 2],
        reads[reads.len() - 1]
    );
}
