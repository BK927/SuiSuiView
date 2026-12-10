//! Page reads for one RAR book, through its worker process.
//!
//! The worker reads front to back and keeps its place, so reading pages in
//! archive order costs each byte once; a page behind the worker's position
//! restarts it, which in a solid archive means decoding from the first
//! entry again. A background thread (the pump) owns the worker and serves
//! requests nearest the latest one first. In a solid archive it asks the
//! worker to send along the pages it must decode anyway on the way to a
//! request when they lie near the page being read, and keeps them in a
//! bounded cache. While nobody waits it reads a few pages ahead, so the next
//! page decodes in the worker while the viewer decodes the current one.
//!
//! When the worker dies, hangs or misbehaves, the page being read fails
//! with a message and the next request starts a new worker, which must list
//! the same archive.
//!
//! Readers block on a condition variable, so `read_page` stays synchronous
//! for the viewer's page worker. Dropping the source stops the pump at its
//! next request, which ends the worker.

use super::client::{ClientError, EntryOutcome, WorkerClient};
use super::wire::ErrorCode;
use super::{listing_fingerprint, RarPage};
use crate::plugin::transport::Launcher;
use crate::source::SourceError;
use std::collections::{BTreeMap, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

/// Page bytes kept around the page being read. A page someone waits for is
/// always kept, even past the budget.
const CACHE_BUDGET_BYTES: usize = 32 * 1024 * 1024;
/// Pages behind the latest request (in page order) worth keeping.
const WINDOW_BEHIND_PAGES: usize = 2;
/// Pages ahead of the latest request worth keeping when the worker passes
/// them, which covers archives stored in a different order than pages sort.
const WINDOW_AHEAD_PAGES: usize = 32;
/// Pages read past the latest request while nobody waits.
const READ_AHEAD_PAGES: usize = 4;

pub(super) struct PageStream {
    shared: Arc<Shared>,
}

/// What the pump needs to start a replacement worker.
pub(super) struct Restart {
    pub path: PathBuf,
    pub launcher: Arc<dyn Launcher>,
    pub timeout: Duration,
    /// The listing every replacement worker must reproduce.
    pub fingerprint: [u8; 32],
}

struct Shared {
    restart: Restart,
    pages: Arc<Vec<RarPage>>,
    /// Page index of each archive entry that is a page.
    page_of_entry: Vec<Option<usize>>,
    solid: bool,
    page_limit: u64,
    /// The worker that listed the archive, until the pump takes it.
    first_client: Mutex<Option<WorkerClient>>,
    state: Mutex<State>,
    changed: Condvar,
    stop: AtomicBool,
    /// Workers started after the first, for tests.
    restarts: AtomicUsize,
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
    pump: PumpThread,
}

#[derive(Default, Clone, Copy)]
struct Waiters {
    count: usize,
    /// `failure_seq` when the newest waiter arrived.
    newest_start: u64,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum PumpThread {
    #[default]
    NotStarted,
    Running,
    Exited,
}

impl PageStream {
    pub(super) fn new(
        restart: Restart,
        client: WorkerClient,
        pages: Arc<Vec<RarPage>>,
        entries: usize,
        solid: bool,
        page_limit: u64,
    ) -> Self {
        let mut page_of_entry = vec![None; entries];
        for (index, page) in pages.iter().enumerate() {
            if let Some(slot) = page_of_entry.get_mut(page.entry) {
                *slot = Some(index);
            }
        }
        Self {
            shared: Arc::new(Shared {
                restart,
                pages,
                page_of_entry,
                solid,
                page_limit,
                first_client: Mutex::new(Some(client)),
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
                stop: AtomicBool::new(false),
                restarts: AtomicUsize::new(0),
            }),
        }
    }

    /// The bytes of `page`, read by the pump.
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
            if state.pump != PumpThread::Running {
                if let Err(error) = self.spawn_pump(&mut state) {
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
        // The focus moved: an idle pump may read ahead now.
        shared.changed.notify_all();
        result
    }

    fn spawn_pump(&self, state: &mut State) -> Result<(), SourceError> {
        let shared = self.shared.clone();
        thread::Builder::new()
            .name("suisuiview-rar-pages".to_owned())
            .spawn(move || run_pump(shared))?;
        state.pump = PumpThread::Running;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn restarts(&self) -> usize {
        self.shared.restarts.load(Ordering::Relaxed)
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

    fn readable(&self, page: usize) -> bool {
        self.pages[page].readable(self.page_limit)
    }

    /// Requested pages that still need reading.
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
    }

    fn fail(&self, page: usize, message: &str) {
        let mut state = self.lock();
        state.failure_seq += 1;
        let seq = state.failure_seq;
        state.failures.insert(page, (seq, message.to_owned()));
    }

    fn fail_pending(&self, message: &str) {
        let mut state = self.lock();
        let failed: Vec<usize> = self.pending(&state).collect();
        state.failure_seq += 1;
        let seq = state.failure_seq;
        for page in failed {
            state.failures.insert(page, (seq, message.to_owned()));
        }
    }

    /// An entry the worker sent, as a page.
    fn deliver(&self, entry: u32, outcome: EntryOutcome) {
        let Some(page) = self.page_of_entry.get(entry as usize).copied().flatten() else {
            return;
        };
        match outcome {
            Ok(bytes) => self.insert(page, bytes),
            Err((code, detail)) => self.fail(page, &entry_message(code, &detail)),
        }
        self.changed.notify_all();
    }

    /// The next page to read: the requested page nearest the latest
    /// request, else a page just ahead of it that the worker can reach
    /// without restarting. `None` once the stream is dropped.
    fn next_target(&self, worker_next: usize) -> Option<usize> {
        let mut state = self.lock();
        loop {
            if self.stopped() {
                return None;
            }
            let focus = state.focus;
            if let Some(page) = self
                .pending(&state)
                .min_by_key(|&page| page.abs_diff(focus))
            {
                return Some(page);
            }
            if let Some(page) = self.read_ahead(&state, worker_next) {
                return Some(page);
            }
            state = self.wait(state);
        }
    }

    /// Only pages that fit the budget as it stands: one that would not be
    /// kept would be read again and again.
    fn read_ahead(&self, state: &State, worker_next: usize) -> Option<usize> {
        let focus = state.focus;
        (focus + 1..=focus + READ_AHEAD_PAGES)
            .filter(|&page| page < self.pages.len())
            .find(|&page| {
                self.readable(page)
                    && !state.cache.contains_key(&page)
                    && !state.failures.contains_key(&page)
                    && state.cache_bytes as u64 + self.pages[page].size <= CACHE_BUDGET_BYTES as u64
                    && (!self.solid || self.pages[page].entry >= worker_next)
            })
    }

    /// Entries to send along on the way from `from` to the entry of
    /// `target`: in a solid archive the worker decodes them anyway. Waited
    /// pages first, then pages near the focus, within the cache budget.
    fn keep_list(&self, target: usize, from: usize) -> Vec<u32> {
        if !self.solid {
            return Vec::new();
        }
        let until = self.pages[target].entry;
        let state = self.lock();
        let focus = state.focus;
        let mut candidates: Vec<usize> = (0..self.pages.len())
            .filter(|&page| page != target)
            .filter(|&page| (from..until).contains(&self.pages[page].entry))
            .filter(|&page| self.readable(page) && !state.cache.contains_key(&page))
            .filter(|&page| state.waiting.contains_key(&page) || Self::in_window(page, focus))
            .collect();
        candidates.sort_by_key(|&page| {
            (
                !state.waiting.contains_key(&page),
                Self::distance(page, focus),
            )
        });
        let mut budget = CACHE_BUDGET_BYTES as u64;
        candidates
            .into_iter()
            .filter(|&page| {
                let size = self.pages[page].size;
                let waited = state.waiting.contains_key(&page);
                let fits = size <= budget;
                if fits {
                    budget -= size;
                }
                waited || fits
            })
            .map(|page| self.pages[page].entry as u32)
            .collect()
    }

    fn start_worker(&self) -> Result<WorkerClient, String> {
        let restart = &self.restart;
        let mut client = WorkerClient::start(restart.launcher.as_ref(), restart.timeout)
            .map_err(|error| client_message(&error))?;
        let listing = client
            .open(&restart.path)
            .map_err(|error| client_message(&error))?;
        if listing_fingerprint(&listing) != restart.fingerprint {
            return Err(CHANGED.to_owned());
        }
        self.restarts.fetch_add(1, Ordering::Relaxed);
        Ok(client)
    }
}

fn run_pump(shared: Arc<Shared>) {
    let outcome = catch_unwind(AssertUnwindSafe(|| pump(&shared)));
    let mut state = shared.lock();
    state.pump = PumpThread::Exited;
    drop(state);
    if outcome.is_err() {
        shared.fail_pending("The RAR reader stopped unexpectedly");
    }
    shared.changed.notify_all();
}

fn pump(shared: &Shared) {
    let mut client = shared
        .first_client
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    // Archive entries the worker has passed; reading below this restarts
    // it. A fresh worker has passed none.
    let mut worker_next = 0;
    while let Some(target) = shared.next_target(worker_next) {
        if client.is_none() {
            match shared.start_worker() {
                Ok(started) => {
                    client = Some(started);
                    worker_next = 0;
                }
                Err(message) => {
                    shared.fail(target, &message);
                    shared.changed.notify_all();
                    continue;
                }
            }
        }
        let worker = client.as_mut().expect("started above");
        let entry = shared.pages[target].entry;
        let from = if entry < worker_next { 0 } else { worker_next };
        let keep = shared.keep_list(target, from);
        let result = worker.read(entry as u32, shared.page_limit, &keep, |entry, outcome| {
            shared.deliver(entry, outcome)
        });
        match result {
            Ok(()) => worker_next = entry + 1,
            Err(error) => {
                // The worker is gone or cannot be trusted; the next read
                // starts a new one.
                client = None;
                worker_next = 0;
                let message = match error {
                    ClientError::Failed { code, message } => entry_message(code, &message),
                    other => client_message(&other),
                };
                shared.fail(target, &message);
            }
        }
        shared.changed.notify_all();
    }
}

const CHANGED: &str = "The RAR archive changed since it was opened; open it again";

/// Why the worker process failed, without paths.
pub(super) fn client_message(error: &ClientError) -> String {
    match error {
        ClientError::Spawn(detail) => format!(
            "The RAR reader ({}) could not be started: {detail}",
            super::client::WORKER_EXE
        ),
        ClientError::Stopped => "The RAR reader stopped unexpectedly".to_owned(),
        ClientError::Silent => "The RAR reader stopped responding".to_owned(),
        ClientError::Protocol(what) => format!("The RAR reader sent invalid data ({what})"),
        ClientError::Failed { code, message } => entry_message(*code, message),
    }
}

/// Why one entry could not be read. `detail` is libarchive's text.
pub(super) fn entry_message(code: ErrorCode, detail: &str) -> String {
    match code {
        ErrorCode::Encrypted => {
            "This RAR page is encrypted; password-protected RAR archives are not supported"
                .to_owned()
        }
        ErrorCode::TooLarge => "This RAR page exceeds the safe read limit".to_owned(),
        ErrorCode::Mismatch => CHANGED.to_owned(),
        ErrorCode::Damaged => format!("This RAR page is damaged: {detail}"),
        ErrorCode::Unsupported => {
            format!("This RAR page uses a feature the built-in reader does not support: {detail}")
        }
        ErrorCode::Io => format!("The RAR archive could not be read: {detail}"),
        _ => format!("This RAR page could not be read: {detail}"),
    }
}
