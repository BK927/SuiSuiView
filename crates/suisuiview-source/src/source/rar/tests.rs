//! `RarSource` and its page stream against an in-process fake worker that
//! speaks the wire format over real pipes. The real worker binary is tested
//! in `suisuiview-archive-worker`.

use super::wire::{self, ArchiveInfo, EntryInfo, ErrorCode, Request, Unsupported};
use super::{has_signature, OpenOptions, RarSource};
use crate::plugin::transport::{LaunchedPlugin, Launcher, PluginProcess};
use crate::source::{ArchiveProblem, BookSource, PageReadSourceKind, SourceError};
use std::io::{self, BufReader, PipeReader, PipeWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct FakeEntry {
    name: String,
    display: Option<String>,
    data: Vec<u8>,
    dir: bool,
    encrypted: bool,
    unsupported: Option<Unsupported>,
}

fn file(name: &str, data: Vec<u8>) -> FakeEntry {
    FakeEntry {
        name: name.to_owned(),
        display: None,
        data,
        dir: false,
        encrypted: false,
        unsupported: None,
    }
}

fn page_bytes(index: usize, len: usize) -> Vec<u8> {
    (0..len).map(|at| (index * 31 + at) as u8).collect()
}

#[derive(Default)]
struct Faults {
    /// Faults apply to launches numbered below this (0 = the first worker).
    launches: usize,
    /// Close the output without answering when this entry is reached.
    crash_on: Option<u32>,
    /// Stop answering when this entry is reached, until killed.
    hang_on: Option<u32>,
    /// Send a malformed frame when this entry is reached.
    garbage_on: Option<u32>,
    open_failure: Option<ErrorCode>,
    /// From this launch on, list a different archive.
    changed_from: Option<usize>,
}

#[derive(Default)]
struct Stats {
    launches: AtomicUsize,
    kills: AtomicUsize,
    /// Times a worker reader went back to the first entry.
    reopens: AtomicUsize,
    /// Entries decoded (read, kept or passed in a solid archive).
    decoded: AtomicUsize,
    /// (target, keep) of every read.
    reads: Mutex<Vec<(u32, Vec<u32>)>>,
}

struct FakeArchive {
    entries: Vec<FakeEntry>,
    solid: bool,
}

#[derive(Clone)]
struct FakeLauncher {
    archive: Arc<FakeArchive>,
    faults: Arc<Mutex<Faults>>,
    stats: Arc<Stats>,
}

impl FakeLauncher {
    fn new(entries: Vec<FakeEntry>, solid: bool) -> Self {
        Self {
            archive: Arc::new(FakeArchive { entries, solid }),
            faults: Arc::default(),
            stats: Arc::default(),
        }
    }

    fn options(&self) -> OpenOptions {
        OpenOptions {
            launcher: Arc::new(self.clone()),
            page_limit: 1024 * 1024,
            timeout: Duration::from_secs(10),
            every_file: false,
        }
    }

    fn open(&self) -> RarSource {
        RarSource::open_with(Path::new("book.cbr"), self.options()).unwrap()
    }
}

type Killed = Arc<(Mutex<bool>, Condvar)>;

impl Launcher for FakeLauncher {
    fn launch(&self) -> io::Result<LaunchedPlugin> {
        let launch = self.stats.launches.fetch_add(1, Ordering::SeqCst);
        let (worker_in, viewer_out) = io::pipe()?;
        let (viewer_in, worker_out) = io::pipe()?;
        let killed: Killed = Arc::default();
        let fake = self.clone();
        let thread_killed = killed.clone();
        std::thread::spawn(move || {
            fake.serve(launch, BufReader::new(worker_in), worker_out, thread_killed)
        });
        Ok(LaunchedPlugin {
            stdin: Box::new(viewer_out),
            stdout: Box::new(viewer_in),
            stderr: None,
            process: Box::new(FakeProcess {
                killed,
                kills: self.stats.clone(),
            }),
        })
    }
}

struct FakeProcess {
    killed: Killed,
    kills: Arc<Stats>,
}

impl PluginProcess for FakeProcess {
    fn has_exited(&mut self) -> bool {
        *self.killed.0.lock().unwrap()
    }

    fn kill(&mut self) {
        self.kills.kills.fetch_add(1, Ordering::SeqCst);
        *self.killed.0.lock().unwrap() = true;
        self.killed.1.notify_all();
    }
}

impl FakeLauncher {
    fn serve(
        &self,
        launch: usize,
        mut input: BufReader<PipeReader>,
        mut output: PipeWriter,
        killed: Killed,
    ) {
        let mut position = 0_u32;
        while let Ok(Some(body)) = wire::read_frame(&mut input, wire::MAX_REQUEST_BYTES) {
            let request = wire::decode_request(&body).expect("well-formed request");
            let (crash_on, hang_on, garbage_on, open_failure, changed) = {
                let faults = self.faults.lock().unwrap();
                let active = launch < faults.launches;
                (
                    faults.crash_on.filter(|_| active),
                    faults.hang_on.filter(|_| active),
                    faults.garbage_on.filter(|_| active),
                    faults.open_failure,
                    faults.changed_from.is_some_and(|from| launch >= from),
                )
            };
            let entries = &self.archive.entries;
            match request {
                Request::Open { .. } => {
                    if let Some(code) = open_failure {
                        let _ = wire::write_failed(&mut output, code, "refused");
                        continue;
                    }
                    for (index, entry) in entries.iter().enumerate() {
                        let mut size = entry.data.len() as u64;
                        if changed && index == 0 {
                            size += 1;
                        }
                        let info = EntryInfo {
                            index: index as u32,
                            name: entry.name.clone(),
                            display: entry.display.clone(),
                            size,
                            packed_size: Some(size / 2),
                            crc32: Some(crc(&entry.data)),
                            blake2: None,
                            dir: entry.dir,
                            link: false,
                            encrypted: entry.encrypted,
                            stored: false,
                            unsupported: entry.unsupported,
                        };
                        let _ = wire::write_entry(&mut output, &info);
                    }
                    let info = ArchiveInfo {
                        version: 5,
                        solid: self.archive.solid,
                        entries: entries.len() as u32,
                    };
                    let _ = wire::write_opened(&mut output, info);
                }
                Request::Read { entry, cap, keep } => {
                    self.stats.reads.lock().unwrap().push((entry, keep.clone()));
                    if entry < position {
                        position = 0;
                        self.stats.reopens.fetch_add(1, Ordering::SeqCst);
                    }
                    for index in position..=entry {
                        if crash_on == Some(index) {
                            return;
                        }
                        if hang_on == Some(index) {
                            let mut dead = killed.0.lock().unwrap();
                            while !*dead {
                                dead = killed.1.wait(dead).unwrap();
                            }
                            return;
                        }
                        if garbage_on == Some(index) {
                            let _ = output.write_all(&[2, 0, 0, 0, 0xee, 0xee]);
                            return;
                        }
                        let wanted = index == entry || keep.contains(&index);
                        if wanted || self.archive.solid {
                            self.stats.decoded.fetch_add(1, Ordering::SeqCst);
                        }
                        if !wanted {
                            continue;
                        }
                        let fake = &entries[index as usize];
                        if fake.encrypted {
                            let _ = wire::write_entry_failed(
                                &mut output,
                                index,
                                ErrorCode::Encrypted,
                                "",
                            );
                        } else if fake.data.len() as u64 > cap {
                            let _ = wire::write_entry_failed(
                                &mut output,
                                index,
                                ErrorCode::TooLarge,
                                "",
                            );
                        } else {
                            for chunk in fake.data.chunks(wire::CHUNK_BYTES) {
                                let _ = wire::write_chunk(&mut output, index, chunk);
                            }
                            let _ =
                                wire::write_entry_end(&mut output, index, fake.data.len() as u64);
                        }
                    }
                    position = entry + 1;
                    let _ = wire::write_done(&mut output);
                }
            }
        }
    }
}

fn crc(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x1234_u32, |crc, &byte| {
        crc.rotate_left(5) ^ u32::from(byte)
    })
}

