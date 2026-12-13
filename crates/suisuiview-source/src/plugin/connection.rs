//! One running plugin process: a writer thread drains an outbox into stdin, a
//! reader thread routes responses (and their attachments) from stdout to the
//! waiting callers, and a third thread keeps a bounded tail of stderr.
//!
//! Callers never write to the pipe themselves, so a plugin that stops reading
//! stdin cannot block a caller past its deadline.

use super::host::{Attachment, PluginError, Reply};
use super::protocol::{
    self, encode_json_frame, method, read_frame_body, read_frame_header, FrameError, Incoming,
    MAX_JSON_FRAME_BYTES,
};
use super::transport::{LaunchedPlugin, PluginProcess};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TrySendError};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

type CallResult = Result<Reply, PluginError>;

/// Frames queued beyond the in-flight requests, for notifications.
const OUTBOX_NOTIFICATION_SLACK: usize = 32;
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub(super) struct ConnectionLimits {
    pub max_in_flight: usize,
    pub max_attachment_bytes: usize,
}

pub(super) struct Connection {
    outbox: Mutex<Option<Sender<Vec<u8>>>>,
    process: Mutex<Box<dyn PluginProcess>>,
    calls: Mutex<Calls>,
    slots: Arc<Slots>,
    next_id: AtomicU64,
    intentional_stop: AtomicBool,
    served_ok: AtomicBool,
    last_activity: Mutex<Instant>,
}

/// Pending calls and the end state share one lock, so a call can never be
/// registered after the reader has failed the remaining ones.
struct Calls {
    /// Why the connection ended; `None` while it is alive.
    end: Option<PluginError>,
    pending: HashMap<u64, Sender<CallResult>>,
}

impl Connection {
    pub(super) fn open(
        launched: LaunchedPlugin,
        limits: &ConnectionLimits,
        stderr_tail: Arc<Mutex<StderrTail>>,
    ) -> Result<Arc<Self>, PluginError> {
        let LaunchedPlugin {
            stdin,
            stdout,
            stderr,
            process,
        } = launched;
        let (outbox, frames) = bounded(limits.max_in_flight + OUTBOX_NOTIFICATION_SLACK);
        let connection = Arc::new(Self {
            outbox: Mutex::new(Some(outbox)),
            process: Mutex::new(process),
            calls: Mutex::new(Calls {
                end: None,
                pending: HashMap::new(),
            }),
            slots: Arc::new(Slots::new(limits.max_in_flight)),
            next_id: AtomicU64::new(1),
            intentional_stop: AtomicBool::new(false),
            served_ok: AtomicBool::new(false),
            last_activity: Mutex::new(Instant::now()),
        });

        let spawned = spawn_thread("plugin-writer", move || writer_loop(stdin, frames))
            .and_then(|()| {
                let reader_connection = Arc::clone(&connection);
                let max_attachment_bytes = limits.max_attachment_bytes;
                spawn_thread("plugin-reader", move || {
                    reader_connection.reader_loop(stdout, max_attachment_bytes)
                })
            })
            .and_then(|()| match stderr {
                Some(stderr) => {
                    spawn_thread("plugin-stderr", move || stderr_loop(stderr, stderr_tail))
                }
                None => Ok(()),
            });
        if let Err(error) = spawned {
            connection.kill();
            return Err(PluginError::Spawn(error.to_string()));
        }
        Ok(connection)
    }

