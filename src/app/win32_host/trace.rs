//! Opt-in startup trace of the native host, for launches whose window never
//! appears. With `SUISUIVIEW_HANDOFF_LOG` set, each startup stage prints one
//! `app_host_trace` line on stdout as it happens, so a launch that stalls
//! leaves the last stage it reached; without it nothing is printed. Lines
//! carry stage names, counts and outcomes only: no paths or titles.
//!
//! `ms` counts from the process's creation, so it includes the work before
//! the host starts (state load, single-instance election).

use super::super::winit_host::SUMMARY_LOG_ENV;
use std::fmt::Arguments;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Clock {
    first: Instant,
    /// Process age at `first`.
    first_ms: f64,
}

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os(SUMMARY_LOG_ENV).is_some())
}

/// Prints `app_host_trace ms=<process age> stage=<stage> <detail>`.
pub(crate) fn stage(stage: &str, detail: Arguments<'_>) {
    if !enabled() {
        return;
    }
    println!("app_host_trace ms={:.3} stage={stage} {detail}", now_ms());
}

fn now_ms() -> f64 {
    static CLOCK: OnceLock<Clock> = OnceLock::new();
    let clock = CLOCK.get_or_init(|| Clock {
        first: Instant::now(),
        first_ms: process_age().map_or(0.0, |age| age.as_secs_f64() * 1000.0),
    });
    clock.first_ms + clock.first.elapsed().as_secs_f64() * 1000.0
}

/// Time since this process was created, from its creation FILETIME.
fn process_age() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    /// Seconds from 1601-01-01 (FILETIME) to 1970-01-01 (UNIX_EPOCH).
    const FILETIME_TO_UNIX_SECS: u64 = 11_644_473_600;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the pseudo handle needs no closing; the out pointers are valid.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    let created_100ns =
        (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let created = Duration::from_nanos(created_100ns.checked_mul(100)?)
        .checked_sub(Duration::from_secs(FILETIME_TO_UNIX_SECS))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    now.checked_sub(created)
}