fn names(source: &RarSource) -> Vec<String> {
    (0..source.page_count())
        .map(|index| source.page_name(index).unwrap().to_owned())
        .collect()
}

fn unsupported_text(error: SourceError) -> String {
    match error {
        SourceError::Unsupported(message) => message,
        other => panic!("expected an unsupported-file error, got {other:?}"),
    }
}

/// Pages 1..=count stored in byte order ("1", "10", "11", ...), as most
/// archivers write them, while pages sort naturally.
fn lexicographic_book(count: usize, page_len: usize) -> Vec<FakeEntry> {
    let mut names: Vec<String> = (1..=count).map(|page| format!("{page}.jpg")).collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let page: usize = name.trim_end_matches(".jpg").parse().unwrap();
            file(&name, page_bytes(page, page_len))
        })
        .collect()
}

#[test]
fn pages_sort_naturally_without_folders_metadata_or_other_files() {
    let mut folder = file("chapter", Vec::new());
    folder.dir = true;
    let fake = FakeLauncher::new(
        vec![
            file("chapter/10.jpg", vec![1]),
            folder,
            file("chapter/2.png", vec![2]),
            file("notes.txt", vec![3]),
            file("__MACOSX/chapter/._2.png", vec![4]),
            file("chapter\\1.webp", vec![5]),
        ],
        false,
    );
    let source = fake.open();
    assert_eq!(
        names(&source),
        ["chapter/1.webp", "chapter/2.png", "chapter/10.jpg"]
    );
    assert_eq!(source.title(), "book");
    assert_eq!(source.read_page(0).unwrap(), vec![5]);
    let hint = source.page_read_hint(1).unwrap();
    assert_eq!(hint.source_kind, PageReadSourceKind::Rar);
    assert_eq!(hint.uncompressed_size, Some(1));
}

