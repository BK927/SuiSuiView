use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

fn finish<T: Send + 'static>(job: &mut BackgroundJob<T>) -> Result<T, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = job.poll() {
            return result;
        }
        assert!(Instant::now() < deadline, "background job did not finish");
        std::thread::yield_now();
    }
}

fn finish_detailed<T: Send + 'static>(job: &mut BackgroundJob<T>) -> Result<T, BackgroundJobError> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = job.poll_detailed() {
            return result;
        }
        assert!(Instant::now() < deadline, "background job did not finish");
        std::thread::yield_now();
    }
}

#[test]
fn blocked_read_does_not_block_request_or_poll_and_only_latest_replacement_runs() {
    let ctx = egui::Context::default();
    let mut job = BackgroundJob::default();
    let (started_tx, started_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    job.request(&ctx, move || {
        started_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        0
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let executions = Arc::new(AtomicUsize::new(0));
    for value in 1..=100 {
        let executions = executions.clone();
        job.request(&ctx, move || {
            executions.fetch_add(1, Ordering::SeqCst);
            value
        });
        assert!(job.poll().is_none());
    }
    assert!(job.pending());
    assert_eq!(executions.load(Ordering::SeqCst), 0);
    release_tx.send(()).unwrap();
    assert_eq!(finish(&mut job).unwrap(), 100);
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert!(!job.pending());
}

#[test]
fn cancelled_result_cannot_reappear_after_close_or_mutation() {
    let ctx = egui::Context::default();
    let mut job = BackgroundJob::default();
    let (tx, rx) = bounded(1);
    job.request(&ctx, move || {
        rx.recv().unwrap();
        1
    });
    job.request(&ctx, || 2);
    job.cancel();
    assert!(!job.pending());
    tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while job.running.is_some() {
        assert!(job.poll().is_none());
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    job.request(&ctx, || 3);
    assert_eq!(finish(&mut job).unwrap(), 3);
}

#[test]
fn failed_worker_ends_loading_and_can_retry() {
    let ctx = egui::Context::default();
    let mut job = BackgroundJob::<usize>::default();
    job.request(&ctx, || panic!("synthetic worker failure"));
    assert!(finish(&mut job).is_err());
    assert!(!job.pending());
    job.request(&ctx, || 4);
    assert_eq!(finish(&mut job).unwrap(), 4);
}

#[test]
fn cancellation_skips_later_io_phases_before_starting_latest_request() {
    let ctx = egui::Context::default();
    let mut job = BackgroundJob::default();
    let (tx, rx) = bounded(1);
    let later_phases = Arc::new(AtomicUsize::new(0));
    let count = later_phases.clone();
    job.request_cancellable(&ctx, move |cancellation| {
        rx.recv().unwrap();
        if cancellation.cancelled() { return 0; }
        count.fetch_add(1, Ordering::SeqCst);
        1
    });
    job.request(&ctx, || 2);
    tx.send(()).unwrap();
    assert_eq!(finish(&mut job).unwrap(), 2);
    assert_eq!(later_phases.load(Ordering::SeqCst), 0);
}

#[test]
fn detailed_error_distinguishes_stopped_from_start_failure_and_poll_keeps_strings() {
    let ctx = egui::Context::default();
    let mut job = BackgroundJob::<usize>::default();
    job.request(&ctx, || panic!("synthetic worker failure"));
    assert_eq!(
        finish_detailed(&mut job).unwrap_err(),
        BackgroundJobError::Stopped
    );

    let mut job = BackgroundJob::<usize>::default();
    job.request(&ctx, || panic!("synthetic worker failure"));
    assert_eq!(
        finish(&mut job).unwrap_err(),
        "Background read stopped unexpectedly"
    );

    let mut job = BackgroundJob::<usize>::default();
    job.error = Some(BackgroundJobError::Start("denied".to_owned()));
    assert_eq!(
        finish_detailed(&mut job).unwrap_err(),
        BackgroundJobError::Start("denied".to_owned())
    );

    let mut job = BackgroundJob::<usize>::default();
    job.error = Some(BackgroundJobError::Start("denied".to_owned()));
    assert_eq!(
        finish(&mut job).unwrap_err(),
        "Could not start background read: denied"
    );
}

#[test]
fn a_thread_that_cannot_start_wakes_the_ui_to_show_the_error() {
    let ctx = egui::Context::default();
    let repaints = Arc::new(AtomicUsize::new(0));
    let counted = repaints.clone();
    ctx.set_request_repaint_callback(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let mut job = BackgroundJob::<usize>::default();
    job.fail_start(&ctx, &std::io::Error::other("no threads left"));
    assert!(repaints.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        job.poll_detailed().unwrap().unwrap_err(),
        BackgroundJobError::Start("no threads left".to_owned())
    );
}

/// Ctrl+C twice and then closing the app: the second copy is the one wanted.
#[test]
fn the_latest_work_can_still_end_when_the_app_closes() {
    let ctx = egui::Context::default();
    let done = Arc::new(AtomicUsize::new(0));
    let mut job = BackgroundJob::default();
    for step in [1, 10] {
        let done = Arc::clone(&done);
        job.request(&ctx, move || {
            std::thread::sleep(Duration::from_millis(30));
            done.fetch_add(step, Ordering::SeqCst);
        });
    }
    job.finish_within(Duration::from_secs(5));
    assert_eq!(done.load(Ordering::SeqCst), 11);

    // Work that hangs does not keep the app open.
    let (release, held) = crossbeam_channel::bounded::<()>(1);
    job.request(&ctx, move || {
        let _ = held.recv();
    });
    let started = Instant::now();
    job.finish_within(Duration::from_millis(50));
    assert!(started.elapsed() < Duration::from_secs(4));
    drop(release);
}
