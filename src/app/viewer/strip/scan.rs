//! Background page-dimension prescan for the virtualized strip.
//!
//! A dedicated worker reads each page's header prefix and extracts its pixel
//! dimensions into an app-side hint store (`strip_dim_hints`). The store is
//! ISOLATED: header dimensions predate EXIF orientation, so only the V2 strip
//! layout is allowed to read it (and only as a fallback behind `page_metrics`).
//! Smart-spread and every other `page_metrics` consumer must never touch it.
//!
//! The scan runs only for the strip: the first time a book is shown in it, at
//! open or on switching to it. It also skips books whose page prefix costs a
//! whole page (`BookSource::reads_page_prefix_cheaply`: 7Z and RAR), and stops
//! as soon as a book finds out it does (a plugin without `source/readPrefix`,
//! on its first read). There a
//! prescan would decompress the whole book in the background, and in a solid
//! archive an independent reader decodes every page before the one it wants,
//! so even a window around the view would repeat the decoder's work. Those
//! books take each page's size from its decode (`page_metrics`), which the
//! decoder's prefetch around the view supplies, with the median of the known
//! sizes standing in until then.

use crate::app::image_header::dimensions_from_header;
use crate::app::{SuiSuiViewApp, ViewMode};
use crate::core::source::{BookSource, PageId, SharedSource};
use crossbeam_channel::{bounded, Receiver, Sender};
use image::ImageReader;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

/// Header prefix read per page; enough for every supported format's dimension
/// fields without pulling the whole image.
const STRIP_DIM_PREFIX_BYTES: usize = 64 * 1024;
/// Pages coalesced into one delivered batch.
const STRIP_DIM_BATCH: usize = 16;
/// Pending scan jobs; a fresh book kicks one, older jobs are skipped by generation.
const STRIP_DIM_REQUEST_QUEUE: usize = 4;
/// Delivered batches buffered before the worker blocks on the drain.
const STRIP_DIM_EVENT_QUEUE: usize = 64;

enum StripDimScanCommand {
    Scan(StripDimScanJob),
    Sync(Sender<()>),
}

struct StripDimScanJob {
    generation: u64,
    source: SharedSource,
    page_ids: Vec<PageId>,
}

pub(in crate::app) struct StripDimBatch {
    generation: u64,
    dims: Vec<(PageId, [u32; 2])>,
}

pub(in crate::app) struct StripDimScanWorker {
    /// The only sender of requests: this handle lives on the UI thread.
    tx: Sender<StripDimScanCommand>,
    /// The worker's request queue, so `cancel` can drop stale requests itself.
    requests: Receiver<StripDimScanCommand>,
    rx: Receiver<StripDimBatch>,
    generation: Arc<AtomicU64>,
    /// `None` when the thread could not start.
    thread: Option<thread::JoinHandle<()>>,
}

impl StripDimScanWorker {
    pub(in crate::app) fn new(ctx: egui::Context) -> Self {
        let (request_tx, request_rx) = bounded::<StripDimScanCommand>(STRIP_DIM_REQUEST_QUEUE);
        let (event_tx, event_rx) = bounded::<StripDimBatch>(STRIP_DIM_EVENT_QUEUE);
        let generation = Arc::new(AtomicU64::new(0));
        let worker_generation = generation.clone();
        let requests = request_rx.clone();

        let thread = thread::Builder::new()
            .name("suisuiview-strip-dims".to_owned())
            .spawn(move || {
                while let Ok(command) = request_rx.recv() {
                    let job = match command {
                        StripDimScanCommand::Scan(job) => job,
                        StripDimScanCommand::Sync(done) => {
                            let _ = done.send(());
                            continue;
                        }
                    };
                    if job.generation != worker_generation.load(Ordering::Acquire) {
                        continue;
                    }
                    let Some(source) = validated_scan_source(
                        &job.source,
                        job.source.reopen_for_independent_reads(),
                    ) else {
                        continue;
                    };
                    scan_pages(
                        source.as_ref(),
                        &job.page_ids,
                        || job.generation == worker_generation.load(Ordering::Acquire),
                        |dims| deliver_batch(&event_tx, &ctx, job.generation, dims),
                    );
                }
            })
            .ok();

        Self {
            tx: request_tx,
            requests,
            rx: event_rx,
            generation,
            thread,
        }
    }

