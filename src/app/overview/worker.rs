//! The overview's decode thread. It owns its own queue, so thumbnails never
//! wait behind page decodes and page turns never wait behind thumbnails, and
//! it reads archives through an independent reader when the open source
//! serializes its reads.

use super::cover::decode_cover;
use super::ThumbKey;
use crate::app::sibling_books::sibling_book_list;
use crate::core::source::{open_source_from_path_for_preview, SharedSource};
use crate::core::state::CpuScaleFilter;
use crate::core::worker::{
    color_image_within_texture_limit, prepare_image_with_options, DecodeOptions, PreparedPage,
    PREVIEW_TARGET_LONG_EDGE,
};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender, TryRecvError};
use egui::ColorImage;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

/// Long edge of a decoded thumbnail in pixels: sharp for a ~150-point cell at
/// 200% scaling, about 0.3 MB per page.
pub(super) const THUMB_LONG_EDGE: usize = 320;

/// How many recently delivered thumbnails the worker remembers, so a
/// want-list resent before their results arrived does not decode them again.
/// Far smaller than what the UI cache holds, so a thumbnail the cache evicted
/// long ago is decoded again when it is asked for.
const RECENTLY_DELIVERED: usize = 32;

/// What one grid cell shows.
pub(super) enum ThumbSource {
    /// Page `index` of the open book, read from this snapshot of it.
    Page { source: SharedSource, index: usize },
    /// A page the viewer has decoded already; it only has to shrink.
    Prepared(Arc<PreparedPage>),
    /// The cover of a book beside the open one.
    Book { path: PathBuf },
}

pub(super) struct ThumbRequest {
    pub(super) key: ThumbKey,
    pub(super) source: ThumbSource,
}

pub(super) enum OverviewCommand {
    /// Replaces the queue: the cells the grid shows now, in order. Requests
    /// for cells scrolled away are dropped instead of decoded.
    Want {
        token: u64,
        decode: DecodeOptions,
        requests: Vec<ThumbRequest>,
    },
    /// Lists the books in the folder of `current`.
    ListBooks { token: u64, current: PathBuf },
    /// The overview closed: forget queued work and open files.
    Release,
    /// Release queued work and open archive handles, then signal completion.
    ReleaseSync(Sender<()>),
}

pub(super) enum OverviewEvent {
    Thumb {
        token: u64,
        key: ThumbKey,
        image: Option<ColorImage>,
    },
    Books {
        token: u64,
        books: Option<(Vec<PathBuf>, Option<usize>)>,
    },
}

/// App-lifetime handle to the decode thread. Dropping it disconnects the
/// command channel; the thread finishes its current decode and exits. The UI
/// never joins it.
pub(in crate::app) struct OverviewWorker {
    commands: Sender<OverviewCommand>,
    pub(super) events: Receiver<OverviewEvent>,
}

impl OverviewWorker {
    pub(super) fn start(ctx: egui::Context) -> Option<Self> {
        let (commands, command_rx) = unbounded();
        let (event_tx, events) = unbounded();
        thread::Builder::new()
            .name("suisuiview-overview".to_owned())
            .spawn(move || run(command_rx, event_tx, ctx))
            .ok()?;
        Some(Self { commands, events })
    }

    pub(super) fn send(&self, command: OverviewCommand) {
        let _ = self.commands.send(command);
    }

    /// Asks the thread to drop queued work and open archive handles; the
    /// returned receiver confirms it did. Does not wait.
    pub(in crate::app) fn begin_release(&self) -> Option<Receiver<()>> {
        let (done_tx, done_rx) = bounded(1);
        self.commands
            .send(OverviewCommand::ReleaseSync(done_tx))
            .ok()
            .map(|()| done_rx)
    }
}

struct Queue {
    token: u64,
    decode: DecodeOptions,
    requests: VecDeque<ThumbRequest>,
}

