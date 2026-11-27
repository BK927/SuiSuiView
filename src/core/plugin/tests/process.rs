//! The real `CommandLauncher` path, driven with programs every Windows
//! machine has. Protocol behavior is covered with the in-process fake.

#![cfg(windows)]

use crate::core::plugin::host::{HostConfig, PluginError, PluginHost, PluginStatus};
use crate::core::plugin::protocol::InitializeParams;
use crate::core::plugin::transport::CommandLauncher;
use serde_json::Value;
use std::time::Duration;

fn command_host(program: &str, args: &[&str]) -> PluginHost {
    let launcher = CommandLauncher {
        program: program.into(),
        args: args.iter().map(Into::into).collect(),
        current_dir: std::env::temp_dir(),
    };
    let config = HostConfig {
        handshake_timeout: Duration::from_secs(10),
        restart_backoff: Duration::ZERO,
        ..HostConfig::default()
    };
    let params = InitializeParams::new("en-US", Vec::new(), serde_json::Map::new());
    PluginHost::new(Box::new(launcher), params, config)
}

fn request(host: &PluginHost) -> PluginError {
    host.request("test/echo", Value::Null, Duration::from_secs(10))
        .unwrap_err()
}

#[test]
fn a_missing_executable_is_a_spawn_error() {
    let host = command_host("suisuiview-no-such-plugin.exe", &[]);
    assert!(matches!(request(&host), PluginError::Spawn(_)));
}

#[test]
fn a_process_that_exits_at_once_fails_the_handshake() {
    let host = command_host("cmd.exe", &["/C", "exit 3"]);
    let error = request(&host);
    assert!(matches!(error, PluginError::Handshake(_)), "{error:?}");
    assert_ne!(host.status(), PluginStatus::Running);
}

#[test]
fn a_process_that_prints_text_is_a_protocol_error() {
    let host = command_host("cmd.exe", &["/C", "echo not a frame"]);
    let error = request(&host);
    assert!(matches!(error, PluginError::Protocol(_)), "{error:?}");
}