    /// Holding `requests` keeps the queue open after the thread is gone, so
    /// sends no longer fail on their own: check that someone still reads it.
    fn worker_running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    fn drop_queued_requests(&self) {
        while self.requests.try_recv().is_ok() {}
    }

    pub(in crate::app) fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }

    pub(in crate::app) fn enqueue(
        &self,
        generation: u64,
        source: SharedSource,
        page_ids: Vec<PageId>,
    ) {
        if !self.worker_running() {
            // Nothing would read it, and a queued job holds its book open.
            self.drop_queued_requests();
            return;
        }
        // Best-effort: a full queue only holds stale jobs the worker will skip.
        let _ = self.tx.try_send(StripDimScanCommand::Scan(StripDimScanJob {
            generation,
            source,
            page_ids,
        }));
    }

    /// Stops the current scan and asks the worker to confirm it let go of the
    /// scanned source; the confirmation arrives on the returned receiver.
    /// Never blocks. `None` means no worker thread runs to hold a source.
    pub(in crate::app) fn cancel(&self, next_generation: u64) -> Option<Receiver<()>> {
        self.set_generation(next_generation);
        // Drain any buffered batches so a worker blocked on `deliver_batch`
        // wakes immediately and drops its source handle.
        while self.rx.try_recv().is_ok() {}
        // Every queued request is stale now; dropping them here also drops
        // the sources they hold. With this handle the only sender, the queue
        // then has room, so the confirmation request is never lost.
        self.drop_queued_requests();
        if !self.worker_running() {
            return None;
        }
        let (done_tx, done_rx) = bounded(1);
        self.tx
            .try_send(StripDimScanCommand::Sync(done_tx))
            .ok()
            .map(|()| done_rx)
    }

    pub(in crate::app) fn try_recv(&self) -> Option<StripDimBatch> {
        self.rx.try_recv().ok()
    }
}

/// Prefer a separately opened reader for serialized sources. The reopened
/// snapshot must still describe the exact page sequence represented by the
/// job's page ids; otherwise the best-effort scan is abandoned.
fn validated_scan_source(
    original: &SharedSource,
    reopened: Result<Option<SharedSource>, crate::core::source::SourceError>,
) -> Option<SharedSource> {
    match reopened {
        Ok(Some(source))
            if source.book_id() == original.book_id()
                && source.page_count() == original.page_count() =>
        {
            Some(source)
        }
        Ok(Some(_)) | Err(_) => None,
        Ok(None) => Some(original.clone()),
    }
}

/// Reads the dimensions of `page_ids` in order and hands them to `deliver`
/// in batches. Stops when `current` turns false (the scan was cancelled),
/// when `deliver` reports the receiver gone, or as soon as `source` no longer
/// reads a page prefix cheaply: a plugin without `source/readPrefix` finds
/// that out on its first prefix read, and every later one would download the
/// whole page and ask the plugin to fetch ahead of it.
fn scan_pages(
    source: &dyn BookSource,
    page_ids: &[PageId],
    current: impl Fn() -> bool,
    mut deliver: impl FnMut(Vec<(PageId, [u32; 2])>) -> bool,
) {
    let mut batch: Vec<(PageId, [u32; 2])> = Vec::with_capacity(STRIP_DIM_BATCH);
    for (index, &page_id) in page_ids.iter().enumerate() {
        if !current() || !source.reads_page_prefix_cheaply() {
            break;
        }
        if let Some(dims) = scan_page_dimensions(source, index) {
            batch.push((page_id, dims));
        }
        if batch.len() >= STRIP_DIM_BATCH && !deliver(std::mem::take(&mut batch)) {
            // Receiver dropped: abandon this book's scan.
            return;
        }
    }
    if !batch.is_empty() {
        deliver(batch);
    }
}

/// Deliver one batch and wake the UI to drain it. `false` means the receiver was
/// dropped (book closed / app exiting), signalling the worker to stop.
fn deliver_batch(
    tx: &Sender<StripDimBatch>,
    ctx: &egui::Context,
    generation: u64,
    dims: Vec<(PageId, [u32; 2])>,
) -> bool {
    if tx.send(StripDimBatch { generation, dims }).is_ok() {
        ctx.request_repaint();
        true
    } else {
        false
    }
}

/// Header-first, decoder-fallback pixel dimensions for one page. `None` when
/// neither path can determine a size (nothing is emitted for that page).
fn scan_page_dimensions(source: &dyn BookSource, index: usize) -> Option<[u32; 2]> {
    let bytes = source
        .read_page_prefix(index, STRIP_DIM_PREFIX_BYTES)
        .ok()?;
    let (width, height) = dimensions_from_header(&bytes).or_else(|| {
        ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()
    })?;
    Some([width, height])
}

