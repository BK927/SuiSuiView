//! When the hidden main window is first shown.
//!
//! The window is created hidden and shown once a frame is on screen, so the
//! user never sees an empty window. A paint that could not present (the
//! surface had no texture) keeps it hidden and paints again soon: at once
//! when the surface was just reconfigured, after a short pause otherwise.
//! If attempts keep failing for `REVEAL_TIMEOUT`, the window is shown anyway
//! so a launch never ends with no window at all; the host records why.

use super::super::monitor_color::PaintOutcome;
use std::time::{Duration, Instant};

/// How long first-frame attempts may keep failing before the window is
/// shown without a frame. A healthy native-host start shows its window
/// about 460 ms after launch (ADR 0009) and presents on the first attempt,
/// so this only trips when presenting is really failing; one wgpu acquire
/// timeout lasts a second, so it still leaves room for a retry after one.
pub(super) const REVEAL_TIMEOUT: Duration = Duration::from_secs(2);

/// Pause before painting again after a skipped frame: about one refresh.
pub(super) const SKIPPED_RETRY_DELAY: Duration = Duration::from_millis(16);

/// What a first-frame attempt came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameAttempt {
    /// The app asked to close before the frame was painted.
    Closing,
    Painted(PaintOutcome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RevealStep {
    /// A frame is on screen: show the window.
    Reveal,
    /// Nothing was presented for `REVEAL_TIMEOUT`: show the window anyway.
    RevealTimedOut,
    /// Stay hidden and paint again after this delay.
    Retry(Duration),
    /// Stay hidden: the app is closing.
    Exit,
}

/// The decision for one attempt, `since_first_attempt` after the first.
pub(super) fn reveal_step(attempt: FrameAttempt, since_first_attempt: Duration) -> RevealStep {
    match attempt {
        FrameAttempt::Closing => RevealStep::Exit,
        FrameAttempt::Painted(PaintOutcome::Presented) => RevealStep::Reveal,
        FrameAttempt::Painted(PaintOutcome::Skipped { .. })
            if since_first_attempt >= REVEAL_TIMEOUT =>
        {
            RevealStep::RevealTimedOut
        }
        FrameAttempt::Painted(PaintOutcome::Skipped {
            recreated: true, ..
        }) => RevealStep::Retry(Duration::ZERO),
        FrameAttempt::Painted(PaintOutcome::Skipped {
            recreated: false, ..
        }) => RevealStep::Retry(SKIPPED_RETRY_DELAY),
    }
}

/// The first-frame state of one window.
#[derive(Debug, Default)]
pub(super) struct FirstFrame {
    first_attempt_at: Option<Instant>,
    attempts: u32,
    retry_at: Option<Instant>,
    revealed: bool,
}

impl FirstFrame {
    pub(super) fn revealed(&self) -> bool {
        self.revealed
    }

    pub(super) fn attempts(&self) -> u32 {
        self.attempts
    }

    /// When the next attempt is scheduled, while the window is hidden.
    pub(super) fn retry_at(&self) -> Option<Instant> {
        self.retry_at
    }

    /// Whether a hidden window should paint now: the first attempt at once,
    /// later ones when their retry time comes.
    pub(super) fn due(&self, now: Instant) -> bool {
        !self.revealed && self.retry_at.is_none_or(|at| at <= now)
    }

    /// Records an attempt made at `now` and returns what to do next.
    pub(super) fn record(&mut self, attempt: FrameAttempt, now: Instant) -> RevealStep {
        let first = *self.first_attempt_at.get_or_insert(now);
        self.attempts += 1;
        let step = reveal_step(attempt, now.saturating_duration_since(first));
        match step {
            RevealStep::Reveal | RevealStep::RevealTimedOut => {
                self.revealed = true;
                self.retry_at = None;
            }
            RevealStep::Retry(delay) => self.retry_at = now.checked_add(delay),
            RevealStep::Exit => self.retry_at = None,
        }
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKIPPED: FrameAttempt = FrameAttempt::Painted(PaintOutcome::Skipped {
        error: "timeout",
        recreated: false,
    });
    const RECREATED: FrameAttempt = FrameAttempt::Painted(PaintOutcome::Skipped {
        error: "outdated",
        recreated: true,
    });
    const PRESENTED: FrameAttempt = FrameAttempt::Painted(PaintOutcome::Presented);

    #[test]
    fn a_presented_frame_reveals_at_once() {
        assert_eq!(reveal_step(PRESENTED, Duration::ZERO), RevealStep::Reveal);
        // Even after failures past the timeout, a real present is a present.
        assert_eq!(
            reveal_step(PRESENTED, REVEAL_TIMEOUT * 2),
            RevealStep::Reveal
        );
    }

    #[test]
    fn a_skipped_frame_retries_and_a_recreated_surface_retries_at_once() {
        assert_eq!(
            reveal_step(SKIPPED, Duration::ZERO),
            RevealStep::Retry(SKIPPED_RETRY_DELAY)
        );
        assert_eq!(
            reveal_step(RECREATED, Duration::from_millis(500)),
            RevealStep::Retry(Duration::ZERO)
        );
    }

    #[test]
    fn skipped_frames_reveal_without_a_present_after_the_timeout() {
        let just_before = REVEAL_TIMEOUT - Duration::from_millis(1);
        assert!(matches!(
            reveal_step(SKIPPED, just_before),
            RevealStep::Retry(_)
        ));
        assert_eq!(
            reveal_step(SKIPPED, REVEAL_TIMEOUT),
            RevealStep::RevealTimedOut
        );
        assert_eq!(
            reveal_step(RECREATED, REVEAL_TIMEOUT),
            RevealStep::RevealTimedOut
        );
    }

    #[test]
    fn a_close_request_never_reveals() {
        assert_eq!(
            reveal_step(FrameAttempt::Closing, Duration::ZERO),
            RevealStep::Exit
        );
        assert_eq!(
            reveal_step(FrameAttempt::Closing, REVEAL_TIMEOUT * 2),
            RevealStep::Exit
        );
    }

    #[test]
    fn the_state_schedules_retries_until_a_present() {
        let start = Instant::now();
        let mut frame = FirstFrame::default();
        assert!(frame.due(start), "the first attempt is due at once");
        assert_eq!(
            frame.record(SKIPPED, start),
            RevealStep::Retry(SKIPPED_RETRY_DELAY)
        );
        assert!(!frame.revealed());
        assert_eq!(frame.retry_at(), Some(start + SKIPPED_RETRY_DELAY));
        assert!(!frame.due(start), "no busy retry before the pause");
        assert!(frame.due(start + SKIPPED_RETRY_DELAY));

        let later = start + Duration::from_millis(40);
        assert_eq!(
            frame.record(RECREATED, later),
            RevealStep::Retry(Duration::ZERO)
        );
        assert!(frame.due(later), "a recreated surface is retried at once");

        assert_eq!(frame.record(PRESENTED, later), RevealStep::Reveal);
        assert!(frame.revealed());
        assert_eq!(frame.attempts(), 3);
        assert_eq!(frame.retry_at(), None);
        assert!(
            !frame.due(later + REVEAL_TIMEOUT),
            "nothing is forced once shown"
        );
    }

    #[test]
    fn the_timeout_counts_from_the_first_attempt() {
        let start = Instant::now();
        let mut frame = FirstFrame::default();
        frame.record(SKIPPED, start);
        frame.record(SKIPPED, start + REVEAL_TIMEOUT / 2);
        assert!(!frame.revealed());
        assert_eq!(
            frame.record(SKIPPED, start + REVEAL_TIMEOUT),
            RevealStep::RevealTimedOut
        );
        assert!(frame.revealed());
        assert!(!frame.due(start + REVEAL_TIMEOUT * 2));
    }

    #[test]
    fn closing_before_the_first_frame_stops_the_retries() {
        let start = Instant::now();
        let mut frame = FirstFrame::default();
        frame.record(SKIPPED, start);
        assert_eq!(
            frame.record(FrameAttempt::Closing, start + SKIPPED_RETRY_DELAY),
            RevealStep::Exit
        );
        assert!(!frame.revealed());
        assert_eq!(frame.retry_at(), None);
    }
}
