//! The worker binary against libarchive's RAR test archives
//! (tests/fixtures/README.md), through its wire format.
#![cfg(windows)]

mod common;

use common::wire::{ErrorCode, Request};
use common::{fixture, EntryResult, Worker};
use std::path::PathBuf;

const CAP: u64 = 256 << 20;

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                0xedb8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn bytes(result: EntryResult) -> Vec<u8> {
    match result {
        EntryResult::Bytes(bytes) => bytes,
        EntryResult::Failed(code, message) => panic!("read failed: {code:?} {message}"),
    }
}

fn names(entries: &[common::wire::EntryInfo]) -> Vec<&str> {
    entries.iter().map(|entry| entry.name.as_str()).collect()
}

fn temp_copy(name: &str, tag: &str, edit: impl FnOnce(&mut Vec<u8>)) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("rar-worker");
    std::fs::create_dir_all(&dir).unwrap();
    let mut data = std::fs::read(fixture(name)).unwrap();
    edit(&mut data);
    let path = dir.join(format!("{}-{tag}-{name}", std::process::id()));
    std::fs::write(&path, data).unwrap();
    path
}

#[test]
fn rar4_lists_names_flags_and_crcs_and_reads_entries() {
    let mut worker = Worker::spawn();
    let (info, entries) = worker.open(&fixture("test_read_format_rar.rar")).unwrap();
    assert_eq!((info.version, info.solid, info.entries), (4, false, 5));
    assert_eq!(
        names(&entries),
        [
            "test.txt",
            "testlink",
            "testdir/test.txt",
            "testdir",
            "testemptydir"
        ]
    );
    assert!(entries[3].dir && entries[4].dir && !entries[0].dir);
    assert!(entries[1].link);
    let text = bytes(worker.read_one(0));
    assert_eq!(text, b"test text document\r\n");
    assert_eq!(entries[0].crc32, Some(crc32(&text)));
    assert_eq!(bytes(worker.read_one(2)), text);
}

#[test]
fn rar4_compressed_entries_decode_to_their_crc() {
    let mut worker = Worker::spawn();
    let (_, entries) = worker
        .open(&fixture("test_read_format_rar_compress_normal.rar"))
        .unwrap();
    for entry in entries.iter().filter(|entry| !entry.dir && !entry.link) {
        let data = bytes(worker.read_one(entry.index));
        assert_eq!(data.len() as u64, entry.size, "{}", entry.name);
        assert!(!entry.stored);
        assert_eq!(entry.crc32, Some(crc32(&data)), "{}", entry.name);
    }
}

#[test]
fn rar5_stored_and_compressed_entries_decode_to_their_crc() {
    for name in [
        "test_read_format_rar5_stored.rar",
        "test_read_format_rar5_compressed.rar",
        "test_read_format_rar5_multiple_files.rar",
        "test_read_format_rar5_win32.rar",
    ] {
        let mut worker = Worker::spawn();
        let (info, entries) = worker.open(&fixture(name)).unwrap();
        assert_eq!((info.version, info.solid), (5, false), "{name}");
        for entry in entries.iter().filter(|entry| !entry.dir) {
            let data = bytes(worker.read_one(entry.index));
            assert_eq!(entry.crc32, Some(crc32(&data)), "{name}: {}", entry.name);
            assert!(entry.packed_size.is_some());
        }
    }
}

#[test]
fn rar5_blake2_hashes_are_listed() {
    let mut worker = Worker::spawn();
    let (_, entries) = worker
        .open(&fixture("test_read_format_rar5_blake2.rar"))
        .unwrap();
    assert_eq!(names(&entries), ["cebula.txt"]);
    assert!(entries[0].blake2.is_some() && entries[0].crc32.is_none());
    assert_eq!(bytes(worker.read_one(0)).len(), 814);
}

#[test]
fn solid_archives_read_forward_backward_and_send_kept_entries_on_the_way() {
    let mut worker = Worker::spawn();
    let (info, entries) = worker
        .open(&fixture("test_read_format_rar5_solid.rar"))
        .unwrap();
    assert!(info.solid);
    assert_eq!(entries.len(), 7);
    // Front to back, then behind the reader (a restart), then far ahead.
    for index in [0, 1, 2, 1, 6, 3] {
        let data = bytes(worker.read_one(index));
        assert_eq!(
            entries[index as usize].crc32,
            Some(crc32(&data)),
            "entry {index}"
        );
    }
    // From a restart at 0, entries kept on the way to 5 arrive before it.
    bytes(worker.read_one(6));
    let results = worker.read(5, CAP, &[0, 2, 4, 6]);
    let order: Vec<u32> = results.iter().map(|(index, _)| *index).collect();
    assert_eq!(order, [0, 2, 4, 5]);
    for (index, result) in results {
        let data = bytes(result);
        assert_eq!(entries[index as usize].crc32, Some(crc32(&data)));
    }
}

