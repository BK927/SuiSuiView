//! Plugin tests. The app's tests also compile `fake` by path.

mod book_source;
pub(crate) mod catalog;
pub(crate) mod fake;
mod framing;
mod host;
mod locator;
mod manifest;
mod page_tool;
mod process;
mod registry;
mod runtime;

// `fake` uses the plugin API through this name; see its module docs.
use crate::plugin;
use std::time::{Duration, Instant};

/// Poll `condition` every few milliseconds until it holds or `timeout` passes.
fn wait_for(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(crate) fn temp_test_dir(name: &str) -> std::path::PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("suisuiview-plugin-{name}-{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