    pub(super) fn start_request(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<PendingCall, PluginError> {
        let slot = Slots::acquire(&self.slots, deadline).ok_or(PluginError::Timeout)?;
        self.send_request(method, params, deadline, Some(slot))
    }

    /// Control requests (`shutdown`) bypass normal in-flight slot limits so
    /// hung regular calls cannot prevent orderly shutdown from being sent.
    fn start_control_request(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<PendingCall, PluginError> {
        self.send_request(method, params, deadline, None)
    }

    fn send_request(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        deadline: Instant,
        slot: Option<SlotGuard>,
    ) -> Result<PendingCall, PluginError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = bounded(1);
        {
            let mut calls = lock(&self.calls);
            if let Some(end) = &calls.end {
                return Err(end.clone());
            }
            calls.pending.insert(id, sender);
        }
        let frame = encode_json_frame(&protocol::request_message(id, method, params));
        // Clone the sender so a full outbox never holds the lock that `kill`
        // needs.
        let outbox = lock(&self.outbox).clone();
        let queued = outbox.is_some_and(|outbox| outbox.send_deadline(frame, deadline).is_ok());
        if !queued {
            lock(&self.calls).pending.remove(&id);
            return Err(if Instant::now() >= deadline {
                PluginError::Timeout
            } else {
                self.end_error()
            });
        }

        self.touch();
        Ok(PendingCall {
            connection: Arc::clone(self),
            id,
            receiver,
            deadline,
            finished: false,
            _slot: slot,
        })
    }

    /// Queue a notification without waiting. Returns false when the outbox is
    /// full or closed; notifications are hints and may be dropped.
    pub(super) fn notify(&self, method: &str, params: Value) -> bool {
        let frame = encode_json_frame(&protocol::notification_message(method, params));
        self.enqueue(frame)
    }

    pub(super) fn is_alive(&self) -> bool {
        lock(&self.calls).end.is_none()
    }

    pub(super) fn is_idle_for(&self, idle_for: Duration) -> bool {
        let no_calls = lock(&self.calls).pending.is_empty();
        no_calls && lock(&self.last_activity).elapsed() >= idle_for
    }

    pub(super) fn stopped_intentionally(&self) -> bool {
        self.intentional_stop.load(Ordering::Acquire)
    }

    pub(super) fn served_ok(&self) -> bool {
        self.served_ok.load(Ordering::Acquire)
    }

    /// Orderly stop: `shutdown`, then `exit`, then close stdin, then kill if
    /// the process is still running after `grace`.
    pub(super) fn stop(self: &Arc<Self>, grace: Duration) {
        self.intentional_stop.store(true, Ordering::Release);
        let deadline = Instant::now() + grace;
        if let Ok(call) = self.start_control_request(method::SHUTDOWN, Value::Null, deadline) {
            let _ = call.wait_unrecorded();
        }
        self.notify(method::EXIT, Value::Null);
        self.close_outbox();
        loop {
            if lock(&self.process).has_exited() {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(EXIT_POLL_INTERVAL);
        }
        self.kill();
    }

    /// Mark the stop as intended, then kill.
    pub(super) fn terminate(&self) {
        self.intentional_stop.store(true, Ordering::Release);
        self.kill();
    }

    pub(super) fn kill(&self) {
        self.close_outbox();
        lock(&self.process).kill();
    }

    fn enqueue(&self, frame: Vec<u8>) -> bool {
        match lock(&self.outbox).as_ref() {
            Some(outbox) => match outbox.try_send(frame) {
                Ok(()) => true,
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
            },
            None => false,
        }
    }

    fn close_outbox(&self) {
        lock(&self.outbox).take();
    }

    fn touch(&self) {
        *lock(&self.last_activity) = Instant::now();
    }

    fn end_error(&self) -> PluginError {
        if let Some(end) = &lock(&self.calls).end {
            return end.clone();
        }
        if self.stopped_intentionally() {
            PluginError::Stopped
        } else {
            PluginError::Crashed
        }
    }

    fn reader_loop(self: Arc<Self>, stdout: Box<dyn Read + Send>, max_attachment_bytes: usize) {
        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let end = loop {
            match read_message(&mut reader, max_attachment_bytes) {
                Ok(message) => self.handle_message(message),
                Err(FrameError::Eof | FrameError::Io(_)) => break self.end_error(),
                Err(error) => {
                    // The stream can no longer be trusted to be in sync.
                    self.kill();
                    break PluginError::Protocol(error.to_string());
                }
            }
        };
        let pending = {
            let mut calls = lock(&self.calls);
            calls.end = Some(end.clone());
            std::mem::take(&mut calls.pending)
        };
        for (_, sender) in pending {
            let _ = sender.try_send(Err(end.clone()));
        }
    }

    fn handle_message(&self, message: ReadMessage) {
        match message {
            ReadMessage::Response { id, outcome } => {
                self.touch();
                let sender = lock(&self.calls).pending.remove(&id);
                // A missing sender means the call already timed out or was
                // dropped; its late answer is discarded.
                if let Some(sender) = sender {
                    let _ = sender.try_send(outcome.map_err(PluginError::Remote));
                }
            }
            ReadMessage::Request { id } => {
                let reply = protocol::error_message(
                    id,
                    protocol::METHOD_NOT_FOUND,
                    "the host does not accept plugin requests",
                );
                self.enqueue(encode_json_frame(&reply));
            }
            ReadMessage::Ignored => {}
        }
    }
}

pub(super) struct PendingCall {
    connection: Arc<Connection>,
    id: u64,
    receiver: Receiver<CallResult>,
    deadline: Instant,
    finished: bool,
    _slot: Option<SlotGuard>,
}

impl PendingCall {
    /// Block until the reply arrives or the deadline passes. A timeout sends
    /// `$/cancelRequest` for this call.
    pub(super) fn wait(self) -> CallResult {
        let connection = Arc::clone(&self.connection);
        let result = self.wait_unrecorded();
        if result.is_ok() {
            connection.served_ok.store(true, Ordering::Release);
        }
        result
    }

    /// Like `wait`, but the reply does not count as proof that the plugin
    /// works (used for `initialize` and `shutdown`).
    pub(super) fn wait_unrecorded(mut self) -> CallResult {
        match self.receiver.recv_deadline(self.deadline) {
            Ok(result) => {
                self.finished = true;
                result
            }
            Err(RecvTimeoutError::Timeout) => {
                self.cancel();
                Err(PluginError::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.finished = true;
                Err(self.connection.end_error())
            }
        }
    }

    fn cancel(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let was_pending = lock(&self.connection.calls)
            .pending
            .remove(&self.id)
            .is_some();
        if was_pending {
            self.connection
                .notify(method::CANCEL_REQUEST, serde_json::json!({ "id": self.id }));
        }
    }
}

impl Drop for PendingCall {
    fn drop(&mut self) {
        self.cancel();
    }
}

enum ReadMessage {
    Response {
        id: u64,
        outcome: Result<Reply, protocol::RpcError>,
    },
    Request {
        id: Value,
    },
    Ignored,
}

/// Read one message, including the attachment frame that follows a result
/// with an `attachment` field. Attachments of responses nobody waits for are
/// still consumed, so the stream stays in sync.
fn read_message(
    reader: &mut impl BufRead,
    max_attachment_bytes: usize,
) -> Result<ReadMessage, FrameError> {
    let header = read_frame_header(reader)?;
    if header.is_attachment() {
        return Err(FrameError::Malformed(
            "attachment frame without a preceding result".into(),
        ));
    }
    let body = read_frame_body(reader, header.length, MAX_JSON_FRAME_BYTES)?;
    let incoming = protocol::parse_incoming(&body).map_err(FrameError::Malformed)?;
    Ok(match incoming {
        Incoming::Response {
            id,
            outcome,
            attachment,
        } => {
            let attachment = match attachment {
                Some(spec) => Some(read_attachment(reader, spec, max_attachment_bytes)?),
                None => None,
            };
            ReadMessage::Response {
                id,
                outcome: outcome.map(|result| Reply { result, attachment }),
            }
        }
        Incoming::Request { id, .. } => ReadMessage::Request { id },
        Incoming::Notification { .. } | Incoming::Unroutable => ReadMessage::Ignored,
    })
}

fn read_attachment(
    reader: &mut impl BufRead,
    spec: protocol::AttachmentSpec,
    max_attachment_bytes: usize,
) -> Result<Attachment, FrameError> {
    if spec.length > max_attachment_bytes {
        return Err(FrameError::TooLarge {
            length: spec.length,
            limit: max_attachment_bytes,
        });
    }
    let header = match read_frame_header(reader) {
        Err(FrameError::Eof) => {
            return Err(FrameError::Malformed(
                "stream ended before an attachment".into(),
            ))
        }
        other => other?,
    };
    if !header.is_attachment() {
        return Err(FrameError::Malformed(
            "expected an application/octet-stream attachment frame".into(),
        ));
    }
    if header.length != spec.length {
        return Err(FrameError::Malformed(
            "attachment frame length differs from the announced length".into(),
        ));
    }
    let bytes = read_frame_body(reader, header.length, max_attachment_bytes)?;
    Ok(Attachment {
        media_type: spec.media_type,
        bytes,
    })
}

fn writer_loop(stdin: Box<dyn Write + Send>, frames: Receiver<Vec<u8>>) {
    let mut stdin = stdin;
    // Ends when every sender is gone (the outbox was closed) or the pipe
    // breaks; dropping stdin then signals EOF to the plugin.
    for frame in frames {
        if stdin
            .write_all(&frame)
            .and_then(|()| stdin.flush())
            .is_err()
        {
            break;
        }
    }
}

fn stderr_loop(mut stderr: Box<dyn Read + Send>, tail: Arc<Mutex<StderrTail>>) {
    let mut buffer = [0_u8; 4096];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => lock(&tail).push(&buffer[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

/// The last bytes a plugin wrote to stderr, kept in memory only.
pub(super) struct StderrTail {
    bytes: VecDeque<u8>,
    capacity: usize,
}

impl StderrTail {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            capacity,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let chunk = &chunk[chunk.len().saturating_sub(self.capacity)..];
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(self.capacity);
        self.bytes.drain(..overflow);
        self.bytes.extend(chunk);
    }

    pub(super) fn has_visible_text(&self) -> bool {
        self.bytes.iter().any(|byte| !byte.is_ascii_whitespace())
    }

    pub(super) fn text(&self) -> String {
        let (front, back) = self.bytes.as_slices();
        let mut bytes = Vec::with_capacity(self.bytes.len());
        bytes.extend_from_slice(front);
        bytes.extend_from_slice(back);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Bounds the requests in flight on one connection. Callers wait for a free
/// slot until their own deadline.
struct Slots {
    used: Mutex<usize>,
    freed: Condvar,
    max: usize,
}

struct SlotGuard(Arc<Slots>);

impl Slots {
    fn new(max: usize) -> Self {
        Self {
            used: Mutex::new(0),
            freed: Condvar::new(),
            max: max.max(1),
        }
    }

    fn acquire(slots: &Arc<Self>, deadline: Instant) -> Option<SlotGuard> {
        let mut used = lock(&slots.used);
        while *used >= slots.max {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            used = slots
                .freed
                .wait_timeout(used, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *used += 1;
        Some(SlotGuard(Arc::clone(slots)))
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        *lock(&self.0.used) -= 1;
        self.0.freed.notify_one();
    }
}

fn spawn_thread(name: &str, body: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(body)
        .map(|_| ())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
