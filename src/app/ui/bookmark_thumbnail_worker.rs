use super::bookmark_thumbnail_cache::{
    clear_thumbnail_prune_pending, has_pending_thumbnail_prune, read_cached_thumbnail,
    retain_cached_thumbnails, store_cached_thumbnail, BookmarkThumbnailDiskEntry,
};
#[cfg(test)]
use super::bookmark_thumbnail_cache::{
    clear_thumbnail_prune_pending_in, has_pending_thumbnail_prune_in, retain_cached_thumbnails_in,
};
use super::bookmark_thumbnails::{
    bookmark_entry_cache_keys, bookmark_thumbnail_cache_key, BookmarkThumbnailCommand,
    BookmarkThumbnailEvent, BookmarkThumbnailFailure, BookmarkThumbnailKey,
};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use crate::core::perf_trace::{self, PerfField};
use crate::core::source::{open_source_from_path_for_preview, BookSource, SharedSource};
use crate::core::state::StateStore;
use crate::core::worker::{prepare_image_with_options, DecodeOptions, PREVIEW_TARGET_LONG_EDGE};
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use egui::{self, ColorImage, Vec2};
use lru::LruCache;
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use std::time::{Duration, Instant};

const THUMBNAIL_TEXTURE_LONG_EDGE: usize = 96;
const THUMBNAIL_SOURCE_CACHE_LIMIT: usize = 8;
const THUMBNAIL_CACHE_PRUNE_INTERVAL: usize = 32;

#[derive(Clone)]
pub(super) enum ThumbnailSource {
    Opened(SharedSource),
    KnownPath(PathBuf),
}

struct QueuedThumbnailRequest {
    key: BookmarkThumbnailKey,
    source: Option<ThumbnailSource>,
    decode: DecodeOptions,
}