/// Whether the current book needs its prescan started now (see the module
/// notes): shown in the strip, not yet scanned, more than one page, and a
/// page prefix costs only a prefix.
fn strip_dim_scan_wanted(view_mode: ViewMode, started: bool, source: &dyn BookSource) -> bool {
    view_mode == ViewMode::VerticalStrip
        && !started
        && source.page_count() > 1
        && source.reads_page_prefix_cheaply()
}

impl SuiSuiViewApp {
    fn ensure_strip_dim_scan_worker(&mut self) -> &StripDimScanWorker {
        let generation = self.strip_dim_scan_generation;
        let worker = self
            .strip_dim_scan
            .get_or_insert_with(|| StripDimScanWorker::new(self.egui_ctx.clone()));
        worker.set_generation(generation);
        worker
    }

    /// Start prescanning the current book's page dimensions if the strip needs
    /// them (`strip_dim_scan_wanted`); called when a book opens and when the
    /// strip is entered. No-op if page identity cannot be resolved.
    pub(in crate::app) fn kick_strip_dim_scan(&mut self) {
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        if !strip_dim_scan_wanted(
            self.view_mode,
            self.session.strip_dim_scan_started,
            source.as_ref(),
        ) {
            return;
        }
        self.session.strip_dim_scan_started = true;
        let page_count = source.page_count();
        let page_ids: Vec<PageId> = (0..page_count)
            .map_while(|index| source.page_id(index))
            .collect();
        if page_ids.len() != page_count {
            // A page-id gap would misalign index/id; skip rather than mispair.
            return;
        }
        let source = source.clone();
        let generation = self.strip_dim_scan_generation;
        self.ensure_strip_dim_scan_worker()
            .enqueue(generation, source, page_ids);
    }

    /// Cancels the prescan (see `StripDimScanWorker::cancel`); the receiver
    /// confirms the worker let go of the book. The book may be scanned again:
    /// a delete that fails keeps reading it.
    pub(in crate::app) fn cancel_strip_dim_scan(&mut self) -> Option<Receiver<()>> {
        self.session.strip_dim_scan_started = false;
        self.strip_dim_scan_generation = self.strip_dim_scan_generation.wrapping_add(1);
        let worker = self.strip_dim_scan.as_ref()?;
        worker.cancel(self.strip_dim_scan_generation)
    }

    pub(in crate::app) fn drain_strip_dim_scan_events(&mut self) {
        let batches: Vec<StripDimBatch> = match self.strip_dim_scan.as_ref() {
            Some(worker) => {
                let mut batches = Vec::new();
                while let Some(batch) = worker.try_recv() {
                    batches.push(batch);
                }
                batches
            }
            None => return,
        };
        let mut inserted = false;
        for batch in batches {
            if batch.generation != self.strip_dim_scan_generation {
                continue;
            }
            for (page_id, dims) in batch.dims {
                // `page_metrics` is the authoritative, EXIF-oriented size; never
                // let a pre-orientation header hint shadow it. (V2 reads
                // page_metrics first, hints only as a fallback.)
                if self.session.page_metrics.contains_key(&page_id) {
                    continue;
                }
                self.session.strip_dim_hints.insert(page_id, dims);
                inserted = true;
            }
        }
        if inserted {
            self.note_strip_dims_changed();
        }
    }
}

#[cfg(test)]
#[path = "scan_plugin_tests.rs"]
mod plugin_tests;

#[cfg(test)]
mod tests {
    use super::{strip_dim_scan_wanted, validated_scan_source};
    use crate::app::ViewMode;
    use crate::core::source::{BookSource, SharedSource, SourceError};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    struct StaticSource {
        path: PathBuf,
        book_id: &'static str,
        page_count: usize,
        cheap_prefix: bool,
    }

    impl BookSource for StaticSource {
        fn title(&self) -> &str {
            "static"
        }

        fn source_path(&self) -> &Path {
            &self.path
        }

        fn book_id(&self) -> &str {
            self.book_id
        }

        fn page_count(&self) -> usize {
            self.page_count
        }

        fn page_name(&self, index: usize) -> Option<&str> {
            (index < self.page_count).then_some("page.png")
        }

        fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
            if index < self.page_count {
                Ok(vec![index as u8])
            } else {
                Err(SourceError::InvalidPage {
                    index,
                    page_count: self.page_count,
                })
            }
        }

        fn reads_page_prefix_cheaply(&self) -> bool {
            self.cheap_prefix
        }
    }

    fn source(book_id: &'static str, page_count: usize) -> SharedSource {
        Arc::new(StaticSource {
            path: PathBuf::from(book_id),
            book_id,
            page_count,
            cheap_prefix: true,
        })
    }

    #[test]
    fn the_prescan_starts_once_and_only_for_the_strip() {
        let book = source("book", 20);
        let strip = ViewMode::VerticalStrip;
        assert!(strip_dim_scan_wanted(strip, false, book.as_ref()));
        assert!(!strip_dim_scan_wanted(strip, true, book.as_ref()));
        for paged in [
            ViewMode::Single,
            ViewMode::DoubleLeftToRight,
            ViewMode::SmartDoubleRightToLeft,
        ] {
            assert!(!strip_dim_scan_wanted(paged, false, book.as_ref()));
        }
        assert!(!strip_dim_scan_wanted(
            strip,
            false,
            source("one", 1).as_ref()
        ));
    }

    #[test]
    fn books_whose_page_prefix_costs_the_whole_page_are_not_prescanned() {
        // 7Z and RAR: a prefix read decodes the page, and in a solid archive
        // every page before it.
        let archive = StaticSource {
            path: PathBuf::from("solid.cb7"),
            book_id: "solid",
            page_count: 200,
            cheap_prefix: false,
        };
        assert!(!strip_dim_scan_wanted(
            ViewMode::VerticalStrip,
            false,
            &archive
        ));
    }

    #[test]
    fn independent_scan_reader_must_match_the_original_snapshot() {
        let original = source("book", 2);

        assert!(validated_scan_source(&original, Ok(Some(source("other", 2)))).is_none());
        assert!(validated_scan_source(&original, Ok(Some(source("book", 3)))).is_none());
    }

    #[test]
    fn independent_scan_reader_failures_skip_only_the_background_scan() {
        let original = source("book", 2);

        assert!(validated_scan_source(
            &original,
            Err(SourceError::Unsupported("synthetic failure".to_owned()))
        )
        .is_none());
    }

    #[test]
    fn concurrent_sources_keep_using_the_original_scan_reader() {
        let original = source("book", 2);
        let selected = validated_scan_source(&original, Ok(None)).unwrap();

        assert!(Arc::ptr_eq(&selected, &original));
    }

    /// Reads of page 0 wait until the test lets them go.
    struct GatedSource {
        started: crossbeam_channel::Sender<()>,
        release: crossbeam_channel::Receiver<()>,
    }

    impl BookSource for GatedSource {
        fn title(&self) -> &str {
            "gated"
        }

        fn source_path(&self) -> &Path {
            Path::new("gated")
        }

        fn book_id(&self) -> &str {
            "gated"
        }

        fn page_count(&self) -> usize {
            2
        }

        fn page_name(&self, _index: usize) -> Option<&str> {
            Some("page.png")
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            let _ = self.started.try_send(());
            let _ = self.release.recv();
            Ok(Vec::new())
        }

        fn reads_page_prefix_cheaply(&self) -> bool {
            true
        }
    }

    #[test]
    fn cancel_gets_its_confirmation_through_a_queue_full_of_stale_scans() {
        use super::{StripDimScanWorker, STRIP_DIM_REQUEST_QUEUE};
        use crate::core::source::PageId;
        use crossbeam_channel::bounded;
        use std::time::Duration;

        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let worker = StripDimScanWorker::new(egui::Context::default());
        let busy: SharedSource = Arc::new(GatedSource {
            started: started_tx,
            release: release_rx,
        });
        worker.enqueue(0, busy, vec![PageId(0)]);
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let stale = source("stale", 2);
        for _ in 0..STRIP_DIM_REQUEST_QUEUE {
            worker.enqueue(0, stale.clone(), vec![PageId(0)]);
        }
        assert_eq!(Arc::strong_count(&stale), 1 + STRIP_DIM_REQUEST_QUEUE);

        let confirmed = worker.cancel(1).expect("the confirmation request is sent");
        assert_eq!(Arc::strong_count(&stale), 1, "stale scans let go");
        release_tx.send(()).unwrap();
        confirmed
            .recv_timeout(Duration::from_secs(5))
            .expect("the worker confirms it let go");
    }
}
