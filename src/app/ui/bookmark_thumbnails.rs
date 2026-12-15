use super::bookmark_thumbnail_cache::mark_thumbnail_prune_pending;
use super::bookmark_thumbnail_worker::{run_thumbnail_worker, thumbnail_source, ThumbnailSource};
use crate::core::perf_trace::{self, PerfField};
use crate::core::source::SharedSource;
use crate::core::state::{PageBookmarkEntry, StateStore};
use crate::core::worker::DecodeOptions;
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use egui::{self, Color32, ColorImage, TextureHandle, TextureOptions, Vec2};
use lru::LruCache;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const THUMBNAIL_CACHE_LIMIT: usize = 64;
const MAX_THUMBNAIL_UPLOADS_PER_FRAME: usize = 4;
const MAX_THUMBNAIL_EVENTS_PER_FRAME: usize = 32;
/// v4: cached PNGs store straight (unmultiplied) RGBA instead of egui's
/// premultiplied Color32 channels, so translucent thumbnails stay accurate on
/// reload.
const THUMBNAIL_DISK_CACHE_VERSION: &str = "suisuiview:bookmark-thumbnail-v4";
const FAILED_THUMBNAIL_RETRY_AFTER: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct BookmarkThumbnailKey {
    pub(super) book_id: String,
    pub(super) known_path: Option<String>,
    pub(super) page: usize,
    pub(super) page_name: Option<String>,
}