pub(super) fn run_thumbnail_worker(
    command_rx: Receiver<BookmarkThumbnailCommand>,
    event_tx: Sender<BookmarkThumbnailEvent>,
    ctx: egui::Context,
    cleanup_generation: Arc<AtomicU64>,
    cleanup_pending: Arc<AtomicBool>,
    shutdown_requested: Arc<AtomicBool>,
) {
    let mut worker =
        ThumbnailWorkerState::with_controls(cleanup_generation.clone(), shutdown_requested.clone());
    let mut requests = VecDeque::<QueuedThumbnailRequest>::new();
    let mut pending_forget: Option<(StateStore, u64)> = None;
    let mut pending_recovery: Option<StateStore> = None;
    let mut shutting_down = false;

    loop {
        // Always drain available commands first so bookmark-deletion cleanups
        // take priority over queued thumbnail decode requests and coalesce bursts.
        loop {
            match command_rx.try_recv() {
                Ok(BookmarkThumbnailCommand::Request {
                    key,
                    source,
                    decode,
                }) => requests.push_back(QueuedThumbnailRequest {
                    key,
                    source,
                    decode,
                }),
                Ok(BookmarkThumbnailCommand::ForgetRemoved { store, generation }) => {
                    pending_forget = Some((*store, generation));
                }
                Ok(BookmarkThumbnailCommand::RecoverPendingCleanup { store }) => {
                    pending_recovery = Some(*store);
                }
                Ok(BookmarkThumbnailCommand::EvictSource { path, done }) => {
                    worker.evict_source(&path);
                    cancel_requests_for_path(&mut requests, &path, &event_tx, &ctx);
                    let _ = done.send(());
                }
                Ok(BookmarkThumbnailCommand::Shutdown) => {
                    shutting_down = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    shutting_down = true;
                    break;
                }
            }
        }

        if let Some((store, generation)) = pending_forget.take() {
            if forget_removed_thumbnails(&store)
                && cleanup_generation.load(Ordering::Acquire) == generation
            {
                cleanup_pending.store(false, Ordering::Release);
            }
            continue;
        }

        if shutting_down || shutdown_requested.load(Ordering::Acquire) {
            // A recovery not yet run keeps its marker for the next launch.
            break;
        }

        // On this thread, between thumbnail writes: a thumbnail written
        // before it belongs to a bookmark already in `store`.
        if let Some(store) = pending_recovery.take() {
            recover_pending_cleanup(&store);
            continue;
        }

        let Some(request) = requests.pop_front() else {
            match command_rx.recv() {
                Ok(BookmarkThumbnailCommand::Request {
                    key,
                    source,
                    decode,
                }) => requests.push_back(QueuedThumbnailRequest {
                    key,
                    source,
                    decode,
                }),
                Ok(BookmarkThumbnailCommand::ForgetRemoved { store, generation }) => {
                    pending_forget = Some((*store, generation));
                }
                Ok(BookmarkThumbnailCommand::RecoverPendingCleanup { store }) => {
                    pending_recovery = Some(*store);
                }
                Ok(BookmarkThumbnailCommand::EvictSource { path, done }) => {
                    worker.evict_source(&path);
                    cancel_requests_for_path(&mut requests, &path, &event_tx, &ctx);
                    let _ = done.send(());
                }
                Ok(BookmarkThumbnailCommand::Shutdown) | Err(_) => {
                    shutting_down = true;
                }
            }
            continue;
        };

        let start_generation = cleanup_generation.load(Ordering::Acquire);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        let started = Instant::now();
        let loaded = catch_unwind(AssertUnwindSafe(|| {
            worker.load_thumbnail_checked(
                &request.key,
                request.source,
                request.decode,
                start_generation,
            )
        }))
        .unwrap_or_else(|_| {
            // One malformed file must not end the thread. Its reader may be
            // left locked, which would fail every later page of the book.
            worker.sources.clear();
            Err(BookmarkThumbnailFailure::SourceOpenFailed)
        });
        let event = match loaded {
            Ok((image, original_size)) => BookmarkThumbnailEvent::Ready {
                key: request.key,
                image,
                original_size,
                generation: start_generation,
            },
            Err(reason) => BookmarkThumbnailEvent::Failed {
                key: request.key,
                reason,
            },
        };
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        perf_trace::record_duration_if_at_least(
            "bookmark_thumbnail_prepare",
            started.elapsed(),
            Duration::from_millis(40),
            &[PerfField::Bool(
                "cancel_requested",
                shutdown_requested.load(Ordering::Acquire),
            )],
        );
        if shutdown_requested.load(Ordering::Acquire) {
            // Do not break without draining any deletion cleanup queued while
            // this decode was running.
            shutting_down = true;
            continue;
        }
        let _ = event_tx.send(event);
        ctx.request_repaint();
    }
}

fn recover_pending_cleanup(store: &StateStore) -> bool {
    if !has_pending_thumbnail_prune() {
        return false;
    }
    forget_removed_thumbnails(store)
}

#[cfg(test)]
pub(super) fn recover_pending_cleanup_in(cache_dir: &Path, store: &StateStore) -> bool {
    if !has_pending_thumbnail_prune_in(cache_dir) {
        return false;
    }
    forget_removed_thumbnails_in(cache_dir, store)
}

fn forget_removed_thumbnails(store: &StateStore) -> bool {
    // An unreadable library must not look like "no bookmarks left".
    let Ok(entries) = store.try_all_page_bookmarks() else {
        return false;
    };
    if retain_cached_thumbnails(bookmark_entry_cache_keys(&entries)).is_ok() {
        clear_thumbnail_prune_pending();
        true
    } else {
        false
    }
}

#[cfg(test)]
fn forget_removed_thumbnails_in(cache_dir: &Path, store: &StateStore) -> bool {
    let Ok(entries) = store.try_all_page_bookmarks() else {
        return false;
    };
    if retain_cached_thumbnails_in(cache_dir, bookmark_entry_cache_keys(&entries)).is_ok() {
        clear_thumbnail_prune_pending_in(cache_dir);
        true
    } else {
        false
    }
}

