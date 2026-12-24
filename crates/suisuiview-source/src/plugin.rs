//! Out-of-process plugin host.
//!
//! A plugin is a folder with a `plugin.json` that says what it contributes and
//! which program does it. There are two ways to run one. Sources, catalogs and
//! actions talk to a program that stays for a while and speaks JSON-RPC 2.0
//! over its stdin/stdout. Page tools (`page_tool`) are started for one batch of
//! image files and end with it. This module owns the parts that do not depend on what a
//! plugin contributes: manifests and discovery (`manifest`, `registry`), the
//! wire format (`protocol`), the process host (`host`, `connection`,
//! `transport`), the process-wide plugin state (`runtime`) and virtual paths
//! for remote books (`locator`). `core::source::plugin` builds the
//! `BookSource` on top of it.
//!
//! Requests block until the plugin answers or the deadline passes, so they
//! never run on the UI thread; status queries and `runtime::current` are
//! UI-safe.

pub mod catalog;
mod connection;
pub mod host;
pub mod install;
pub mod locator;
pub mod manifest;
pub mod page_tool;
pub mod protocol;
pub mod registry;
pub mod runtime;
pub mod settings;
pub mod transport;

#[cfg(test)]
pub(crate) mod tests;

/// Protocol version this host speaks. Hosts refuse plugins whose major
/// version differs; minor additions are negotiated through capabilities.
pub const PROTOCOL_VERSION: &str = "1";
pub const PROTOCOL_MAJOR: u64 = 1;

/// Major version of a `"<major>[.<minor>]"` protocol string.
pub fn protocol_major(version: &str) -> Option<u64> {
    let major = version.trim().split('.').next()?;
    if major.is_empty() || !major.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    major.parse().ok()
}