struct BookmarkThumbnailEntry {
    texture: TextureHandle,
    original_size: Vec2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum BookmarkThumbnailFailure {
    MissingSource,
    SourceOpenFailed,
    PageMissing,
    ReadFailed,
    DecodeFailed,
}

pub(in crate::app) enum BookmarkThumbnailState {
    Ready {
        texture: TextureHandle,
        original_size: Vec2,
    },
    Loading,
    Failed,
}

pub(super) enum BookmarkThumbnailCommand {
    Request {
        key: BookmarkThumbnailKey,
        source: Option<ThumbnailSource>,
        decode: DecodeOptions,
    },
    /// Delete cached thumbnails of bookmarks missing from `store`. The worker
    /// prioritizes this ahead of queued thumbnail requests and still runs it
    /// before exiting on shutdown, while coalescing a burst of deletions into
    /// one scan. Boxed so the rare snapshot does not inflate every `Request`.
    ForgetRemoved {
        store: Box<StateStore>,
        generation: u64,
    },
    /// Finish a cleanup an earlier run left pending (its marker file says
    /// so), with the bookmarks `store` holds when the worker gets to it. Run
    /// by the worker so it cannot delete a thumbnail the worker writes for a
    /// bookmark added meanwhile.
    RecoverPendingCleanup {
        store: Box<StateStore>,
    },
    /// Drop any open `SharedSource` handle cached or queued for `path` so a
    /// pending file delete on Windows does not see a lingering open handle.
    EvictSource {
        path: PathBuf,
        done: Sender<()>,
    },
    Shutdown,
}

pub(super) enum BookmarkThumbnailEvent {
    Ready {
        key: BookmarkThumbnailKey,
        image: Arc<ColorImage>,
        original_size: Vec2,
        generation: u64,
    },
    Failed {
        key: BookmarkThumbnailKey,
        reason: BookmarkThumbnailFailure,
    },
    /// The request was dropped unanswered (its source was evicted for a
    /// delete), so it may be asked for again.
    Cancelled { key: BookmarkThumbnailKey },
}

pub(in crate::app) struct BookmarkThumbnails {
    command_tx: Sender<BookmarkThumbnailCommand>,
    event_rx: Receiver<BookmarkThumbnailEvent>,
    entries: LruCache<BookmarkThumbnailKey, BookmarkThumbnailEntry>,
    inflight: HashSet<BookmarkThumbnailKey>,
    failed: HashMap<BookmarkThumbnailKey, (Instant, BookmarkThumbnailFailure)>,
    cleanup_generation: Arc<AtomicU64>,
    cleanup_pending: Arc<AtomicBool>,
    shutdown_requested: Arc<AtomicBool>,
    stopped_rx: Receiver<()>,
    join: Option<JoinHandle<()>>,
}

impl BookmarkThumbnails {
    pub(in crate::app) fn new(ctx: egui::Context) -> Self {
        let (command_tx, command_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let (stopped_tx, stopped_rx) = bounded(1);
        let cleanup_generation = Arc::new(AtomicU64::new(0));
        let cleanup_pending = Arc::new(AtomicBool::new(false));
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let worker_cleanup_generation = cleanup_generation.clone();
        let worker_cleanup_pending = cleanup_pending.clone();
        let worker_shutdown_requested = shutdown_requested.clone();
        let join = thread::Builder::new()
            .name("suisuiview-bookmark-thumbnails".to_owned())
            .spawn(move || {
                run_thumbnail_worker(
                    command_rx,
                    event_tx,
                    ctx,
                    worker_cleanup_generation,
                    worker_cleanup_pending,
                    worker_shutdown_requested,
                );
                let _ = stopped_tx.send(());
            })
            .expect("bookmark thumbnail worker should start");

        Self {
            command_tx,
            event_rx,
            entries: LruCache::new(NonZeroUsize::new(THUMBNAIL_CACHE_LIMIT).unwrap()),
            inflight: HashSet::new(),
            failed: HashMap::new(),
            cleanup_generation,
            cleanup_pending,
            shutdown_requested,
            stopped_rx,
            join: Some(join),
        }
    }

    /// Has the worker finish a disk-cache cleanup that a previous run exited
    /// before finishing, in order with its thumbnail writes. Normal launches
    /// cost the worker a single marker-file check, without touching SQLite
    /// or scanning the cache folder.
    pub(in crate::app) fn recover_pending_cleanup(&self, store: StateStore) {
        // A worker that is gone leaves the marker for the next launch.
        let _ = self
            .command_tx
            .send(BookmarkThumbnailCommand::RecoverPendingCleanup {
                store: Box::new(store),
            });
    }

    pub(in crate::app) fn clear(&mut self) {
        self.entries.clear();
        self.inflight.clear();
        self.failed.clear();
    }

    pub(in crate::app) fn drain(&mut self, ctx: &egui::Context) {
        let mut uploads = 0;
        let mut processed = 0;
        while uploads < MAX_THUMBNAIL_UPLOADS_PER_FRAME
            && processed < MAX_THUMBNAIL_EVENTS_PER_FRAME
        {
            let Ok(event) = self.event_rx.try_recv() else {
                break;
            };
            processed += 1;
            match event {
                BookmarkThumbnailEvent::Ready {
                    key,
                    image,
                    original_size,
                    generation,
                } => {
                    self.inflight.remove(&key);
                    self.failed.remove(&key);
                    if generation != self.cleanup_generation.load(Ordering::Acquire) {
                        continue;
                    }
                    let texture = ctx.load_texture(
                        key.texture_label(),
                        egui::ImageData::Color(image),
                        TextureOptions::LINEAR,
                    );
                    self.entries.put(
                        key,
                        BookmarkThumbnailEntry {
                            texture,
                            original_size,
                        },
                    );
                    uploads += 1;
                }
                BookmarkThumbnailEvent::Failed { key, reason } => {
                    self.inflight.remove(&key);
                    self.failed.insert(key, (Instant::now(), reason));
                }
                BookmarkThumbnailEvent::Cancelled { key } => {
                    self.inflight.remove(&key);
                }
            }
        }
        if processed > 0 {
            ctx.request_repaint();
        }
    }

    pub(in crate::app) fn thumbnail(
        &mut self,
        source: Option<SharedSource>,
        book_id: &str,
        known_path: Option<&str>,
        page: usize,
        page_name: Option<&str>,
        decode: DecodeOptions,
    ) -> BookmarkThumbnailState {
        let key = BookmarkThumbnailKey::new(book_id, known_path, page, page_name);
        if let Some(entry) = self.entries.get(&key) {
            return BookmarkThumbnailState::Ready {
                texture: entry.texture.clone(),
                original_size: entry.original_size,
            };
        }
        if let Some((failed_at, _reason)) = self.failed.get(&key).copied() {
            if failed_at.elapsed() < FAILED_THUMBNAIL_RETRY_AFTER {
                return BookmarkThumbnailState::Failed;
            }
            self.failed.remove(&key);
        }
        let source = thumbnail_source(source, key.known_path.as_deref());
        if let Err(_reason) = self.enqueue_request(key, source, decode) {
            return BookmarkThumbnailState::Failed;
        }
        BookmarkThumbnailState::Loading
    }

    pub(in crate::app) fn prewarm(
        &mut self,
        source: Option<SharedSource>,
        book_id: &str,
        known_path: Option<&str>,
        page: usize,
        page_name: Option<&str>,
        decode: DecodeOptions,
    ) {
        let key = BookmarkThumbnailKey::new(book_id, known_path, page, page_name);
        if self.entries.contains(&key) {
            return;
        }
        self.failed.remove(&key);
        let source = thumbnail_source(source, key.known_path.as_deref());
        let _ = self.enqueue_request(key, source, decode);
    }

    pub(in crate::app) fn forget_removed_bookmarks(&mut self, store: StateStore) {
        let generation = self.cleanup_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.cleanup_pending.store(true, Ordering::Release);
        if self
            .command_tx
            .send(BookmarkThumbnailCommand::ForgetRemoved {
                store: Box::new(store),
                generation,
            })
            .is_err()
        {
            mark_thumbnail_prune_pending();
        }
    }

    /// Asks the worker to drop its cached and queued sources for `path`; the
    /// returned receiver confirms it did. Does not wait.
    pub(in crate::app) fn begin_evict_source(&self, path: &Path) -> Option<Receiver<()>> {
        let (done_tx, done_rx) = bounded(1);
        self.command_tx
            .send(BookmarkThumbnailCommand::EvictSource {
                path: path.to_path_buf(),
                done: done_tx,
            })
            .ok()
            .map(|()| done_rx)
    }

    pub(in crate::app) fn forget_removed_bookmark_key(
        &mut self,
        store: StateStore,
        book_id: &str,
        known_path: Option<&str>,
        page: usize,
        page_name: Option<&str>,
    ) {
        let key = BookmarkThumbnailKey::new(book_id, known_path, page, page_name);
        self.entries.pop(&key);
        self.inflight.remove(&key);
        self.failed.remove(&key);
        self.forget_removed_bookmarks(store);
    }

    fn enqueue_request(
        &mut self,
        key: BookmarkThumbnailKey,
        source: Option<ThumbnailSource>,
        decode: DecodeOptions,
    ) -> Result<(), BookmarkThumbnailFailure> {
        if !self.inflight.insert(key.clone()) {
            return Ok(());
        }
        if self
            .command_tx
            .send(BookmarkThumbnailCommand::Request {
                key: key.clone(),
                source,
                decode,
            })
            .is_err()
        {
            self.inflight.remove(&key);
            let reason = BookmarkThumbnailFailure::SourceOpenFailed;
            self.failed.insert(key, (Instant::now(), reason));
            return Err(reason);
        }
        Ok(())
    }

    pub(in crate::app) fn request_shutdown(&mut self) -> bool {
        if self.shutdown_requested.swap(true, Ordering::AcqRel) {
            return self.join.is_none();
        }
        let started = Instant::now();
        let sent = self
            .command_tx
            .send(BookmarkThumbnailCommand::Shutdown)
            .is_ok();
        let had_thread = self.join.take().is_some();
        let wait_limit = if self.cleanup_pending.load(Ordering::Acquire) {
            Duration::from_millis(200)
        } else {
            Duration::from_millis(30)
        };
        let stopped = self.stopped_rx.recv_timeout(wait_limit).is_ok();
        if self.cleanup_pending.load(Ordering::Acquire) {
            // Cleanup did not finish before exit (or the DB was unreadable):
            // leave a marker so the next launch completes it off the UI thread.
            mark_thumbnail_prune_pending();
        }
        perf_trace::record_duration(
            "shutdown_request",
            started.elapsed(),
            &[
                PerfField::Str("component", "bookmark_thumbnails"),
                PerfField::Bool("command_sent", sent),
                PerfField::Bool("thread_detached", had_thread && !stopped),
                PerfField::Bool("thread_stopped", stopped),
            ],
        );
        stopped
    }
}

impl BookmarkThumbnailKey {
    fn new(book_id: &str, known_path: Option<&str>, page: usize, page_name: Option<&str>) -> Self {
        Self {
            book_id: book_id.to_owned(),
            known_path: normalized_key_part(known_path),
            page,
            page_name: normalized_key_part(page_name),
        }
    }