struct ThumbnailWorkerState {
    sources: LruCache<PathBuf, CachedThumbnailSource>,
    thumbnail_writes_since_prune: usize,
    cleanup_generation: Arc<AtomicU64>,
    shutdown_requested: Arc<AtomicBool>,
}

impl ThumbnailWorkerState {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_controls(Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)))
    }

    fn with_controls(
        cleanup_generation: Arc<AtomicU64>,
        shutdown_requested: Arc<AtomicBool>,
    ) -> Self {
        Self {
            sources: LruCache::new(NonZeroUsize::new(THUMBNAIL_SOURCE_CACHE_LIMIT).unwrap()),
            thumbnail_writes_since_prune: THUMBNAIL_CACHE_PRUNE_INTERVAL.saturating_sub(1),
            cleanup_generation,
            shutdown_requested,
        }
    }

    #[cfg(test)]
    fn load_thumbnail(
        &mut self,
        key: &BookmarkThumbnailKey,
        source: Option<ThumbnailSource>,
        decode: DecodeOptions,
    ) -> Result<(Arc<ColorImage>, Vec2), BookmarkThumbnailFailure> {
        let start_generation = self.cleanup_generation.load(Ordering::Acquire);
        self.load_thumbnail_checked(key, source, decode, start_generation)
    }

    fn load_thumbnail_checked(
        &mut self,
        key: &BookmarkThumbnailKey,
        source: Option<ThumbnailSource>,
        decode: DecodeOptions,
        start_generation: u64,
    ) -> Result<(Arc<ColorImage>, Vec2), BookmarkThumbnailFailure> {
        let _stall_scope =
            crate::core::stall_trace::scope(crate::core::stall_trace::Stage::Thumbnail);
        let disk_entry = BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(key));
        if let Ok(Some(image)) = read_cached_thumbnail(&disk_entry) {
            let original_size = egui::vec2(image.size[0] as f32, image.size[1] as f32);
            return Ok((Arc::new(image), original_size));
        }

        let source = source.ok_or(BookmarkThumbnailFailure::MissingSource)?;
        let (source, forced_page) = self
            .open_thumbnail_source(source)
            .map_err(|_| BookmarkThumbnailFailure::SourceOpenFailed)?;
        let page_index = resolve_thumbnail_page(
            source.as_ref(),
            key.page_name.as_deref(),
            key.page,
            forced_page,
        )
        .ok_or(BookmarkThumbnailFailure::PageMissing)?;

        let bytes = source
            .read_page(page_index)
            .map_err(|_| BookmarkThumbnailFailure::ReadFailed)?;
        let page = prepare_image_with_options(&bytes, PREVIEW_TARGET_LONG_EDGE, decode)
            .map_err(|_| BookmarkThumbnailFailure::DecodeFailed)?;
        let original_size = egui::vec2(page.original_width as f32, page.original_height as f32);
        let image = thumbnail_color_image(&page.color_image());
        // If a bookmark deletion or shutdown arrived while decoding, do not
        // write the result back to disk where it could resurrect a deleted PNG.
        if self.cleanup_generation.load(Ordering::Acquire) == start_generation
            && !self.shutdown_requested.load(Ordering::Acquire)
        {
            let _ = store_cached_thumbnail(&disk_entry, &image, self.should_prune_after_store());
        }
        Ok((Arc::new(image), original_size))
    }

    fn open_thumbnail_source(
        &mut self,
        source: ThumbnailSource,
    ) -> Result<(SharedSource, Option<usize>), ()> {
        match source {
            ThumbnailSource::Opened(source) => Ok((source, None)),
            ThumbnailSource::KnownPath(path) => {
                if let Some(cached) = self.sources.get(&path) {
                    return Ok((cached.source.clone(), cached.forced_page));
                }
                // A preview open: plugin books are not taken for the book being read.
                let (source, forced_page) =
                    open_source_from_path_for_preview(&path).map_err(|_| ())?;
                self.sources.put(
                    path,
                    CachedThumbnailSource {
                        source: source.clone(),
                        forced_page,
                    },
                );
                Ok((source, forced_page))
            }
        }
    }

    fn should_prune_after_store(&mut self) -> bool {
        self.thumbnail_writes_since_prune += 1;
        if self.thumbnail_writes_since_prune < THUMBNAIL_CACHE_PRUNE_INTERVAL {
            return false;
        }
        self.thumbnail_writes_since_prune = 0;
        true
    }

    fn evict_source(&mut self, target: &Path) {
        let keys_to_remove: Vec<PathBuf> = self
            .sources
            .iter()
            .filter(|(key, cached)| {
                paths_match(key, target) || paths_match(cached.source.source_path(), target)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys_to_remove {
            self.sources.pop(&key);
        }
    }
}

/// Drops the queued requests that would reopen `path` and reports each one,
/// so the list does not wait on them forever (a spinner repaints every frame)
/// and asks again the next time it shows the row.
fn cancel_requests_for_path(
    requests: &mut VecDeque<QueuedThumbnailRequest>,
    path: &Path,
    event_tx: &Sender<BookmarkThumbnailEvent>,
    ctx: &egui::Context,
) {
    let mut cancelled = false;
    requests.retain(|request| {
        if !thumbnail_request_matches_path(request, path) {
            return true;
        }
        let _ = event_tx.send(BookmarkThumbnailEvent::Cancelled {
            key: request.key.clone(),
        });
        cancelled = true;
        false
    });
    if cancelled {
        ctx.request_repaint();
    }
}

fn thumbnail_request_matches_path(request: &QueuedThumbnailRequest, target: &Path) -> bool {
    match request.source.as_ref() {
        Some(ThumbnailSource::Opened(source)) => paths_match(source.source_path(), target),
        Some(ThumbnailSource::KnownPath(path)) => paths_match(path, target),
        None => false,
    }
}

/// By spelling only: an eviction must answer at once even when a cached
/// book sits on a share that stopped responding.
fn paths_match(left: &Path, right: &Path) -> bool {
    crate::app::deletion::same_path_lexically(left, right)
}

#[derive(Clone)]
struct CachedThumbnailSource {
    source: SharedSource,
    forced_page: Option<usize>,
}

pub(super) fn thumbnail_source(
    source: Option<SharedSource>,
    known_path: Option<&str>,
) -> Option<ThumbnailSource> {
    source
        .map(ThumbnailSource::Opened)
        .or_else(|| known_path.map(|path| ThumbnailSource::KnownPath(PathBuf::from(path))))
}

/// A named bookmark shows its own page or nothing: when that page's file is
/// gone its index belongs to another page. Only legacy bookmarks without a
/// name fall back to their index.
fn resolve_thumbnail_page(
    source: &dyn BookSource,
    page_name: Option<&str>,
    page: usize,
    forced_page: Option<usize>,
) -> Option<usize> {
    if let Some(page_name) = page_name {
        return (0..source.page_count()).find(|&index| {
            source
                .page_name(index)
                .is_some_and(|candidate| candidate == page_name)
        });
    }
    if page < source.page_count() {
        return Some(page);
    }
    forced_page.filter(|index| *index < source.page_count())
}

fn thumbnail_color_image(source: &ColorImage) -> ColorImage {
    let [source_width, source_height] = source.size;
    let longest = source_width.max(source_height);
    if longest <= THUMBNAIL_TEXTURE_LONG_EDGE {
        return source.clone();
    }

    let scale = THUMBNAIL_TEXTURE_LONG_EDGE as f32 / longest as f32;
    let width = ((source_width as f32 * scale).round() as usize).max(1);
    let height = ((source_height as f32 * scale).round() as usize).max(1);
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        let source_y = ((y * source_height) / height).min(source_height.saturating_sub(1));
        for x in 0..width {
            let source_x = ((x * source_width) / width).min(source_width.saturating_sub(1));
            pixels.push(source.pixels[source_y * source_width + source_x]);
        }
    }
    ColorImage::new([width, height], pixels)
}

