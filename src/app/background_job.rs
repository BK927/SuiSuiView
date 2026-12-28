//! A latest-request slot for blocking reads. One running job and one replacement
//! are retained; cancellation never joins a thread waiting on a disk.
//!
//! [`BackgroundJob::poll`] keeps the existing user-facing error strings, while
//! [`BackgroundJob::poll_detailed`] exposes the same failures as
//! [`BackgroundJobError`] for callers that preserve their own messages.
use crossbeam_channel::{bounded, Receiver, TryRecvError};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

pub(in crate::app) struct Cancellation {
    current: Arc<AtomicU64>,
    generation: u64,
}

impl Cancellation {
    pub(in crate::app) fn cancelled(&self) -> bool {
        self.current.load(Ordering::Relaxed) != self.generation
    }
}

type Work<T> = Box<dyn FnOnce() -> T + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum BackgroundJobError {
    /// The worker thread could not be started; carries the OS error text.
    Start(String),
    /// The worker panicked or stopped without delivering a result.
    Stopped,
}

impl std::fmt::Display for BackgroundJobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Start(error) => write!(f, "Could not start background read: {error}"),
            Self::Stopped => f.write_str("Background read stopped unexpectedly"),
        }
    }
}

#[cfg(test)]
mod tests;

pub(in crate::app) struct BackgroundJob<T> {
    generation: u64,
    current: Arc<AtomicU64>,
    running: Option<(u64, Receiver<T>)>,
    queued: Option<(egui::Context, Work<T>)>,
    error: Option<BackgroundJobError>,
}

impl<T> Default for BackgroundJob<T> {
    fn default() -> Self {
        Self {
            generation: 0,
            current: Arc::new(AtomicU64::new(0)),
            running: None,
            queued: None,
            error: None,
        }
    }
}

impl<T> std::fmt::Debug for BackgroundJob<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundJob").finish_non_exhaustive()
    }
}

impl<T: Send + 'static> BackgroundJob<T> {
    pub(in crate::app) fn request(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce() -> T + Send + 'static,
    ) {
        self.request_cancellable(ctx, move |_| work());
    }

    pub(in crate::app) fn request_cancellable(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce(Cancellation) -> T + Send + 'static,
    ) {
        self.cancel();
        let cancellation = Cancellation {
            current: self.current.clone(),
            generation: self.generation,
        };
        self.queued = Some((ctx.clone(), Box::new(move || work(cancellation))));
        self.start_queued();
    }

    pub(in crate::app) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.current.store(self.generation, Ordering::Relaxed);
        self.queued = None;
        self.error = None;
    }

    /// Cancels and gives the running work up to `limit` to end. Only for the end
    /// of the app: the caller's thread stands still meanwhile.
    pub(in crate::app) fn cancel_and_wait(&mut self, limit: std::time::Duration) {
        self.cancel();
        if let Some((_, result)) = self.running.take() {
            let _ = result.recv_timeout(limit);
        }
    }

    /// Gives the latest work up to `limit` to end. Only for the end of the app:
    /// the caller's thread stands still meanwhile.
    pub(in crate::app) fn finish_within(&mut self, limit: std::time::Duration) {
        let deadline = std::time::Instant::now() + limit;
        while self.pending() {
            let Some((_, result)) = self.running.take() else {
                return;
            };
            if result.recv_deadline(deadline).is_err() {
                return;
            }
            // It may have been an older one that the latest waited for.
            self.start_queued();
        }
    }

    pub(in crate::app) fn pending(&self) -> bool {
        self.queued.is_some()
            || self
                .running
                .as_ref()
                .is_some_and(|(generation, _)| *generation == self.generation)
    }

    pub(in crate::app) fn poll(&mut self) -> Option<Result<T, String>> {
        self.poll_detailed()
            .map(|result| result.map_err(|error| error.to_string()))
    }

    pub(in crate::app) fn poll_detailed(&mut self) -> Option<Result<T, BackgroundJobError>> {
        if let Some(error) = self.error.take() {
            return Some(Err(error));
        }
        let (generation, rx) = self.running.as_ref()?;
        let result = match rx.try_recv() {
            Ok(value) => Ok(value),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(BackgroundJobError::Stopped),
        };
        let current = *generation == self.generation;
        self.running = None;
        self.start_queued();
        if current {
            Some(result)
        } else {
            // Starting the replacement may fail. Deliver that error now even
            // if the cancelled job's completion was the last scheduled repaint.
            self.error.take().map(Err)
        }
    }

    fn start_queued(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some((ctx, work)) = self.queued.take() else {
            return;
        };
        let repaint = ctx.clone();
        let (tx, rx) = bounded(1);
        match std::thread::Builder::new()
            .name("suisuiview-background-read".to_owned())
            .spawn(move || {
                // Repaint even if the job panics, so a disconnected receiver clears
                // the loading state instead of leaving an endless spinner.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
                if let Ok(value) = result {
                    let _ = tx.send(value);
                }
                drop(tx);
                ctx.request_repaint();
            }) {
            Ok(_) => self.running = Some((self.generation, rx)),
            Err(error) => self.fail_start(&repaint, &error),
        }
    }

    fn fail_start(&mut self, ctx: &egui::Context, error: &std::io::Error) {
        self.error = Some(BackgroundJobError::Start(error.to_string()));
        // No thread will repaint, and an idle UI would never show the error.
        ctx.request_repaint();
    }
}

impl<T> Drop for BackgroundJob<T> {
    fn drop(&mut self) {
        self.current.fetch_add(1, Ordering::Relaxed);
    }
}