    fn texture_label(&self) -> String {
        format!("bookmark-thumb-{}", bookmark_thumbnail_identity_key(self))
    }
}

impl Drop for BookmarkThumbnails {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

fn bookmark_thumbnail_identity_key(key: &BookmarkThumbnailKey) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_thumbnail_identity(&mut hasher, key);
    hasher.finalize().to_hex().to_string()
}

pub(super) fn bookmark_thumbnail_cache_key(key: &BookmarkThumbnailKey) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(THUMBNAIL_DISK_CACHE_VERSION.as_bytes());
    hasher.update(&[0]);
    hash_thumbnail_identity(&mut hasher, key);
    hasher.finalize().to_hex().to_string()
}

/// Disk cache keys of the thumbnails the bookmark list can request for `entries`.
pub(super) fn bookmark_entry_cache_keys(
    entries: &[PageBookmarkEntry],
) -> impl Iterator<Item = String> + '_ {
    entries.iter().map(|entry| {
        bookmark_thumbnail_cache_key(&BookmarkThumbnailKey::new(
            &entry.book_id,
            entry.known_path.as_deref(),
            entry.bookmark.page,
            entry.bookmark.page_name.as_deref(),
        ))
    })
}

fn hash_thumbnail_identity(hasher: &mut blake3::Hasher, key: &BookmarkThumbnailKey) {
    hasher.update(key.book_id.as_bytes());
    hasher.update(&[0]);
    hasher.update(key.known_path.as_deref().unwrap_or_default().as_bytes());
    hasher.update(&[0]);
    hasher.update(&key.page.to_le_bytes());
    hasher.update(&[0]);
    hasher.update(key.page_name.as_deref().unwrap_or_default().as_bytes());
    hasher.update(&[0]);
}

