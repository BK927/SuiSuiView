//! Source byte identity and natural order are independent of the image decoder.
use super::*;

#[test]
fn folder_and_zip_methods_preserve_order_original_bytes_and_prefixes() {
    let dir = temp_test_dir("한글 archive with spaces");
    let folder = dir.join("한글 pages");
    fs::create_dir(&folder).unwrap();
    let names = [
        "page-1.png",
        "page-2.jpg",
        "page-3.webp",
        "page-4.bmp",
        "page-5.gif",
        "page-10.tiff",
    ];
    let pages: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            format!("original page {index}: {name}")
                .repeat(30)
                .into_bytes()
        })
        .collect();
    for (name, bytes) in names.iter().zip(&pages) {
        fs::write(folder.join(name), bytes).unwrap();
    }
    let check = |source: &dyn BookSource| {
        assert_eq!(source.page_count(), names.len());
        assert!(source.reads_page_prefix_cheaply());
        for (index, (name, bytes)) in names.iter().zip(&pages).enumerate() {
            assert_eq!(source.page_name(index), Some(*name));
            assert_eq!(source.read_page(index).unwrap(), *bytes);
            assert_eq!(source.read_page_prefix(index, 17).unwrap(), bytes[..17]);
        }
    };
    check(&FolderSource::open(&folder).unwrap());
    for method in [
        zip::CompressionMethod::Stored,
        zip::CompressionMethod::Deflated,
        zip::CompressionMethod::Bzip2,
    ] {
        for extension in ["zip", "cbz"] {
            let path = dir.join(format!("만화 {method:?}.{extension}"));
            let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
            for (name, bytes) in names.iter().zip(&pages).rev() {
                writer
                    .start_file(
                        *name,
                        SimpleFileOptions::default().compression_method(method),
                    )
                    .unwrap();
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
            check(&ZipCbzSource::open(&path).unwrap());
        }
    }
}

/// Some archivers (macOS Finder among them) store UTF-8 names without the
/// UTF-8 flag. Earlier builds keyed those books and bookmarks by the CP437
/// reading, so it must not change under a newer zip crate.
#[test]
fn unflagged_utf8_entry_names_keep_their_cp437_identity() {
    let dir = temp_test_dir("unflagged-utf8-names");
    let name = "페이지-01.png";
    let mut bytes = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
        writer
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(b"page").unwrap();
        writer.finish().unwrap();
    }
    let flagged = dir.join("flagged.cbz");
    fs::write(&flagged, &bytes).unwrap();
    clear_utf8_name_flags(&mut bytes);
    let unflagged = dir.join("unflagged.cbz");
    fs::write(&unflagged, &bytes).unwrap();

    let flagged = ZipCbzSource::open(&flagged).unwrap();
    let unflagged = ZipCbzSource::open(&unflagged).unwrap();

    assert_eq!(flagged.page_name(0), Some(name));
    assert_eq!(unflagged.page_name(0), Some("φÄÿ∞¥┤∞ºÇ-01.png"));
    assert_ne!(flagged.book_id(), unflagged.book_id());

    // Users still see the real name; only identity keeps the CP437 reading.
    assert_eq!(unflagged.page_display_name(0).as_deref(), Some(name));
    assert!(unflagged
        .page_display_path(0)
        .unwrap()
        .ends_with("::페이지-01.png"));
}

/// Shift-JIS names whose characters end in a backslash byte: 表 is 95 5C and
/// 十 is 8F 5C. The archiver knew no UTF-8 flag, so they read as CP437.
#[test]
fn unflagged_names_with_backslash_bytes_keep_their_pages() {
    let dir = temp_test_dir("backslash-byte-names");
    let entries: [(&[u8], &[u8]); 4] = [
        (b"Q1.jpg", b"\x95\\.jpg"),
        (b"Q2/001.jpg", b"\x8f\\/001.jpg"),
        // The page of a hidden file stays hidden.
        (b"Q3/._x.jpg", b"\x8f\\/._x.jpg"),
        // Listed so far, only split into a folder and a file.
        (b"Q4zz.jpg", b"\x95\\\x8e\x86.jpg"),
    ];
    let mut bytes = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
        for (ascii, _) in entries {
            writer
                .start_file(
                    std::str::from_utf8(ascii).unwrap(),
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(&ascii[..2]).unwrap();
        }
        writer.finish().unwrap();
    }
    clear_utf8_name_flags(&mut bytes);
    for (ascii, shift_jis) in entries {
        assert_eq!(ascii.len(), shift_jis.len());
        for at in 0..bytes.len() - ascii.len() {
            if bytes[at..].starts_with(ascii) {
                bytes[at..at + ascii.len()].copy_from_slice(shift_jis);
            }
        }
    }
    let path = dir.join("book.cbz");
    fs::write(&path, &bytes).unwrap();

    let source = ZipCbzSource::open(&path).unwrap();
    let pages: Vec<_> = (0..source.page_count())
        .map(|index| {
            (
                source.page_name(index).unwrap().to_owned(),
                source.read_page(index).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        pages,
        [
            ("Å_/001.jpg".to_owned(), b"Q2".to_vec()),
            ("ò/Äå.jpg".to_owned(), b"Q4".to_vec()),
            ("ò_.jpg".to_owned(), b"Q1".to_vec()),
        ]
    );
    drop(source);
    fs::remove_dir_all(dir).unwrap();
}

/// Clears general-purpose bit 11 in every local and central header.
fn clear_utf8_name_flags(zip: &mut [u8]) {
    for at in 0..zip.len().saturating_sub(4) {
        let flags_high_byte = match &zip[at..at + 4] {
            b"PK\x03\x04" => at + 7,
            b"PK\x01\x02" => at + 9,
            _ => continue,
        };
        zip[flags_high_byte] &= !0x08;
    }
}