#[test]
fn folders_read_in_name_order_and_an_all_hidden_book_still_opens() {
    let fake = FakeLauncher::new(
        vec![
            file("Chapter 1.5/1.jpg", vec![2]),
            file("Chapter 1/1.jpg", vec![1]),
        ],
        false,
    );
    let source = fake.open();
    assert_eq!(names(&source), ["Chapter 1/1.jpg", "Chapter 1.5/1.jpg"]);
    assert_eq!(source.read_page(0).unwrap(), vec![1]);

    let fake = FakeLauncher::new(
        vec![file(".hack/1.jpg", vec![1]), file(".hack/._1.jpg", vec![2])],
        false,
    );
    assert_eq!(names(&fake.open()), [".hack/1.jpg"]);
}

#[test]
fn legacy_names_show_their_display_form() {
    let mut legacy = file("\u{e3}\u{83}\u{86}.jpg", vec![1]);
    legacy.display = Some("テ.jpg".to_owned());
    let fake = FakeLauncher::new(vec![legacy], false);
    let source = fake.open();
    assert_eq!(source.page_name(0).unwrap(), "\u{e3}\u{83}\u{86}.jpg");
    assert_eq!(source.page_display_name(0).unwrap(), "テ.jpg");
}

#[test]
fn the_book_id_follows_content_not_the_path() {
    let entries = vec![file("1.jpg", vec![1, 2]), file("2.jpg", vec![3])];
    let fake = FakeLauncher::new(entries.clone(), false);
    let first = RarSource::open_with(Path::new("a/book.cbr"), fake.options()).unwrap();
    let moved = RarSource::open_with(Path::new("b/renamed.rar"), fake.options()).unwrap();
    assert_eq!(first.book_id(), moved.book_id());
    assert!(first.book_id().starts_with("rar:"));

    let mut changed = entries;
    changed[1].data = vec![4];
    let other = FakeLauncher::new(changed, false).open();
    assert_ne!(first.book_id(), other.book_id());
}

#[test]
fn encrypted_unsupported_and_oversized_pages_fail_alone() {
    let mut encrypted = file("2.jpg", vec![2]);
    encrypted.encrypted = true;
    let mut dictionary = file("3.jpg", vec![3]);
    dictionary.unsupported = Some(Unsupported::Dictionary);
    let fake = FakeLauncher::new(
        vec![
            file("1.jpg", vec![1]),
            encrypted,
            dictionary,
            file("4.jpg", vec![0; 2 * 1024 * 1024]),
            file("5.jpg", vec![5]),
        ],
        false,
    );
    let source = fake.open();
    assert!(unsupported_text(source.read_page(1).unwrap_err()).contains("password-protected"));
    assert!(unsupported_text(source.read_page(2).unwrap_err()).contains("dictionary"));
    assert!(unsupported_text(source.read_page(3).unwrap_err()).contains("too large"));
    assert_eq!(source.read_page(4).unwrap(), vec![5]);
    assert_eq!(source.read_page(0).unwrap(), vec![1]);
    // The refused pages never reached the worker.
    let reads = fake.stats.reads.lock().unwrap().clone();
    assert!(
        reads.iter().all(|(entry, _)| ![1, 2, 3].contains(entry)),
        "{reads:?}"
    );
}

