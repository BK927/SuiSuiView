//! Retry policy for saves that keep failing (a full disk, a read-only
//! profile).
//!
//! A failed save stays pending and is retried on the UI thread. Retrying at the
//! debounce rate forever cost a write attempt and a fresh toast every 750 ms,
//! so the wait doubles with each consecutive failure up to `MAX_RETRY_DELAY`,
//! and the reader is told on the first failure and again only when the reason
//! changes. A successful save resets both. A new change still schedules its own
//! save at the debounce delay, so an action never waits out the back-off.

use std::time::Duration;

/// Longest wait between retries of a failing save.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

/// Consecutive failed saves and the message last shown for them.
#[derive(Debug, Default)]
pub(in crate::app) struct SaveFailures {
    consecutive: u32,
    last_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct SaveRetry {
    /// How long to wait before the next attempt.
    pub(in crate::app) delay: Duration,
    /// Whether to show the failure (first one, or a different reason).
    pub(in crate::app) notify: bool,
}

impl SaveFailures {
    /// Count a failed save whose user-facing text is `message`; `first_delay`
    /// is the wait after the first failure.
    pub(in crate::app) fn record_failure(
        &mut self,
        message: &str,
        first_delay: Duration,
    ) -> SaveRetry {
        self.consecutive = self.consecutive.saturating_add(1);
        let notify = self.last_message.as_deref() != Some(message);
        if notify {
            self.last_message = Some(message.to_owned());
        }
        SaveRetry {
            delay: retry_delay(first_delay, self.consecutive),
            notify,
        }
    }

    pub(in crate::app) fn record_success(&mut self) {
        self.consecutive = 0;
        self.last_message = None;
    }
}

/// `first_delay` doubled for each failure after the first, capped at
/// `MAX_RETRY_DELAY`.
fn retry_delay(first_delay: Duration, consecutive: u32) -> Duration {
    let doublings = consecutive.saturating_sub(1).min(16);
    first_delay
        .saturating_mul(1 << doublings)
        .min(MAX_RETRY_DELAY)
}

#[cfg(test)]
mod tests {
    use super::{retry_delay, SaveFailures, SaveRetry, MAX_RETRY_DELAY};
    use std::time::Duration;

    const FIRST: Duration = Duration::from_millis(750);

    #[test]
    fn retry_delay_doubles_per_failure_up_to_a_minute() {
        let schedule: Vec<u64> = (1..=10)
            .map(|failures| retry_delay(FIRST, failures).as_millis() as u64)
            .collect();
        assert_eq!(
            schedule,
            vec![750, 1_500, 3_000, 6_000, 12_000, 24_000, 48_000, 60_000, 60_000, 60_000]
        );
        assert_eq!(retry_delay(FIRST, u32::MAX), MAX_RETRY_DELAY);
    }

    #[test]
    fn failures_notify_once_per_reason_and_reset_on_success() {
        let mut failures = SaveFailures::default();
        let retry = |delay_ms: u64, notify: bool| SaveRetry {
            delay: Duration::from_millis(delay_ms),
            notify,
        };

        assert_eq!(
            failures.record_failure("disk full", FIRST),
            retry(750, true)
        );
        assert_eq!(
            failures.record_failure("disk full", FIRST),
            retry(1_500, false)
        );
        assert_eq!(
            failures.record_failure("disk full", FIRST),
            retry(3_000, false)
        );
        // A different reason is shown, without restarting the back-off.
        assert_eq!(
            failures.record_failure("access denied", FIRST),
            retry(6_000, true)
        );
        assert_eq!(
            failures.record_failure("access denied", FIRST),
            retry(12_000, false)
        );

        failures.record_success();
        assert_eq!(
            failures.record_failure("access denied", FIRST),
            retry(750, true)
        );
    }
}
