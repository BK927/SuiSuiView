//! One streaming decoder per 7z book.
//!
//! A solid block decodes front to back, so reaching page N costs every byte
//! before it. Reopening the block for each page would make reading a book
//! quadratic. Instead a background thread runs the block decoder and parks
//! inside it between requests, so the next page continues where the last one
//! stopped. Pages the decoder passes near the page being read are kept in a
//! bounded cache; a request behind the decoder restarts its block.
//!
//! Readers block on a condition variable, so `read_page` stays synchronous
//! for the worker. Dropping the source stops the thread at its next chunk;
//! nothing joins it.

use super::{archive_error, compression_for_coder, SevenZPage};
use crate::source::{PageReadCompression, SourceError};
use sevenz_rust2::{Archive, ArchiveEntry, BlockDecoder, Password};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

/// Page bytes kept around the page being read. A page someone waits for is
/// always kept, even past the budget.
const CACHE_BUDGET_BYTES: usize = 32 * 1024 * 1024;
/// Pages behind the latest request (in page order) worth keeping.
const WINDOW_BEHIND_PAGES: usize = 2;
/// Pages ahead of the latest request worth keeping when the decoder passes
/// them, which covers archives stored in a different order than pages sort.
const WINDOW_AHEAD_PAGES: usize = 32;
/// Pages the decoder reads past the latest request while nobody waits, so
/// the next request overlaps the previous page's decode.
const READ_AHEAD_PAGES: usize = 4;
/// Granularity of stop checks while one entry decodes.
const READ_CHUNK_BYTES: u64 = 1024 * 1024;

pub(super) struct PageStream {
    shared: Arc<Shared>,
}

struct Shared {
    archive: Archive,
    pages: Arc<Vec<SevenZPage>>,
    /// Page index of each archive entry that is a page.
    page_of_file: Vec<Option<usize>>,
    /// Kept open like the ZIP reader; each decoder thread gets a clone.
    file: File,
    page_limit: u64,
    state: Mutex<State>,
    changed: Condvar,
    stop: AtomicBool,
    /// How many times a block started decoding from its beginning.
    block_starts: AtomicUsize,
}

#[derive(Default)]
struct State {
    cache: HashMap<usize, Arc<Vec<u8>>>,
    cache_bytes: usize,
    waiting: BTreeMap<usize, Waiters>,
    /// Latest failure per page, stamped so a reader only reports failures
    /// recorded after it started waiting.
    failures: HashMap<usize, (u64, String)>,
    failure_seq: u64,
    /// The latest requested page.
    focus: usize,
    decoder: DecoderThread,
}

#[derive(Default, Clone, Copy)]
struct Waiters {
    count: usize,
    /// `failure_seq` when the newest waiter arrived.
    newest_start: u64,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum DecoderThread {
    #[default]
    NotStarted,
    Running,
    Exited,
}

enum Decision {
    Continue,
    Abort,
    Wait,
}

impl PageStream {
    pub(super) fn new(
        file: File,
        archive: Archive,
        pages: Arc<Vec<SevenZPage>>,
        page_limit: u64,
    ) -> Self {
        let mut page_of_file = vec![None; archive.files.len()];
        for (index, page) in pages.iter().enumerate() {
            if let Some(slot) = page_of_file.get_mut(page.file_index) {
                *slot = Some(index);
            }
        }
        Self {
            shared: Arc::new(Shared {
                archive,
                pages,
                page_of_file,
                file,
                page_limit,
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
                stop: AtomicBool::new(false),
                block_starts: AtomicUsize::new(0),
            }),
        }
    }

    pub(super) fn compression(&self, page: &SevenZPage) -> PageReadCompression {
        let Some(block) = page
            .block
            .and_then(|block| self.shared.archive.blocks.get(block))
        else {
            return PageReadCompression::None;
        };
        block
            .coders
            .iter()
            .map(|coder| compression_for_coder(coder.encoder_method_id()))
            .find(|compression| *compression != PageReadCompression::Other)
            .unwrap_or(PageReadCompression::Other)
    }