#[test]
fn reading_a_solid_book_in_page_order_keeps_what_the_worker_passes() {
    let fake = FakeLauncher::new(lexicographic_book(40, 1000), true);
    let source = fake.open();
    for page in 0..source.page_count() {
        assert_eq!(
            source.read_page(page).unwrap(),
            page_bytes(page + 1, 1000),
            "page {page}"
        );
    }
    // Reaching "4.jpg" passes "30.jpg" to "39.jpg"; the 32-page window
    // keeps all but the last few, so the book restarts at most once instead
    // of once per page.
    assert!(fake.stats.reopens.load(Ordering::SeqCst) <= 1);
    assert!(fake.stats.decoded.load(Ordering::SeqCst) <= 80);
    assert_eq!(fake.stats.launches.load(Ordering::SeqCst), 1);
}

#[test]
fn reading_a_solid_book_in_archive_order_never_restarts() {
    let entries: Vec<FakeEntry> = (1..=40)
        .map(|page| file(&format!("{page:03}.jpg"), page_bytes(page, 1000)))
        .collect();
    let fake = FakeLauncher::new(entries, true);
    let source = fake.open();
    for page in 0..source.page_count() {
        assert_eq!(source.read_page(page).unwrap(), page_bytes(page + 1, 1000));
    }
    assert_eq!(fake.stats.reopens.load(Ordering::SeqCst), 0);
    assert_eq!(fake.stats.decoded.load(Ordering::SeqCst), 40);
}

#[test]
fn a_page_behind_the_worker_restarts_a_solid_archive() {
    let fake = FakeLauncher::new(lexicographic_book(40, 1000), true);
    let source = fake.open();
    // "40.jpg" is near the end of the archive, "1.jpg" first.
    assert_eq!(source.read_page(39).unwrap(), page_bytes(40, 1000));
    assert_eq!(source.read_page(0).unwrap(), page_bytes(1, 1000));
    assert!(fake.stats.reopens.load(Ordering::SeqCst) >= 1);
}

#[test]
fn non_solid_archives_ask_for_nothing_on_the_way() {
    let fake = FakeLauncher::new(lexicographic_book(12, 100), false);
    let source = fake.open();
    for page in 0..source.page_count() {
        assert_eq!(source.read_page(page).unwrap(), page_bytes(page + 1, 100));
    }
    let reads = fake.stats.reads.lock().unwrap().clone();
    assert!(reads.iter().all(|(_, keep)| keep.is_empty()), "{reads:?}");
}

#[test]
fn the_page_cache_stays_within_its_budget() {
    // 40 pages of 2 MiB: far more than the 32 MiB window.
    let fake = FakeLauncher::new(lexicographic_book(40, 2 * 1024 * 1024), true);
    let mut options = fake.options();
    options.page_limit = 4 * 1024 * 1024;
    let source = RarSource::open_with(Path::new("big.cbr"), options).unwrap();
    for page in 0..source.page_count() {
        assert_eq!(source.read_page(page).unwrap().len(), 2 * 1024 * 1024);
        assert!(source.stream().cached_bytes() <= 32 * 1024 * 1024 + 2 * 1024 * 1024);
    }
}

#[test]
fn a_worker_crash_fails_the_page_and_the_next_read_starts_a_new_worker() {
    let fake = FakeLauncher::new(lexicographic_book(5, 10), true);
    {
        let mut faults = fake.faults.lock().unwrap();
        faults.launches = 1;
        faults.crash_on = Some(2);
    }
    let source = fake.open();
    assert_eq!(source.read_page(0).unwrap(), page_bytes(1, 10));
    // Page 2 is entry 2 ("3.jpg"); the first worker dies reaching it.
    let error = unsupported_text(source.read_page(2).unwrap_err());
    assert!(error.contains("stopped unexpectedly"), "{error}");
    assert_eq!(source.read_page(2).unwrap(), page_bytes(3, 10));
    assert_eq!(source.stream().restarts(), 1);
    assert!(fake.stats.kills.load(Ordering::SeqCst) >= 1);
}