#[cfg(test)]
mod tests {
    use super::{
        resolve_thumbnail_page, run_thumbnail_worker, thumbnail_color_image, ThumbnailSource,
        ThumbnailWorkerState,
    };
    use crate::app::ui::bookmark_thumbnail_cache::{
        store_cached_thumbnail, BookmarkThumbnailDiskEntry,
    };
    use crate::app::ui::bookmark_thumbnails::{
        bookmark_thumbnail_cache_key, BookmarkThumbnailCommand, BookmarkThumbnailEvent,
        BookmarkThumbnailFailure, BookmarkThumbnailKey,
    };
    use crate::core::source::{BookSource, SharedSource, SourceError};
    use crate::core::worker::DecodeOptions;
    use crossbeam_channel::unbounded;
    use egui::{self, Color32, ColorImage};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn page_resolution_prefers_page_name_before_index() {
        let source = MockSource::new(vec![
            "001.png".to_owned(),
            "002.png".to_owned(),
            "target.png".to_owned(),
        ]);

        assert_eq!(
            resolve_thumbnail_page(&source, Some("target.png"), 0, None),
            Some(2)
        );
        // A page whose file is gone shows no thumbnail rather than the page
        // that now sits at its old index.
        assert_eq!(
            resolve_thumbnail_page(&source, Some("missing.png"), 1, None),
            None
        );
        assert_eq!(
            resolve_thumbnail_page(&source, Some("missing.png"), 1, Some(0)),
            None
        );
        // Legacy bookmarks without a name still use their index.
        assert_eq!(resolve_thumbnail_page(&source, None, 1, None), Some(1));
        assert_eq!(resolve_thumbnail_page(&source, None, 7, Some(0)), Some(0));
    }