    /// The bytes of `page`, decoded on the stream's thread.
    pub(super) fn read(&self, page: usize) -> Result<Vec<u8>, SourceError> {
        let shared = &self.shared;
        let mut state = shared.lock();
        state.focus = page;
        let started = state.failure_seq;
        let mut registered = false;
        let result = loop {
            if let Some(bytes) = state.cache.get(&page) {
                break Ok(bytes.as_ref().clone());
            }
            if let Some((seq, message)) = state.failures.get(&page) {
                if *seq > started {
                    break Err(SourceError::Unsupported(message.clone()));
                }
            }
            if state.decoder != DecoderThread::Running {
                if let Err(error) = self.spawn_decoder(&mut state) {
                    break Err(error);
                }
            }
            if !registered {
                let waiters = state.waiting.entry(page).or_default();
                waiters.count += 1;
                waiters.newest_start = started;
                registered = true;
                shared.changed.notify_all();
            }
            state = shared.wait(state);
        };
        if registered {
            if let Some(waiters) = state.waiting.get_mut(&page) {
                waiters.count -= 1;
                if waiters.count == 0 {
                    state.waiting.remove(&page);
                }
            }
        }
        // A page larger than the budget was kept only for its readers.
        shared.trim_to_budget(&mut state);
        drop(state);
        // The focus moved: a parked decoder may read ahead now.
        shared.changed.notify_all();
        result
    }

    fn spawn_decoder(&self, state: &mut State) -> Result<(), SourceError> {
        let file = self.shared.file.try_clone()?;
        let shared = self.shared.clone();
        thread::Builder::new()
            .name("suisuiview-7z-pages".to_owned())
            .spawn(move || run_decoder(shared, file))?;
        state.decoder = DecoderThread::Running;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn block_starts(&self) -> usize {
        self.shared.block_starts.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn cached_bytes(&self) -> usize {
        self.shared.lock().cache_bytes
    }

    #[cfg(test)]
    pub(super) fn shared_weak(&self) -> std::sync::Weak<impl Sized> {
        Arc::downgrade(&self.shared)
    }
}

impl Drop for PageStream {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let _state = self.shared.lock();
        self.shared.changed.notify_all();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Requested pages that still need decoding.
    fn pending<'a>(&self, state: &'a State) -> impl Iterator<Item = usize> + 'a {
        state.waiting.iter().filter_map(|(&page, waiters)| {
            let fresh_failure = state
                .failures
                .get(&page)
                .is_some_and(|(seq, _)| *seq > waiters.newest_start);
            (!state.cache.contains_key(&page) && !fresh_failure).then_some(page)
        })
    }

    fn in_window(page: usize, focus: usize) -> bool {
        page + WINDOW_BEHIND_PAGES >= focus && page <= focus + WINDOW_AHEAD_PAGES
    }

    /// Eviction order: pages behind the focus go first.
    fn distance(page: usize, focus: usize) -> usize {
        if page < focus {
            (focus - page).saturating_mul(4)
        } else {
            page - focus
        }
    }

    /// Evicts pages farther from the focus than `page` until `size` more
    /// bytes fit. Pages someone waits for stay.
    fn make_room(&self, state: &mut State, page: usize, size: usize, force: bool) -> bool {
        let focus = state.focus;
        let own_distance = Self::distance(page, focus);
        while state.cache_bytes + size > CACHE_BUDGET_BYTES {
            let victim = state
                .cache
                .keys()
                .copied()
                .filter(|&cached| cached != page && !state.waiting.contains_key(&cached))
                .filter(|&cached| force || Self::distance(cached, focus) > own_distance)
                .max_by_key(|&cached| Self::distance(cached, focus));
            let Some(victim) = victim else {
                return force;
            };
            if let Some(bytes) = state.cache.remove(&victim) {
                state.cache_bytes -= bytes.len();
            }
        }
        true
    }