#[test]
fn a_silent_worker_times_out_and_is_replaced() {
    let fake = FakeLauncher::new(lexicographic_book(5, 10), false);
    {
        let mut faults = fake.faults.lock().unwrap();
        faults.launches = 1;
        faults.hang_on = Some(1);
    }
    let mut options = fake.options();
    options.timeout = Duration::from_millis(300);
    let source = RarSource::open_with(Path::new("book.cbr"), options).unwrap();
    let started = Instant::now();
    let error = unsupported_text(source.read_page(1).unwrap_err());
    assert!(error.contains("stopped responding"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(source.read_page(1).unwrap(), page_bytes(2, 10));
}

#[test]
fn a_malformed_answer_ends_the_worker() {
    let fake = FakeLauncher::new(lexicographic_book(3, 10), false);
    {
        let mut faults = fake.faults.lock().unwrap();
        faults.launches = 1;
        faults.garbage_on = Some(0);
    }
    let source = fake.open();
    let error = unsupported_text(source.read_page(0).unwrap_err());
    assert!(error.contains("invalid data"), "{error}");
    assert_eq!(source.read_page(0).unwrap(), page_bytes(1, 10));
}

#[test]
fn a_replacement_worker_must_list_the_same_archive() {
    let fake = FakeLauncher::new(lexicographic_book(3, 10), false);
    {
        let mut faults = fake.faults.lock().unwrap();
        faults.launches = 1;
        faults.crash_on = Some(0);
        faults.changed_from = Some(1);
    }
    let source = fake.open();
    assert!(unsupported_text(source.read_page(0).unwrap_err()).contains("stopped"));
    let error = unsupported_text(source.read_page(0).unwrap_err());
    assert!(error.contains("changed since it was opened"), "{error}");
}

#[test]
fn archives_the_worker_refuses_report_why() {
    for (code, problem, message) in [
        (
            ErrorCode::PasswordProtected,
            Some(ArchiveProblem::Encrypted),
            "This RAR archive is password-protected; encrypted archives are not supported",
        ),
        (
            ErrorCode::MultiVolume,
            Some(ArchiveProblem::MultiVolume),
            "This RAR archive is split into volumes; multi-volume RAR archives are not supported",
        ),
        (
            ErrorCode::Unsupported,
            Some(ArchiveProblem::SolidRar4),
            "This RAR archive uses RAR 4 solid compression, which the built-in RAR reader does not support",
        ),
        (
            ErrorCode::Damaged,
            Some(ArchiveProblem::Damaged),
            "RAR archive is damaged: refused",
        ),
        (ErrorCode::NotRar, None, "Not a RAR archive"),
    ] {
        let fake = FakeLauncher::new(vec![file("1.jpg", vec![1])], false);
        fake.faults.lock().unwrap().open_failure = Some(code);
        let error = RarSource::open_with(Path::new("book.cbr"), fake.options())
            .err()
            .unwrap();
        assert_eq!(error.to_string(), message, "{code:?}");
        let found = match error {
            SourceError::Archive { problem, .. } => Some(problem),
            _ => None,
        };
        assert_eq!(found, problem, "{code:?}");
    }
    let fake = FakeLauncher::new(vec![file("notes.txt", vec![1])], false);
    let error = RarSource::open_with(Path::new("book.cbr"), fake.options())
        .err()
        .unwrap();
    assert!(matches!(error, SourceError::NoPages(_)));
}

#[test]
fn a_missing_worker_is_reported_by_name() {
    let error = RarSource::open_with_worker(
        Path::new("book.cbr"),
        PathBuf::from("Z:\\suisuiview-missing\\suisuiview-archive-worker.exe"),
    )
    .err()
    .unwrap();
    let message = unsupported_text(error);
    assert!(
        message.contains("suisuiview-archive-worker.exe"),
        "{message}"
    );
    assert!(
        !message.contains("suisuiview-missing"),
        "no paths: {message}"
    );
}

#[test]
fn concurrent_readers_all_get_their_pages() {
    let fake = FakeLauncher::new(lexicographic_book(30, 500), true);
    let source = Arc::new(fake.open());
    let readers: Vec<_> = (0..4)
        .map(|reader| {
            let source = source.clone();
            std::thread::spawn(move || {
                for page in (reader..30).step_by(4) {
                    assert_eq!(source.read_page(page).unwrap(), page_bytes(page + 1, 500));
                }
            })
        })
        .collect();
    for reader in readers {
        reader.join().unwrap();
    }
}

#[test]
fn dropping_the_source_ends_its_worker() {
    let fake = FakeLauncher::new(lexicographic_book(3, 10), false);
    let source = fake.open();
    source.read_page(0).unwrap();
    let shared = source.stream().shared_weak();
    drop(source);
    let deadline = Instant::now() + Duration::from_secs(5);
    while shared.upgrade().is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(shared.upgrade().is_none(), "the pump thread exited");
    assert!(fake.stats.kills.load(Ordering::SeqCst) >= 1);
}

#[test]
fn a_reopened_source_reads_with_its_own_worker() {
    let fake = FakeLauncher::new(lexicographic_book(3, 10), false);
    let source = fake.open();
    let other = source.reopen_for_independent_reads().unwrap().unwrap();
    assert_eq!(other.book_id(), source.book_id());
    assert_eq!(other.read_page(2).unwrap(), page_bytes(3, 10));
    assert_eq!(fake.stats.launches.load(Ordering::SeqCst), 2);
}

#[test]
fn rar_files_are_recognized_by_signature() {
    let dir = std::env::temp_dir().join(format!("suisuiview-rar-sig-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rar4 = dir.join("a.cbz");
    std::fs::write(&rar4, b"Rar! rest").unwrap();
    let rar5 = dir.join("b.cbr");
    std::fs::write(&rar5, b"Rar! rest").unwrap();
    let zip = dir.join("c.cbr");
    std::fs::write(&zip, b"PKrest").unwrap();
    let short = dir.join("d.cbr");
    std::fs::write(&short, b"Rar").unwrap();
    assert!(has_signature(&rar4).unwrap());
    assert!(has_signature(&rar5).unwrap());
    assert!(!has_signature(&zip).unwrap());
    assert!(!has_signature(&short).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wire_messages_round_trip() {
    let entry = EntryInfo {
        index: 7,
        name: "chapter/1.jpg".to_owned(),
        display: Some("표지.jpg".to_owned()),
        size: 1 << 33,
        packed_size: Some(12),
        crc32: Some(0xdead_beef),
        blake2: Some([9; 32]),
        dir: false,
        link: true,
        encrypted: true,
        stored: true,
        unsupported: Some(Unsupported::Split),
    };
    let mut bytes = Vec::new();
    wire::write_entry(&mut bytes, &entry).unwrap();
    wire::write_chunk(&mut bytes, 7, b"abc").unwrap();
    wire::write_entry_failed(&mut bytes, 7, ErrorCode::Damaged, "bad").unwrap();
    let mut input = bytes.as_slice();
    let mut next = || {
        let body = wire::read_frame(&mut input, wire::MAX_RESPONSE_BYTES)
            .unwrap()
            .unwrap();
        wire::decode_response(body).unwrap()
    };
    assert_eq!(next(), wire::Response::Entry(entry));
    assert_eq!(
        next(),
        wire::Response::Chunk {
            entry: 7,
            bytes: b"abc".to_vec()
        }
    );
    assert_eq!(
        next(),
        wire::Response::EntryFailed {
            entry: 7,
            code: ErrorCode::Damaged,
            message: "bad".to_owned()
        }
    );
    assert!(wire::read_frame(&mut input, wire::MAX_RESPONSE_BYTES)
        .unwrap()
        .is_none());

    let request = Request::Read {
        entry: 3,
        cap: 99,
        keep: vec![1, 2],
    };
    let mut bytes = Vec::new();
    wire::write_request(&mut bytes, &request).unwrap();
    let body = wire::read_frame(&mut bytes.as_slice(), wire::MAX_REQUEST_BYTES)
        .unwrap()
        .unwrap();
    assert_eq!(wire::decode_request(&body), Some(request));
    // Malformed bodies decode to nothing rather than to a guess.
    assert_eq!(wire::decode_request(&[1, 0]), None);
    assert_eq!(wire::decode_request(&[2, 0]), None);
    assert_eq!(wire::decode_response(vec![99]), None);
    assert!(wire::read_frame(&mut [0_u8, 0, 0, 0].as_slice(), 16).is_err());
}