#[test]
fn rar5_non_ascii_names_are_utf8() {
    let mut worker = Worker::spawn();
    let (_, entries) = worker
        .open(&fixture("test_read_format_rar5_unicode.rar"))
        .unwrap();
    assert_eq!(entries[0].name, "\u{1f44b}\u{1f30e}.txt");
    assert_eq!(bytes(worker.read_one(0)), b"Hello, world!");
    assert!(entries[1].link && entries[2].link);
}

#[test]
fn rar4_unicode_names_decode_and_legacy_names_get_a_display_form() {
    let mut worker = Worker::spawn();
    let (_, entries) = worker
        .open(&fixture("test_read_format_rar_unicode.rar"))
        .unwrap();
    assert_eq!(
        entries[1].name,
        "表だよ/漢字長いファイル名long-filename-in-漢字.txt"
    );
    assert_eq!(entries[1].display, None);
    // Stored without RAR's Unicode form, as UTF-8 bytes: the identity
    // keeps libarchive's byte-for-byte reading on every PC, the display
    // form reads as UTF-8.
    let legacy = &entries[5];
    assert!(legacy.name.starts_with("abcdefghijklmnopqrs\u{e3}"));
    assert_eq!(
        legacy.display.as_deref(),
        Some("abcdefghijklmnopqrsテスト.txt")
    );
    assert_eq!(bytes(worker.read_one(5)).len() as u64, legacy.size);
}

#[test]
fn encrypted_entries_are_listed_as_such_and_fail_alone() {
    for name in [
        "test_read_format_rar_encryption_partially.rar",
        "test_read_format_rar5_encrypted.rar",
    ] {
        let mut worker = Worker::spawn();
        let (_, entries) = worker.open(&fixture(name)).unwrap();
        let encrypted = entries.iter().find(|entry| entry.encrypted).unwrap();
        let plain = entries.iter().find(|entry| !entry.encrypted).unwrap();
        assert!(matches!(
            worker.read_one(encrypted.index),
            EntryResult::Failed(ErrorCode::Encrypted, _)
        ));
        let data = bytes(worker.read_one(plain.index));
        assert_eq!(plain.crc32, Some(crc32(&data)), "{name}");
    }
}

#[test]
fn archives_the_reader_cannot_serve_are_refused_at_open() {
    for (name, code) in [
        (
            "test_read_format_rar_encryption_header.rar",
            ErrorCode::PasswordProtected,
        ),
        (
            "test_read_format_rar5_encrypted_filenames.rar",
            ErrorCode::PasswordProtected,
        ),
        (
            "test_rar_multivolume_single_file.part1.rar",
            ErrorCode::MultiVolume,
        ),
        (
            "test_read_format_rar5_multiarchive_solid.part01.rar",
            ErrorCode::MultiVolume,
        ),
        (
            "test_read_format_rar4_solid_encrypted.rar",
            ErrorCode::Unsupported,
        ),
        (
            "test_read_format_rar5_truncated_huff.rar",
            ErrorCode::Damaged,
        ),
        ("README.md", ErrorCode::NotRar),
    ] {
        let mut worker = Worker::spawn();
        let failure = worker.open(&fixture(name)).unwrap_err();
        assert_eq!(failure.0, code, "{name}: {}", failure.1);
    }
}

#[test]
fn damaged_data_fails_the_entry_and_the_worker_keeps_serving() {
    let mut worker = Worker::spawn();
    let (_, entries) = worker
        .open(&fixture("test_read_format_rar5_bad_tables.rar"))
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert!(matches!(
        worker.read_one(0),
        EntryResult::Failed(ErrorCode::Damaged, _)
    ));
    assert!(matches!(
        worker.read_one(0),
        EntryResult::Failed(ErrorCode::Damaged, _)
    ));

    let mut worker = Worker::spawn();
    worker
        .open(&fixture("test_read_format_rar_invalid1.rar"))
        .unwrap();
    assert!(matches!(
        worker.read_one(0),
        EntryResult::Failed(ErrorCode::Damaged, _)
    ));
}

