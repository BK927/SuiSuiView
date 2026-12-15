//! In-process fake plugin. Each launch runs a behavior on its own thread over
//! real OS pipes, so the host's reader, writer and stderr threads see the same
//! streams as with a child process.
//!
//! The app's tests compile this file too (`#[path]`, once, in
//! `src/app/test_plugin_fake.rs`), so it reaches the plugin API through the
//! including module's `plugin` import.

use super::plugin::protocol::{
    self, encode_frame, encode_json_frame, read_frame_body, read_frame_header,
    MAX_JSON_FRAME_BYTES, OCTET_STREAM,
};
use super::plugin::transport::{LaunchedPlugin, Launcher, PluginProcess};
use serde_json::{json, Value};
use std::io::{self, BufReader, PipeReader, PipeWriter, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

type Behavior = dyn Fn(FakeIo) + Send + Sync;

#[derive(Clone, Default)]
pub(crate) struct FakeStats {
    launches: Arc<AtomicUsize>,
    kills: Arc<AtomicUsize>,
    received: Arc<Mutex<Vec<Value>>>,
}

impl FakeStats {
    pub(crate) fn launches(&self) -> usize {
        self.launches.load(Ordering::SeqCst)
    }

    pub(crate) fn kills(&self) -> usize {
        self.kills.load(Ordering::SeqCst)
    }

    /// Every message the fake read, across all launches, in order.
    pub(crate) fn received(&self) -> Vec<Value> {
        self.received.lock().unwrap().clone()
    }

    pub(crate) fn received_method(&self, method: &str) -> Vec<Value> {
        self.received()
            .into_iter()
            .filter(|message| message["method"] == method)
            .collect()
    }
}

pub(crate) struct FakeLauncher {
    behavior: Arc<Behavior>,
    stats: FakeStats,
}

impl FakeLauncher {
    pub(crate) fn new(behavior: impl Fn(FakeIo) + Send + Sync + 'static) -> (Self, FakeStats) {
        let stats = FakeStats::default();
        let launcher = Self {
            behavior: Arc::new(behavior),
            stats: stats.clone(),
        };
        (launcher, stats)
    }
}

impl Launcher for FakeLauncher {
    fn launch(&self) -> io::Result<LaunchedPlugin> {
        let (plugin_stdin, host_stdin) = io::pipe()?;
        let (host_stdout, plugin_stdout) = io::pipe()?;
        let (host_stderr, plugin_stderr) = io::pipe()?;
        let io = FakeIo {
            input: BufReader::new(plugin_stdin),
            output: plugin_stdout,
            stderr: plugin_stderr,
            received: Arc::clone(&self.stats.received),
        };
        let behavior = Arc::clone(&self.behavior);
        let thread = std::thread::spawn(move || behavior(io));
        self.stats.launches.fetch_add(1, Ordering::SeqCst);
        Ok(LaunchedPlugin {
            stdin: Box::new(host_stdin),
            stdout: Box::new(host_stdout),
            stderr: Some(Box::new(host_stderr)),
            process: Box::new(FakeProcess {
                thread,
                kills: Arc::clone(&self.stats.kills),
            }),
        })
    }
}

/// A thread cannot be killed; the host closes stdin after `kill`, and every
/// behavior ends when its input reaches EOF.
struct FakeProcess {
    thread: JoinHandle<()>,
    kills: Arc<AtomicUsize>,
}

impl PluginProcess for FakeProcess {
    fn has_exited(&mut self) -> bool {
        self.thread.is_finished()
    }

    fn kill(&mut self) {
        self.kills.fetch_add(1, Ordering::SeqCst);
    }
}

pub(crate) struct FakeIo {
    input: BufReader<PipeReader>,
    output: PipeWriter,
    stderr: PipeWriter,
    received: Arc<Mutex<Vec<Value>>>,
}

impl FakeIo {
    /// The next JSON message from the host, or `None` at EOF.
    pub(crate) fn next_value(&mut self) -> Option<Value> {
        let header = read_frame_header(&mut self.input).ok()?;
        let body = read_frame_body(&mut self.input, header.length, MAX_JSON_FRAME_BYTES).ok()?;
        let value: Value = serde_json::from_slice(&body).ok()?;
        self.received.lock().unwrap().push(value.clone());
        Some(value)
    }

    pub(crate) fn send(&mut self, message: &Value) {
        let _ = self.output.write_all(&encode_json_frame(message));
    }

    pub(crate) fn reply(&mut self, id: &Value, result: Value) {
        self.send(&protocol::result_message(id.clone(), result));
    }

    pub(crate) fn reply_attachment(
        &mut self,
        id: &Value,
        mut result: Value,
        media_type: &str,
        bytes: &[u8],
    ) {
        result["attachment"] = json!({ "length": bytes.len(), "mediaType": media_type });
        let mut frames = encode_json_frame(&protocol::result_message(id.clone(), result));
        frames.extend(encode_frame(Some(OCTET_STREAM), bytes));
        let _ = self.output.write_all(&frames);
    }

    pub(crate) fn reply_error(&mut self, id: &Value, code: i64, message: &str, data: Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message, "data": data },
        }));
    }

    pub(crate) fn write_raw(&mut self, bytes: &[u8]) {
        let _ = self.output.write_all(bytes);
    }

    pub(crate) fn write_stderr(&mut self, bytes: &[u8]) {
        let _ = self.stderr.write_all(bytes);
    }

    /// Read until the host closes stdin.
    pub(crate) fn drain(&mut self) {
        while self.next_value().is_some() {}
    }
}

pub(crate) fn handshake_result(protocol: &str) -> Value {
    json!({
        "protocol": protocol,
        "plugin": { "name": "fake", "version": "0.1.0" },
        "capabilities": { "sources": ["fake"], "prefetch": true },
    })
}

/// Serve the host until EOF or `exit`. `initialize` and `shutdown` get the
/// standard answers, `fake/crash` ends the process without a reply, and every
/// other message (notifications included) goes to `handle`.
pub(crate) fn serve(mut io: FakeIo, mut handle: impl FnMut(&mut FakeIo, Value)) {
    while let Some(message) = io.next_value() {
        let id = message["id"].clone();
        match message["method"].as_str() {
            Some("initialize") => io.reply(&id, handshake_result("1")),
            Some("shutdown") => io.reply(&id, Value::Null),
            Some("exit" | "fake/crash") => return,
            _ => handle(&mut io, message),
        }
    }
}

/// Answer every request with its own params.
pub(crate) fn echo(io: FakeIo) {
    serve(io, |io, message| {
        if !message["id"].is_null() {
            io.reply(&message["id"], message["params"].clone());
        }
    });
}
