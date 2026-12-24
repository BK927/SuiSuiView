//! The real `CommandLauncher` path, driven with programs every Windows
//! machine has. Protocol behavior is covered with the in-process fake.

#![cfg(windows)]

use crate::plugin::host::{HostConfig, PluginError, PluginHost, PluginStatus};
use crate::plugin::protocol::InitializeParams;
use crate::plugin::transport::CommandLauncher;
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

/// A scanned plugin starts from its resolved (`\\?\`) path, batch files
/// included.
#[test]
fn a_scanned_batch_plugin_starts_from_its_resolved_path() {
    use crate::plugin::registry::PluginRegistry;
    use serde_json::json;

    let root = super::temp_test_dir("process-scanned-batch");
    let dir = root.join("batch");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = json!({
        "id": "batch", "name": "batch", "version": "1.0.0", "protocol": "1",
        "command": "run.cmd",
        "contributes": { "sources": [{ "id": "x", "extensions": ["batchbook"] }] }
    });
    std::fs::write(dir.join("plugin.json"), manifest.to_string()).unwrap();
    std::fs::write(dir.join("run.cmd"), "@echo not a frame\r\n").unwrap();
    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("batch").expect("the plugin loads");
    assert!(plugin.program.as_ref().unwrap().is_absolute());

    let config = HostConfig {
        handshake_timeout: Duration::from_secs(10),
        restart_backoff: Duration::ZERO,
        ..HostConfig::default()
    };
    let params = InitializeParams::new("en-US", Vec::new(), serde_json::Map::new());
    let host = PluginHost::new(Box::new(plugin.launcher().unwrap()), params, config);
    // It ran: its output is not a frame.
    let error = request(&host);
    assert!(matches!(error, PluginError::Protocol(_)), "{error:?}");
    host.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