#[test]
fn a_truncated_archive_lists_the_entries_before_the_cut() {
    let path = temp_copy(
        "test_read_format_rar5_multiple_files.rar",
        "truncated",
        |data| {
            data.truncate(data.len() * 2 / 3);
        },
    );
    let mut worker = Worker::spawn();
    let (_, entries) = worker.open(&path).unwrap();
    assert!(!entries.is_empty() && entries.len() < 4, "{entries:?}");
    let data = bytes(worker.read_one(0));
    assert_eq!(entries[0].crc32, Some(crc32(&data)));
    drop(worker);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_damaged_header_stops_the_listing() {
    // Flip a byte inside the second file header: its checksum fails.
    let path = temp_copy(
        "test_read_format_rar5_multiple_files.rar",
        "flipped",
        |data| {
            let second = data
                .windows(9)
                .enumerate()
                .filter(|(_, window)| *window == b"test2.bin")
                .map(|(at, _)| at)
                .next()
                .unwrap();
            data[second] ^= 0xff;
        },
    );
    let mut worker = Worker::spawn();
    let (_, entries) = worker.open(&path).unwrap();
    assert_eq!(names(&entries), ["test1.bin"]);
    drop(worker);
    std::fs::remove_file(path).unwrap();
}

/// The worker opens archives sharing delete access, as the viewer's own
/// readers do, so an open book can still be renamed or deleted. Reads on
/// the handle already open go on; a read that has to reopen the archive
/// fails for that entry alone and the worker keeps serving.
#[test]
fn an_open_archive_can_be_renamed_and_deleted() {
    for name in [
        "test_read_format_rar5_multiple_files.rar",
        "test_read_format_rar5_solid.rar",
        "test_read_format_rar.rar",
    ] {
        let path = temp_copy(name, "deleted", |_| {});
        let mut worker = Worker::spawn();
        let (_, entries) = worker.open(&path).unwrap();
        let files: Vec<_> = entries
            .iter()
            .filter(|entry| !entry.dir && !entry.link)
            .collect();
        let (first, second) = (files[0].index, files[1].index);
        let expected = {
            let mut reference = Worker::spawn();
            reference.open(&fixture(name)).unwrap();
            bytes(reference.read_one(second))
        };
        // The reader now holds the archive open, positioned after `first`.
        bytes(worker.read_one(first));

        let renamed = path.with_extension("renamed");
        std::fs::rename(&path, &renamed).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(bytes(worker.read_one(second)), expected, "{name}");
        std::fs::remove_file(&renamed).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(!renamed.exists());

        // Going back reopens the archive, which is gone.
        assert!(
            matches!(
                worker.read_one(first),
                EntryResult::Failed(ErrorCode::Io, _)
            ),
            "{name}"
        );
        assert!(matches!(
            worker.read_one(second),
            EntryResult::Failed(ErrorCode::Io, _)
        ));
        let (_, entries) = worker
            .open(&fixture("test_read_format_rar5_stored.rar"))
            .unwrap();
        assert_eq!(
            entries[0].crc32,
            Some(crc32(&bytes(worker.read_one(0)))),
            "{name}"
        );
    }
}

#[test]
fn reads_stop_at_the_cap() {
    let mut worker = Worker::spawn();
    worker
        .open(&fixture("test_read_format_rar5_compressed.rar"))
        .unwrap();
    let results = worker.read(0, 1000, &[]);
    assert!(matches!(
        results.as_slice(),
        [(0, EntryResult::Failed(ErrorCode::TooLarge, _))]
    ));
    // The reader goes on after a refused entry.
    assert_eq!(bytes(worker.read_one(0)).len(), 1200);
}

#[test]
fn bad_requests_fail_and_malformed_frames_end_the_worker() {
    let mut worker = Worker::spawn();
    worker.send(&Request::Read {
        entry: 0,
        cap: CAP,
        keep: Vec::new(),
    });
    assert!(matches!(
        worker.receive(),
        Some(common::wire::Response::Failed {
            code: ErrorCode::BadRequest,
            ..
        })
    ));
    worker
        .open(&fixture("test_read_format_rar5_stored.rar"))
        .unwrap();
    assert!(matches!(
        worker.read_one(7),
        EntryResult::Failed(ErrorCode::BadRequest, _)
    ));
    // A frame with an unknown tag: the worker exits instead of guessing.
    worker.send_raw(&[1, 0, 0, 0, 0xee]);
    assert_eq!(worker.receive(), None);
}

#[test]
fn closing_stdin_ends_the_worker() {
    let mut worker = Worker::spawn();
    worker
        .open(&fixture("test_read_format_rar5_stored.rar"))
        .unwrap();
    let status = worker.close_and_wait();
    assert!(status.success(), "{status:?}");
}

#[test]
fn a_second_open_replaces_the_first() {
    let mut worker = Worker::spawn();
    worker
        .open(&fixture("test_read_format_rar5_stored.rar"))
        .unwrap();
    let (_, entries) = worker
        .open(&fixture("test_read_format_rar5_multiple_files.rar"))
        .unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(bytes(worker.read_one(3)).len(), 4096);
}