    fn trim_to_budget(&self, state: &mut State) {
        let focus = state.focus;
        while state.cache_bytes > CACHE_BUDGET_BYTES {
            let victim = state
                .cache
                .keys()
                .copied()
                .filter(|cached| !state.waiting.contains_key(cached))
                .max_by_key(|&cached| Self::distance(cached, focus));
            let Some(victim) = victim else {
                return;
            };
            if let Some(bytes) = state.cache.remove(&victim) {
                state.cache_bytes -= bytes.len();
            }
        }
    }

    fn should_keep(&self, state: &mut State, page: usize) -> bool {
        if state.cache.contains_key(&page) {
            return false;
        }
        if state.waiting.contains_key(&page) {
            return true;
        }
        let info = &self.pages[page];
        if info.encrypted || info.size > self.page_limit || !Self::in_window(page, state.focus) {
            return false;
        }
        self.make_room(state, page, info.size as usize, false)
    }

    fn insert(&self, page: usize, bytes: Vec<u8>) {
        let mut state = self.lock();
        if state.cache.contains_key(&page) {
            return;
        }
        let forced = state.waiting.contains_key(&page);
        if self.make_room(&mut state, page, bytes.len(), forced) {
            state.cache_bytes += bytes.len();
            state.cache.insert(page, Arc::new(bytes));
        }
        drop(state);
        self.changed.notify_all();
    }

    fn fail_pending(&self, state: &mut State, message: &str, matches: impl Fn(usize) -> bool) {
        let failed: Vec<usize> = self.pending(state).filter(|&page| matches(page)).collect();
        if failed.is_empty() {
            return;
        }
        state.failure_seq += 1;
        let seq = state.failure_seq;
        for page in failed {
            state.failures.insert(page, (seq, message.to_owned()));
        }
    }

    /// What the decoder parked after entry `file_index` of `block` does next.
    fn decision(&self, state: &State, block: usize, file_index: usize) -> Decision {
        let later_in_block = |page: usize| {
            let info = &self.pages[page];
            info.block == Some(block) && info.file_index > file_index
        };
        let mut pending = self.pending(state).peekable();
        if pending.peek().is_some() {
            return if pending.any(later_in_block) {
                Decision::Continue
            } else {
                Decision::Abort
            };
        }
        if state.cache_bytes >= CACHE_BUDGET_BYTES {
            return Decision::Wait;
        }
        let focus = state.focus;
        let read_ahead = (focus + 1..=focus + READ_AHEAD_PAGES)
            .filter(|&page| page < self.pages.len())
            .any(|page| {
                let info = &self.pages[page];
                later_in_block(page)
                    && !info.encrypted
                    && info.size <= self.page_limit
                    && !state.cache.contains_key(&page)
                    && !state.failures.contains_key(&page)
            });
        if read_ahead {
            Decision::Continue
        } else {
            Decision::Wait
        }
    }
}

fn stopped_error() -> sevenz_rust2::Error {
    sevenz_rust2::Error::Other("7Z page reader stopped".into())
}

fn run_decoder(shared: Arc<Shared>, mut file: File) {
    let outcome = catch_unwind(AssertUnwindSafe(|| decode_requests(&shared, &mut file)));
    let mut state = shared.lock();
    state.decoder = DecoderThread::Exited;
    if outcome.is_err() {
        shared.fail_pending(&mut state, "7Z page reader stopped unexpectedly", |_| true);
    }
    drop(state);
    shared.changed.notify_all();
}

fn decode_requests(shared: &Shared, file: &mut File) {
    let password = Password::empty();
    while let Some(target) = next_target(shared) {
        let Some(block) = shared.pages[target].block else {
            // An entry without data belongs to no block.
            shared.insert(target, Vec::new());
            continue;
        };
        shared.block_starts.fetch_add(1, Ordering::Relaxed);
        let mut cursor = BlockCursor {
            shared,
            block,
            next_file: shared
                .archive
                .stream_map
                .block_first_file_index
                .get(block)
                .copied()
                .unwrap_or(0),
            target_seen: false,
            target_file: shared.pages[target].file_index,
        };
        let result = BlockDecoder::new(1, block, &shared.archive, &password, file)
            .for_each_entries(&mut |entry, reader| cursor.on_entry(entry, reader));
        if shared.stopped() {
            return;
        }
        let mut state = shared.lock();
        match result {
            Err(error) => {
                let message = archive_error(error).to_string();
                shared.fail_pending(&mut state, &message, |page| {
                    shared.pages[page].block == Some(block)
                });
            }
            // The block ended without reaching the target: the archive's
            // block map disagrees with its entries.
            Ok(true) if !cursor.target_seen => {
                shared.fail_pending(&mut state, "7Z entry is missing from its block", |page| {
                    page == target
                });
            }
            Ok(_) => {}
        }
        drop(state);
        shared.changed.notify_all();
    }
}

/// The requested page nearest to the latest request, or None once stopped.
fn next_target(shared: &Shared) -> Option<usize> {
    let mut state = shared.lock();
    loop {
        if shared.stopped() {
            return None;
        }
        let focus = state.focus;
        if let Some(page) = shared
            .pending(&state)
            .min_by_key(|&page| page.abs_diff(focus))
        {
            return Some(page);
        }
        state = shared.wait(state);
    }
}

struct BlockCursor<'a> {
    shared: &'a Shared,
    block: usize,
    next_file: usize,
    target_file: usize,
    target_seen: bool,
}