fn normalized_key_part(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(in crate::app) fn thumbnail_tint_for_state(state: &BookmarkThumbnailState) -> Color32 {
    match state {
        BookmarkThumbnailState::Ready { .. } => Color32::WHITE,
        BookmarkThumbnailState::Loading => Color32::from_rgb(92, 98, 108),
        BookmarkThumbnailState::Failed => Color32::from_rgb(120, 86, 92),
    }
}

#[cfg(test)]
mod tests {
    use super::{bookmark_thumbnail_cache_key, BookmarkThumbnailKey};
    use crate::app::ui::bookmark_thumbnail_worker::thumbnail_source;

    #[test]
    fn thumbnail_key_tracks_book_path_and_page_name() {
        let base = sample_key();
        let other_page = BookmarkThumbnailKey {
            page: 2,
            ..base.clone()
        };
        let other_path = BookmarkThumbnailKey {
            known_path: Some("C:/other/book.cbz".to_owned()),
            ..base.clone()
        };
        let other_page_name = BookmarkThumbnailKey {
            page_name: Some("other/page.png".to_owned()),
            ..base.clone()
        };

        assert_ne!(base, other_page);
        assert_ne!(base, other_path);
        assert_ne!(base, other_page_name);
    }

    #[test]
    fn cache_key_uses_stable_bookmark_identity() {
        let key = sample_key();
        let base = bookmark_thumbnail_cache_key(&key);
        let same = bookmark_thumbnail_cache_key(&key);
        let other_page = bookmark_thumbnail_cache_key(&BookmarkThumbnailKey {
            page: 2,
            ..key.clone()
        });
        let other_name = bookmark_thumbnail_cache_key(&BookmarkThumbnailKey {
            page_name: Some("chapter/other.png".to_owned()),
            ..key.clone()
        });
        let other_path = bookmark_thumbnail_cache_key(&BookmarkThumbnailKey {
            known_path: Some("C:/other/book.cbz".to_owned()),
            ..key
        });

        assert_eq!(base, same);
        assert_ne!(base, other_page);
        assert_ne!(base, other_name);
        assert_ne!(base, other_path);
    }

    #[test]
    fn missing_global_path_has_no_request_source() {
        assert!(thumbnail_source(None, None).is_none());
    }

    fn sample_key() -> BookmarkThumbnailKey {
        BookmarkThumbnailKey {
            book_id: "book".to_owned(),
            known_path: Some("C:/books/book.cbz".to_owned()),
            page: 1,
            page_name: Some("chapter/page.png".to_owned()),
        }
    }

    fn unique_test_dir(label: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "suisuiview-thumb-cleanup-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_png_bytes() -> Vec<u8> {
        use image::ImageEncoder;
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    #[test]
    fn shutdown_after_bookmark_delete_removes_png_and_keeps_other_bookmarks() {
        use super::super::bookmark_thumbnail_cache::{
            lock_test_thumbnail_cache, store_cached_thumbnail, BookmarkThumbnailDiskEntry,
        };
        use super::BookmarkThumbnails;
        let _cache_guard = lock_test_thumbnail_cache();
        use crate::core::source::{BookSource, SourceError};
        use crate::core::state::StateStore;
        use crate::core::worker::DecodeOptions;
        use crossbeam_channel::{bounded, Sender};
        use egui::{Color32, ColorImage};
        use std::path::Path;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        struct SlowSource {
            entered: Sender<()>,
            stop: Arc<AtomicBool>,
        }
        impl BookSource for SlowSource {
            fn title(&self) -> &str {
                "slow"
            }
            fn source_path(&self) -> &Path {
                Path::new("synthetic-slow")
            }
            fn book_id(&self) -> &str {
                "slow-synthetic"
            }
            fn page_count(&self) -> usize {
                1
            }
            fn page_name(&self, _: usize) -> Option<&str> {
                Some("001.png")
            }
            fn read_page(&self, _: usize) -> Result<Vec<u8>, SourceError> {
                let _ = self.entered.send(());
                let deadline = Instant::now() + Duration::from_secs(5);
                while !self.stop.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(SourceError::Unsupported("cancelled".into()))
            }
        }

        let dir = unique_test_dir("shutdown-delete");
        let mut store = StateStore::open_in(&dir);
        let book_path = dir.join("book-a");
        let kept_book = "kept-book-shutdown";
        let removed_book = "removed-book-shutdown";
        store.ensure_book_record_shell(kept_book, "Kept", 2).unwrap();
        store
            .ensure_book_record_shell(removed_book, "Removed", 2)
            .unwrap();
        store
            .toggle_page_bookmark(kept_book, &book_path, 0, "kept", Some("k.png".into()))
            .unwrap();
        store
            .toggle_page_bookmark(removed_book, &book_path, 0, "rem", Some("r.png".into()))
            .unwrap();

        let kept_key = BookmarkThumbnailKey::new(
            kept_book,
            Some(book_path.to_str().unwrap()),
            0,
            Some("k.png"),
        );
        let removed_key = BookmarkThumbnailKey::new(
            removed_book,
            Some(book_path.to_str().unwrap()),
            0,
            Some("r.png"),
        );
        let kept_entry = BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(&kept_key));
        let removed_entry =
            BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(&removed_key));
        let red = ColorImage::new([1, 1], vec![Color32::RED]);
        store_cached_thumbnail(&kept_entry, &red, false).unwrap();
        store_cached_thumbnail(&removed_entry, &red, false).unwrap();

        let (tx, rx) = bounded(1);
        let mut worker = BookmarkThumbnails::new(egui::Context::default());
        worker.prewarm(
            Some(Arc::new(SlowSource {
                entered: tx,
                stop: worker.shutdown_requested.clone(),
            })),
            "slow-synthetic",
            None,
            0,
            None,
            DecodeOptions::default(),
        );
        rx.recv_timeout(Duration::from_secs(2)).unwrap();

        store
            .toggle_page_bookmark(removed_book, &book_path, 0, "rem", Some("r.png".into()))
            .unwrap();
        worker.forget_removed_bookmarks(store.fork_for_background());
        let stopped = worker.request_shutdown();

        assert!(stopped);
        assert!(
            !removed_entry.path_for_test().is_file(),
            "deleted bookmark's cached PNG must be removed before shutdown"
        );
        assert!(
            kept_entry.path_for_test().is_file(),
            "other valid bookmarks' cached PNGs must remain intact"
        );
        let _ = std::fs::remove_file(kept_entry.path_for_test());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn readding_bookmark_before_shutdown_preserves_cached_png() {
        use super::super::bookmark_thumbnail_cache::{
            lock_test_thumbnail_cache, store_cached_thumbnail, BookmarkThumbnailDiskEntry,
        };
        use super::BookmarkThumbnails;
        let _cache_guard = lock_test_thumbnail_cache();
        use crate::core::state::StateStore;
        use egui::{Color32, ColorImage};

        let dir = unique_test_dir("readd-before-shutdown");
        let mut store = StateStore::open_in(&dir);
        let book_path = dir.join("book-readd");
        let book = "readd-book";
        store.ensure_book_record_shell(book, "Readd", 1).unwrap();
        store
            .toggle_page_bookmark(book, &book_path, 0, "p1", Some("p1.png".into()))
            .unwrap();
        let key = BookmarkThumbnailKey::new(book, Some(book_path.to_str().unwrap()), 0, Some("p1.png"));
        let entry = BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(&key));
        store_cached_thumbnail(&entry, &ColorImage::new([1, 1], vec![Color32::GREEN]), false)
            .unwrap();

        let mut worker = BookmarkThumbnails::new(egui::Context::default());
        // Delete, then immediately re-add in the store before shutdown runs cleanup.
        store
            .toggle_page_bookmark(book, &book_path, 0, "p1", Some("p1.png".into()))
            .unwrap();
        store
            .toggle_page_bookmark(book, &book_path, 0, "p1", Some("p1.png".into()))
            .unwrap();
        worker.forget_removed_bookmarks(store.fork_for_background());
        assert!(worker.request_shutdown());
        assert!(entry.path_for_test().is_file());

        let _ = std::fs::remove_file(entry.path_for_test());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inflight_decode_does_not_resurrect_deleted_bookmark_png() {
        use super::super::bookmark_thumbnail_cache::{
            lock_test_thumbnail_cache, BookmarkThumbnailDiskEntry,
        };
        let _cache_guard = lock_test_thumbnail_cache();
        use super::BookmarkThumbnails;
        use crate::core::source::{BookSource, SourceError};
        use crate::core::state::StateStore;
        use crate::core::worker::DecodeOptions;
        use crossbeam_channel::{bounded, Receiver, Sender};
        use std::path::Path;
        use std::sync::Arc;
        use std::time::Duration;

        struct GatedSource {
            entered: Sender<()>,
            release: Receiver<()>,
            png: Vec<u8>,
        }
        impl BookSource for GatedSource {
            fn title(&self) -> &str {
                "gated"
            }
            fn source_path(&self) -> &Path {
                Path::new("synthetic-gated")
            }
            fn book_id(&self) -> &str {
                "gated-book"
            }
            fn page_count(&self) -> usize {
                1
            }
            fn page_name(&self, _: usize) -> Option<&str> {
                Some("001.png")
            }
            fn read_page(&self, _: usize) -> Result<Vec<u8>, SourceError> {
                let _ = self.entered.send(());
                let _ = self.release.recv_timeout(Duration::from_secs(2));
                Ok(self.png.clone())
            }
        }

        let dir = unique_test_dir("inflight-resurrect");
        let mut store = StateStore::open_in(&dir);
        let book_path = dir.join("book-gated");
        let book = "gated-book";
        store.ensure_book_record_shell(book, "Gated", 1).unwrap();
        store
            .toggle_page_bookmark(book, &book_path, 0, "p1", Some("001.png".into()))
            .unwrap();
        let key = BookmarkThumbnailKey::new(
            book,
            Some(book_path.to_str().unwrap()),
            0,
            Some("001.png"),
        );
        let entry = BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(&key));
        let _ = std::fs::remove_file(entry.path_for_test());

        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let mut worker = BookmarkThumbnails::new(egui::Context::default());
        worker.prewarm(
            Some(Arc::new(GatedSource {
                entered: entered_tx,
                release: release_rx,
                png: sample_png_bytes(),
            })),
            book,
            Some(book_path.to_str().unwrap()),
            0,
            Some("001.png"),
            DecodeOptions::default(),
        );
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        // Delete the bookmark while its own thumbnail decode is still running.
        store
            .toggle_page_bookmark(book, &book_path, 0, "p1", Some("001.png".into()))
            .unwrap();
        worker.forget_removed_bookmark_key(
            store.fork_for_background(),
            book,
            Some(book_path.to_str().unwrap()),
            0,
            Some("001.png"),
        );
        release_tx.send(()).unwrap();
        assert!(worker.request_shutdown());
        assert!(
            !entry.path_for_test().is_file(),
            "in-flight decode must not resurrect a deleted bookmark's PNG"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_cleanup_recovery_runs_in_order_with_thumbnail_writes() {
        use super::super::bookmark_thumbnail_cache::{
            has_pending_thumbnail_prune, lock_test_thumbnail_cache, mark_thumbnail_prune_pending,
            store_cached_thumbnail, BookmarkThumbnailDiskEntry,
        };
        use super::BookmarkThumbnails;
        let _cache_guard = lock_test_thumbnail_cache();
        use crate::core::source::{BookSource, SourceError};
        use crate::core::state::StateStore;
        use crate::core::worker::DecodeOptions;
        use crossbeam_channel::{bounded, Receiver, Sender};
        use egui::{Color32, ColorImage};
        use std::path::Path;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        // Holds the worker busy; fails instead of decoding, so writes nothing.
        struct GatedSource {
            entered: Sender<()>,
            release: Receiver<()>,
        }
        impl BookSource for GatedSource {
            fn title(&self) -> &str {
                "gated"
            }
            fn source_path(&self) -> &Path {
                Path::new("synthetic-recover-gate")
            }
            fn book_id(&self) -> &str {
                "recover-gate"
            }
            fn page_count(&self) -> usize {
                1
            }
            fn page_name(&self, _: usize) -> Option<&str> {
                Some("001.png")
            }
            fn read_page(&self, _: usize) -> Result<Vec<u8>, SourceError> {
                let _ = self.entered.send(());
                let _ = self.release.recv_timeout(Duration::from_secs(2));
                Err(SourceError::Unsupported("gate".into()))
            }
        }
        struct PngBook(Vec<u8>);
        impl BookSource for PngBook {
            fn title(&self) -> &str {
                "png"
            }
            fn source_path(&self) -> &Path {
                Path::new("synthetic-recover-book")
            }
            fn book_id(&self) -> &str {
                "recover-book"
            }
            fn page_count(&self) -> usize {
                2
            }
            fn page_name(&self, index: usize) -> Option<&str> {
                ["001.png", "002.png"].get(index).copied()
            }
            fn read_page(&self, _: usize) -> Result<Vec<u8>, SourceError> {
                Ok(self.0.clone())
            }
        }

        let dir = unique_test_dir("recover-in-order");
        let mut store = StateStore::open_in(&dir);
        let book_path = dir.join("book-recover");
        let book_text = book_path.to_str().unwrap();
        let book = "recover-book";
        store.ensure_book_record_shell(book, "Recover", 2).unwrap();
        // Left over by a cleanup the previous run did not finish.
        let orphan_key = BookmarkThumbnailKey::new("recover-orphan", Some(book_text), 0, None);
        let orphan = BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(&orphan_key));
        store_cached_thumbnail(&orphan, &ColorImage::new([1, 1], vec![Color32::RED]), false)
            .unwrap();
        mark_thumbnail_prune_pending();

        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let mut worker = BookmarkThumbnails::new(egui::Context::default());
        worker.prewarm(
            Some(Arc::new(GatedSource {
                entered: entered_tx,
                release: release_rx,
            })),
            "recover-gate",
            None,
            0,
            None,
            DecodeOptions::default(),
        );
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.recover_pending_cleanup(store.fork_for_background());
        // A bookmark added after the recovery was asked for, whose thumbnail
        // the worker writes after the recovery runs.
        store
            .toggle_page_bookmark(book, &book_path, 1, "new", Some("002.png".into()))
            .unwrap();
        worker.prewarm(
            Some(Arc::new(PngBook(sample_png_bytes()))),
            book,
            Some(book_text),
            1,
            Some("002.png"),
            DecodeOptions::default(),
        );
        let added_key = BookmarkThumbnailKey::new(book, Some(book_text), 1, Some("002.png"));
        let added = BookmarkThumbnailDiskEntry::new(bookmark_thumbnail_cache_key(&added_key));

        std::thread::sleep(Duration::from_millis(50));
        assert!(
            orphan.path_for_test().is_file(),
            "the recovery waits behind the worker's thumbnail work instead of racing it"
        );
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline
            && (orphan.path_for_test().is_file() || !added.path_for_test().is_file())
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!orphan.path_for_test().is_file(), "the orphan is removed");
        assert!(
            added.path_for_test().is_file(),
            "the new bookmark's thumbnail survives"
        );
        assert!(!has_pending_thumbnail_prune());
        assert!(worker.request_shutdown());
        let _ = std::fs::remove_file(added.path_for_test());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn evicting_a_source_releases_its_queued_requests() {
        use super::BookmarkThumbnails;
        use crate::core::source::{BookSource, SourceError};
        use crate::core::worker::DecodeOptions;
        use crossbeam_channel::{bounded, Receiver, Sender};
        use std::path::Path;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        // Holds the worker busy so the requests below stay queued. It fails
        // instead of decoding, so nothing is written to the disk cache.
        struct GatedSource {
            entered: Sender<()>,
            release: Receiver<()>,
        }
        impl BookSource for GatedSource {
            fn title(&self) -> &str {
                "gated"
            }
            fn source_path(&self) -> &Path {
                Path::new("synthetic-evict-gate")
            }
            fn book_id(&self) -> &str {
                "evict-gate"
            }
            fn page_count(&self) -> usize {
                1
            }
            fn page_name(&self, _: usize) -> Option<&str> {
                Some("001.png")
            }
            fn read_page(&self, _: usize) -> Result<Vec<u8>, SourceError> {
                let _ = self.entered.send(());
                let _ = self.release.recv_timeout(Duration::from_secs(2));
                Err(SourceError::Unsupported("gate".into()))
            }
        }

        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let ctx = egui::Context::default();
        let mut thumbnails = BookmarkThumbnails::new(ctx.clone());
        thumbnails.prewarm(
            Some(Arc::new(GatedSource {
                entered: entered_tx,
                release: release_rx,
            })),
            "evict-gate",
            None,
            0,
            None,
            DecodeOptions::default(),
        );
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        // Never opened: the requests are evicted before the worker gets to them.
        let book = std::env::temp_dir().join("suisuiview-evict-queued-synthetic.cbz");
        let book_text = book.to_string_lossy().into_owned();
        for page in 0..3 {
            let name = format!("{page:03}.png");
            let state = thumbnails.thumbnail(
                None,
                "evict-book",
                Some(&book_text),
                page,
                Some(&name),
                DecodeOptions::default(),
            );
            assert!(matches!(state, super::BookmarkThumbnailState::Loading));
        }
        assert_eq!(thumbnails.inflight.len(), 4);

        let evicted = thumbnails.begin_evict_source(&book).unwrap();
        release_tx.send(()).unwrap();
        evicted.recv_timeout(Duration::from_secs(2)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !thumbnails.inflight.is_empty() && Instant::now() < deadline {
            thumbnails.drain(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            thumbnails.inflight.is_empty(),
            "evicted requests must not stay loading forever: {:?}",
            thumbnails.inflight
        );
        // Only the gate failed; the evicted rows may be asked for again.
        assert_eq!(thumbnails.failed.len(), 1);
        assert!(thumbnails.request_shutdown());
    }

    #[test]
    fn pending_cleanup_marker_recovers_orphans_and_db_error_keeps_cache() {
        use super::super::bookmark_thumbnail_cache::{
            has_pending_thumbnail_prune_in, mark_thumbnail_prune_pending_in,
            store_cached_thumbnail, BookmarkThumbnailDiskEntry,
        };
        use super::super::bookmark_thumbnail_worker::recover_pending_cleanup_in;
        use crate::core::state::StateStore;
        use egui::{Color32, ColorImage};

        let dir = unique_test_dir("next-run-recover");
        let cache_dir = dir.join("cache");
        let mut store = StateStore::open_in(&dir.join("data"));
        let book_path = dir.join("book-rec");
        let kept_book = "rec-kept";
        let orphan_book = "rec-orphan";
        store.ensure_book_record_shell(kept_book, "Kept", 1).unwrap();
        store
            .toggle_page_bookmark(kept_book, &book_path, 0, "k", Some("k.png".into()))
            .unwrap();

        let kept_key = BookmarkThumbnailKey::new(
            kept_book,
            Some(book_path.to_str().unwrap()),
            0,
            Some("k.png"),
        );
        let orphan_key = BookmarkThumbnailKey::new(
            orphan_book,
            Some(book_path.to_str().unwrap()),
            0,
            Some("o.png"),
        );
        let kept_entry =
            BookmarkThumbnailDiskEntry::in_dir(&cache_dir, bookmark_thumbnail_cache_key(&kept_key));
        let orphan_entry = BookmarkThumbnailDiskEntry::in_dir(
            &cache_dir,
            bookmark_thumbnail_cache_key(&orphan_key),
        );
        let img = ColorImage::new([1, 1], vec![Color32::BLUE]);
        store_cached_thumbnail(&kept_entry, &img, false).unwrap();
        store_cached_thumbnail(&orphan_entry, &img, false).unwrap();

        // Without marker, recovery is a no-op.
        assert!(!recover_pending_cleanup_in(&cache_dir, &store));
        assert!(orphan_entry.path_for_test().is_file());

        // With marker and an unreadable DB (a directory where the DB file should
        // be so SQLite cannot open it), nothing is deleted and the marker stays.
        mark_thumbnail_prune_pending_in(&cache_dir);
        let broken_dir = dir.join("broken-data");
        std::fs::create_dir_all(broken_dir.join("suisuiview.db")).unwrap();
        let broken_store = StateStore::open_in(&broken_dir);
        assert!(broken_store.try_all_page_bookmarks().is_err());
        assert!(!recover_pending_cleanup_in(&cache_dir, &broken_store));
        assert!(kept_entry.path_for_test().is_file());
        assert!(orphan_entry.path_for_test().is_file());
        assert!(has_pending_thumbnail_prune_in(&cache_dir));

        // With a healthy DB, recovery deletes only the orphan and clears the marker.
        assert!(recover_pending_cleanup_in(&cache_dir, &store));
        assert!(kept_entry.path_for_test().is_file());
        assert!(!orphan_entry.path_for_test().is_file());
        assert!(!has_pending_thumbnail_prune_in(&cache_dir));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