    #[test]
    fn thumbnail_image_downscales_long_edge() {
        let source = ColorImage::new([360, 180], vec![Color32::WHITE; 360 * 180]);
        let thumbnail = thumbnail_color_image(&source);

        assert_eq!(thumbnail.size, [96, 48]);
    }

    #[test]
    fn cached_thumbnail_is_returned_without_source() {
        let _cache_guard = super::super::bookmark_thumbnail_cache::lock_test_thumbnail_cache();
        let key = sample_key("disk-first");
        let entry = BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(&key));
        let source_image = ColorImage::new([3, 2], vec![Color32::WHITE; 6]);
        store_cached_thumbnail(&entry, &source_image, false).unwrap();

        let mut worker = ThumbnailWorkerState::new();
        let (image, original_size) = worker
            .load_thumbnail(&key, None, DecodeOptions::default())
            .unwrap();

        assert_eq!(image.size, [3, 2]);
        assert_eq!(image.pixels, source_image.pixels);
        assert_eq!(original_size, egui::vec2(3.0, 2.0));
        let _ = std::fs::remove_file(entry.path_for_test());
    }

    #[test]
    fn missing_source_reports_failure_reason() {
        let mut worker = ThumbnailWorkerState::new();
        let reason = worker
            .load_thumbnail(
                &sample_key("missing-source"),
                None,
                DecodeOptions::default(),
            )
            .unwrap_err();

        assert_eq!(reason, BookmarkThumbnailFailure::MissingSource);
    }

    #[test]
    fn page_missing_reports_failure_reason() {
        let mut worker = ThumbnailWorkerState::new();
        let source = Arc::new(MockSource::new(Vec::new())) as SharedSource;
        let reason = worker
            .load_thumbnail(
                &sample_key("page-missing"),
                Some(ThumbnailSource::Opened(source)),
                DecodeOptions::default(),
            )
            .unwrap_err();

        assert_eq!(reason, BookmarkThumbnailFailure::PageMissing);
    }

    #[test]
    fn read_failure_reports_failure_reason() {
        let mut worker = ThumbnailWorkerState::new();
        let source = Arc::new(MockSource::read_failing(vec!["001.png".to_owned()])) as SharedSource;
        let reason = worker
            .load_thumbnail(
                &sample_key("read-failed"),
                Some(ThumbnailSource::Opened(source)),
                DecodeOptions::default(),
            )
            .unwrap_err();

        assert_eq!(reason, BookmarkThumbnailFailure::ReadFailed);
    }

    #[test]
    fn decode_failure_reports_failure_reason() {
        let mut worker = ThumbnailWorkerState::new();
        let source = Arc::new(MockSource::with_bytes(
            vec!["001.png".to_owned()],
            b"not an image".to_vec(),
        )) as SharedSource;
        let reason = worker
            .load_thumbnail(
                &sample_key("decode-failed"),
                Some(ThumbnailSource::Opened(source)),
                DecodeOptions::default(),
            )
            .unwrap_err();

        assert_eq!(reason, BookmarkThumbnailFailure::DecodeFailed);
    }

    #[test]
    fn a_book_that_panics_leaves_the_other_thumbnails_loading() {
        let _cache_guard = super::super::bookmark_thumbnail_cache::lock_test_thumbnail_cache();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let (command_tx, command_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let worker = std::thread::spawn(move || {
            run_thumbnail_worker(
                command_rx,
                event_tx,
                egui::Context::default(),
                Arc::default(),
                Arc::default(),
                Arc::default(),
            )
        });
        let (broken, good) = (sample_key("panics"), sample_key("after-panic"));
        for (key, read) in [
            (broken.clone(), MockRead::Panic),
            (good.clone(), MockRead::Bytes(png.into_inner())),
        ] {
            let names = vec!["001.png".to_owned()];
            let source = Arc::new(MockSource { names, read });
            command_tx
                .send(BookmarkThumbnailCommand::Request {
                    key,
                    source: Some(ThumbnailSource::Opened(source)),
                    decode: DecodeOptions::default(),
                })
                .unwrap();
        }

        let failed = event_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(
            failed,
            BookmarkThumbnailEvent::Failed {
                key,
                reason: BookmarkThumbnailFailure::SourceOpenFailed,
            } if key == broken
        ));
        let ready = event_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(
            ready,
            BookmarkThumbnailEvent::Ready { key, .. } if key == good
        ));
        drop(command_tx);
        worker.join().unwrap();
        let entry = BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(&good));
        let _ = std::fs::remove_file(entry.path_for_test());
    }

    struct MockSource {
        names: Vec<String>,
        read: MockRead,
    }

    impl MockSource {
        fn new(names: Vec<String>) -> Self {
            Self {
                names,
                read: MockRead::Unused,
            }
        }

        fn read_failing(names: Vec<String>) -> Self {
            Self {
                names,
                read: MockRead::Fail,
            }
        }

        fn with_bytes(names: Vec<String>, bytes: Vec<u8>) -> Self {
            Self {
                names,
                read: MockRead::Bytes(bytes),
            }
        }
    }

    enum MockRead {
        Unused,
        Panic,
        Fail,
        Bytes(Vec<u8>),
    }

    impl BookSource for MockSource {
        fn title(&self) -> &str {
            "mock"
        }

        fn source_path(&self) -> &Path {
            Path::new("mock")
        }

        fn book_id(&self) -> &str {
            "mock"
        }

        fn page_count(&self) -> usize {
            self.names.len()
        }

        fn page_name(&self, index: usize) -> Option<&str> {
            self.names.get(index).map(String::as_str)
        }

        fn page_file_path(&self, _index: usize) -> Option<PathBuf> {
            None
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            match &self.read {
                MockRead::Unused => unreachable!("page resolution tests do not read image bytes"),
                MockRead::Panic => panic!("synthetic reader panic"),
                MockRead::Fail => Err(SourceError::Unsupported("read failed".to_owned())),
                MockRead::Bytes(bytes) => Ok(bytes.clone()),
            }
        }
    }

    fn sample_key(label: &str) -> BookmarkThumbnailKey {
        BookmarkThumbnailKey {
            book_id: format!("book-{label}-{:?}", std::thread::current().id()),
            known_path: Some(format!("C:/books/{label}.cbz")),
            page: 0,
            page_name: Some("001.png".to_owned()),
        }
    }
}