impl BlockCursor<'_> {
    fn on_entry(
        &mut self,
        entry: &ArchiveEntry,
        reader: &mut dyn Read,
    ) -> Result<bool, sevenz_rust2::Error> {
        let shared = self.shared;
        if shared.stopped() {
            return Err(stopped_error());
        }
        let files = &shared.archive.files;
        let file_index = if files
            .get(self.next_file)
            .is_some_and(|candidate| std::ptr::eq(candidate, entry))
        {
            self.next_file
        } else {
            files
                .iter()
                .position(|candidate| std::ptr::eq(candidate, entry))
                .ok_or_else(|| sevenz_rust2::Error::Other("7Z entry outside its archive".into()))?
        };
        self.next_file = file_index + 1;
        self.target_seen |= file_index == self.target_file;

        if let Some(page) = shared.page_of_file.get(file_index).copied().flatten() {
            let keep = shared.should_keep(&mut shared.lock(), page);
            if keep {
                let bytes = read_entry(shared, reader)?;
                shared.insert(page, bytes);
            }
        }

        let mut state = shared.lock();
        loop {
            if shared.stopped() {
                return Err(stopped_error());
            }
            match shared.decision(&state, self.block, file_index) {
                Decision::Continue => return Ok(true),
                Decision::Abort => return Ok(false),
                Decision::Wait => state = shared.wait(state),
            }
        }
    }
}

/// Reads one entry in chunks so a stop request ends a long decode early.
fn read_entry(shared: &Shared, reader: &mut dyn Read) -> Result<Vec<u8>, sevenz_rust2::Error> {
    let mut bytes = Vec::new();
    loop {
        if shared.stopped() {
            return Err(stopped_error());
        }
        let before = bytes.len();
        reader
            .take(READ_CHUNK_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|error| sevenz_rust2::Error::Io(error, "".into()))?;
        if bytes.len() as u64 > shared.page_limit {
            return Err(sevenz_rust2::Error::Other(
                "7Z page exceeded the safe read limit".into(),
            ));
        }
        if bytes.len() == before {
            return Ok(bytes);
        }
    }
}