fn run(commands: Receiver<OverviewCommand>, events: Sender<OverviewEvent>, ctx: egui::Context) {
    let mut queue = Queue {
        token: 0,
        decode: DecodeOptions::default(),
        requests: VecDeque::new(),
    };
    let mut listing: Option<(u64, PathBuf)> = None;
    let mut delivered: VecDeque<ThumbKey> = VecDeque::with_capacity(RECENTLY_DELIVERED);
    let mut reader = IndependentReader::default();
    loop {
        let idle = queue.requests.is_empty() && listing.is_none();
        let first = if idle {
            match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => return,
            }
        } else {
            None
        };
        // Only the newest want-list matters; drain everything queued.
        let mut next = first;
        loop {
            let command = match next.take() {
                Some(command) => command,
                None => match commands.try_recv() {
                    Ok(command) => command,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                },
            };
            match command {
                OverviewCommand::Want {
                    token,
                    decode,
                    requests,
                } => {
                    if token != queue.token {
                        delivered.clear();
                    }
                    queue = Queue {
                        token,
                        decode,
                        requests: requests.into(),
                    };
                }
                OverviewCommand::ListBooks { token, current } => listing = Some((token, current)),
                OverviewCommand::Release => {
                    // Drop the queue and the archive handle, so the book can
                    // be deleted, moved or renamed while the overview is shut.
                    queue.requests.clear();
                    delivered.clear();
                    listing = None;
                    reader = IndependentReader::default();
                }
                OverviewCommand::ReleaseSync(done) => {
                    queue.requests.clear();
                    delivered.clear();
                    listing = None;
                    reader = IndependentReader::default();
                    let _ = done.send(());
                }
            }
        }
        if let Some((token, current)) = listing.take() {
            let books = sibling_book_list(&current)
                .map(|(books, current)| (books.as_ref().clone(), current));
            if events.send(OverviewEvent::Books { token, books }).is_err() {
                return;
            }
            ctx.request_repaint();
            continue;
        }
        let Some(request) = queue.requests.pop_front() else {
            continue;
        };
        if delivered.contains(&request.key) {
            continue;
        }
        let image = catch_unwind(AssertUnwindSafe(|| {
            load_thumbnail(&mut reader, request.source, queue.decode)
        }))
        .unwrap_or_else(|_| {
            // One malformed file must not end the thread. Its reader may be
            // left locked, which would fail every later page of the book.
            reader = IndependentReader::default();
            None
        });
        if delivered.len() == RECENTLY_DELIVERED {
            delivered.pop_front();
        }
        delivered.push_back(request.key.clone());
        let event = OverviewEvent::Thumb {
            token: queue.token,
            key: request.key,
            image,
        };
        if events.send(event).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

/// A second reader for a book whose source serializes reads (ZIP), so the
/// overview never holds the lock the page worker reads through.
#[derive(Default)]
struct IndependentReader {
    book: Option<(String, u64)>,
    source: Option<SharedSource>,
}

impl IndependentReader {
    fn for_source(&mut self, source: &SharedSource) -> SharedSource {
        if source.supports_concurrent_page_reads() {
            return source.clone();
        }
        let book = (source.book_id().to_owned(), source.source_cache_id());
        if self.book.as_ref() != Some(&book) {
            self.book = Some(book);
            // Like the strip prescan, accept the reopened reader only when it
            // is the same book with the same pages.
            self.source = source
                .reopen_for_independent_reads()
                .ok()
                .flatten()
                .filter(|reopened| {
                    reopened.book_id() == source.book_id()
                        && reopened.page_count() == source.page_count()
                });
        }
        self.source.clone().unwrap_or_else(|| source.clone())
    }
}

fn load_thumbnail(
    reader: &mut IndependentReader,
    source: ThumbSource,
    decode: DecodeOptions,
) -> Option<ColorImage> {
    let _stall_scope = crate::core::stall_trace::scope(crate::core::stall_trace::Stage::Thumbnail);
    let bytes = match source {
        ThumbSource::Page { source, index } => reader.for_source(&source).read_page(index).ok()?,
        ThumbSource::Prepared(page) => return Some(shrink(&page)),
        ThumbSource::Book { path } => {
            // A preview open: plugin books are not taken for the book being read.
            let (book, forced_page) = open_source_from_path_for_preview(&path).ok()?;
            let page = forced_page.unwrap_or(0);
            if page >= book.page_count() {
                return None;
            }
            let bytes = book.read_page(page).ok()?;
            return decode_cover(&bytes, THUMB_LONG_EDGE, decode).ok();
        }
    };
    let page = prepare_image_with_options(&bytes, PREVIEW_TARGET_LONG_EDGE, decode).ok()?;
    Some(shrink(&page))
}

fn shrink(page: &PreparedPage) -> ColorImage {
    color_image_within_texture_limit(
        &page.pixels,
        page.image_size(),
        THUMB_LONG_EDGE,
        CpuScaleFilter::Hamming,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::source::{BookSource, PageId, SourceError};
    use std::path::Path;
    use std::time::Duration;

    /// Page 0 panics while it is read; the others are small pictures.
    struct BrokenFirstPage;

    impl BookSource for BrokenFirstPage {
        fn title(&self) -> &str {
            "broken"
        }
        fn source_path(&self) -> &Path {
            Path::new("broken")
        }
        fn book_id(&self) -> &str {
            "broken"
        }
        fn page_count(&self) -> usize {
            2
        }
        fn page_name(&self, _: usize) -> Option<&str> {
            Some("page.png")
        }
        fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
            assert_ne!(index, 0, "synthetic reader panic");
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::RgbImage::new(4, 4)
                .write_to(&mut bytes, image::ImageFormat::Png)
                .unwrap();
            Ok(bytes.into_inner())
        }
    }

    #[test]
    fn a_page_that_panics_leaves_the_other_thumbnails_loading() {
        let worker = OverviewWorker::start(egui::Context::default()).unwrap();
        let source: SharedSource = Arc::new(BrokenFirstPage);
        worker.send(OverviewCommand::Want {
            token: 1,
            decode: DecodeOptions::default(),
            requests: (0..2)
                .map(|index| ThumbRequest {
                    key: ThumbKey::Page(PageId(index as u32)),
                    source: ThumbSource::Page {
                        source: source.clone(),
                        index,
                    },
                })
                .collect(),
        });
        for has_image in [false, true] {
            let event = worker.events.recv_timeout(Duration::from_secs(10)).unwrap();
            let OverviewEvent::Thumb { image, .. } = event else {
                panic!("only thumbnails were asked for");
            };
            assert_eq!(image.is_some(), has_image);
        }
    }
}
