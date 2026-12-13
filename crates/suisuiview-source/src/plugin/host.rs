//! Lifecycle of one plugin: lazy start and handshake, restart with backoff
//! after failures, idle stop and orderly shutdown.
//!
//! Status queries (`status`, `handshake`, `stderr_tail`, `notify`) only take
//! a short lock and are safe from the UI thread. `request`, `stop` and
//! `shutdown` block and must run on a worker or background thread.

use super::connection::{Connection, ConnectionLimits, PendingCall, StderrTail};
use super::protocol::{method, InitializeParams, InitializeResult, RpcError};
use super::transport::Launcher;
use super::{protocol_major, PROTOCOL_MAJOR};
use serde_json::Value;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub handshake_timeout: Duration,
    /// Time the plugin gets to answer `shutdown` and exit before it is killed.
    pub shutdown_grace: Duration,
    pub max_in_flight: usize,
    pub max_attachment_bytes: usize,
    /// Delay before the first restart; it doubles per consecutive failure.
    pub restart_backoff: Duration,
    pub max_restart_backoff: Duration,
    /// Consecutive failures (spawn errors, failed handshakes, crashes) that
    /// disable the plugin for the rest of the session.
    pub max_failures: u32,
    pub stderr_tail_bytes: usize,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(10),
            shutdown_grace: Duration::from_secs(2),
            max_in_flight: 8,
            max_attachment_bytes: crate::source::MAX_SOURCE_PAGE_BYTES as usize,
            restart_backoff: Duration::from_secs(1),
            max_restart_backoff: Duration::from_secs(30),
            max_failures: 3,
            stderr_tail_bytes: 64 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginError {
    Spawn(String),
    Handshake(String),
    Incompatible {
        protocol: String,
    },
    /// Too many consecutive failures; the plugin stays off for this session.
    Disabled,
    Backoff {
        retry_in: Duration,
    },
    Timeout,
    /// The process exited or closed its output while the call was pending.
    Crashed,
    /// The plugin broke the wire format; its process was killed.
    Protocol(String),
    /// A well-formed reply whose result has the wrong shape. The process
    /// keeps running.
    InvalidResult(String),
    Remote(RpcError),
    /// The host was shut down, or the process was stopped on purpose.
    Stopped,
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(reason) => write!(formatter, "could not start the plugin: {reason}"),
            Self::Handshake(reason) => write!(formatter, "plugin handshake failed: {reason}"),
            Self::Incompatible { protocol } => {
                write!(
                    formatter,
                    "plugin speaks protocol {protocol}, host speaks {PROTOCOL_MAJOR}"
                )
            }
            Self::Disabled => formatter.write_str("plugin disabled after repeated failures"),
            Self::Backoff { retry_in } => {
                write!(formatter, "plugin restarts in {} ms", retry_in.as_millis())
            }
            Self::Timeout => formatter.write_str("plugin did not answer in time"),
            Self::Crashed => formatter.write_str("plugin exited unexpectedly"),
            Self::Protocol(reason) => write!(formatter, "plugin protocol error: {reason}"),
            Self::InvalidResult(reason) => write!(formatter, "plugin returned {reason}"),
            Self::Remote(error) => match &error.user_message {
                Some(message) => formatter.write_str(message),
                None => write!(formatter, "plugin error {}: {}", error.code, error.message),
            },
            Self::Stopped => formatter.write_str("plugin was stopped"),
        }
    }
}

impl std::error::Error for PluginError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub result: Value,
    pub attachment: Option<Attachment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginStatus {
    NotRunning,
    Running,
    Backoff,
    Disabled,
    Stopped,
}

pub struct PluginHost {
    launcher: Box<dyn Launcher>,
    initialize_params: InitializeParams,
    config: HostConfig,
    /// Serializes starts so concurrent callers share one process. Status
    /// queries never take it.
    start_lock: Mutex<()>,
    state: Mutex<HostState>,
    state_changed: Condvar,
    stderr_tail: Arc<Mutex<StderrTail>>,
}

#[derive(Default)]
struct HostState {
    connection: Option<Arc<Connection>>,
    /// Successful launches so far. Plugin-side state (book keys) belongs to
    /// one generation and is meaningless in the next.
    generation: u64,
    /// Bumped by every intentional stop so a launch that was already in flight
    /// does not install a stale connection after `stop` returned.
    stop_generation: u64,
    handshake: Option<InitializeResult>,
    failures: u32,
    retry_at: Option<Instant>,
    disabled: bool,
    stopped: bool,
}

impl PluginHost {
    pub fn new(
        launcher: Box<dyn Launcher>,
        mut initialize_params: InitializeParams,
        config: HostConfig,
    ) -> Self {
        initialize_params.max_attachment_bytes = config.max_attachment_bytes as u64;
        Self {
            launcher,
            initialize_params,
            stderr_tail: Arc::new(Mutex::new(StderrTail::new(config.stderr_tail_bytes))),
            config,
            start_lock: Mutex::new(()),
            state: Mutex::new(HostState::default()),
            state_changed: Condvar::new(),
        }
    }

    /// Send a request and block until the reply, an error or the deadline.
    /// Starts the plugin if it is not running.
    pub fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Reply, PluginError> {
        let deadline = Instant::now() + timeout;
        // One retry covers a connection that an idle stop closed between
        // being handed out and receiving this request.
        for attempt in 0..2 {
            let connection = self.connection(deadline)?;
            if Instant::now() >= deadline {
                return Err(PluginError::Timeout);
            }
            let result = connection
                .start_request(method, params.clone(), deadline)
                .and_then(PendingCall::wait);
            let retry =
                attempt == 0 && result == Err(PluginError::Stopped) && !lock(&self.state).stopped;
            if !retry {
                return result;
            }
        }
        Err(PluginError::Stopped)
    }

    /// Start the plugin if needed and return its handshake.
    pub fn start(&self) -> Result<InitializeResult, PluginError> {
        let deadline = Instant::now() + self.config.handshake_timeout;
        self.connection(deadline)?;
        self.handshake().ok_or(PluginError::Stopped)
    }

    /// Send a notification to a running plugin. Never starts the plugin and
    /// never blocks; returns false when the notification was not queued.
    pub fn notify(&self, method: &str, params: Value) -> bool {
        let connection = lock(&self.state).connection.clone();
        connection
            .is_some_and(|connection| connection.is_alive() && connection.notify(method, params))
    }

    pub fn status(&self) -> PluginStatus {
        let state = lock(&self.state);
        if state.stopped {
            PluginStatus::Stopped
        } else if state.disabled {
            PluginStatus::Disabled
        } else if state
            .connection
            .as_ref()
            .is_some_and(|connection| connection.is_alive())
        {
            PluginStatus::Running
        } else if state
            .retry_at
            .is_some_and(|retry_at| retry_at > Instant::now())
        {
            PluginStatus::Backoff
        } else {
            PluginStatus::NotRunning
        }
    }

    /// The `initialize` result of the running process.
    pub fn handshake(&self) -> Option<InitializeResult> {
        lock(&self.state).handshake.clone()
    }

    /// Number of successful launches. It changes whenever the plugin process
    /// was replaced, which invalidates the plugin's own handles.
    pub fn generation(&self) -> u64 {
        lock(&self.state).generation
    }

    /// Whether any non-whitespace stderr output is currently buffered in memory.
    pub fn has_stderr(&self) -> bool {
        lock(&self.stderr_tail).has_visible_text()
    }

    /// Recent stderr output, kept across restarts and never written to disk.
    pub fn stderr_tail(&self) -> String {
        lock(&self.stderr_tail).text()
    }

    /// Fast, UI-safe check whether a live process has been idle for `idle_for`.
    pub fn is_idle_for(&self, idle_for: Duration) -> bool {
        let state = lock(&self.state);
        state
            .connection
            .as_ref()
            .is_some_and(|connection| connection.is_alive() && connection.is_idle_for(idle_for))
    }

    /// Stop the process if it has no calls in flight and has been quiet for
    /// `idle_for`. The next request starts it again; this is not a failure.
    pub fn stop_if_idle(&self, idle_for: Duration) -> bool {
        let connection = {
            let mut state = lock(&self.state);
            match &state.connection {
                Some(connection) if connection.is_alive() && connection.is_idle_for(idle_for) => {
                    state.stop_generation = state.stop_generation.wrapping_add(1);
                    state.handshake = None;
                    state.connection.take()
                }
                _ => None,
            }
        };
        match connection {
            Some(connection) => {
                connection.stop(self.config.shutdown_grace);
                true
            }
            None => false,
        }
    }

    /// Stop the process in an orderly way, for example after a settings
    /// change. The next request starts it again.
    pub fn stop(&self) {
        let connection = {
            let mut state = lock(&self.state);
            state.stop_generation = state.stop_generation.wrapping_add(1);
            state.handshake = None;
            state.connection.take()
        };
        if let Some(connection) = connection {
            connection.stop(self.config.shutdown_grace);
        }
    }

    /// Stop the process and refuse all later requests (app exit).
    pub fn shutdown(&self) {
        {
            let mut state = lock(&self.state);
            state.stopped = true;
            state.stop_generation = state.stop_generation.wrapping_add(1);
        }
        self.state_changed.notify_all();
        self.stop();
    }

    fn wait_backoff(&self, deadline: Instant) -> Result<(), PluginError> {
        let mut state = lock(&self.state);
        loop {
            if state.stopped {
                return Err(PluginError::Stopped);
            }
            if state.disabled {
                return Err(PluginError::Disabled);
            }
            let Some(retry_at) = state.retry_at else {
                return Ok(());
            };
            let now = Instant::now();
            if retry_at <= now {
                return Ok(());
            }
            if retry_at >= deadline {
                return Err(PluginError::Backoff {
                    retry_in: retry_at - now,
                });
            }
            let (guard, _) = self
                .state_changed
                .wait_timeout(state, retry_at - now)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
        }
    }

    fn connection(&self, deadline: Instant) -> Result<Arc<Connection>, PluginError> {
        loop {
            if let Some(connection) = self.live_connection()? {
                return Ok(connection);
            }
            // Wait out any restart backoff without holding `start_lock`, so
            // short-deadline callers fail fast with `Backoff` instead of
            // blocking behind another caller's longer sleep.
            self.wait_backoff(deadline)?;
            let _start = lock(&self.start_lock);
            if let Some(connection) = self.live_connection()? {
                return Ok(connection);
            }
            let stop_generation = {
                let state = lock(&self.state);
                if state.stopped {
                    return Err(PluginError::Stopped);
                }
                if state.disabled {
                    return Err(PluginError::Disabled);
                }
                if state
                    .retry_at
                    .is_some_and(|retry_at| retry_at > Instant::now())
                {
                    continue;
                }
                state.stop_generation
            };

            let launched = self.launch();
            let mut state = lock(&self.state);
            return match launched {
                Ok((connection, handshake)) => {
                    if state.stopped || state.stop_generation != stop_generation {
                        drop(state);
                        connection.terminate();
                        return Err(PluginError::Stopped);
                    }
                    state.connection = Some(Arc::clone(&connection));
                    state.generation += 1;
                    state.handshake = Some(handshake);
                    state.retry_at = None;
                    drop(state);
                    self.state_changed.notify_all();
                    Ok(connection)
                }
                Err(error) => {
                    if matches!(error, PluginError::Incompatible { .. }) {
                        // Restarting cannot fix a version mismatch.
                        state.disabled = true;
                    } else {
                        self.record_failure(&mut state);
                    }
                    drop(state);
                    self.state_changed.notify_all();
                    Err(error)
                }
            };
        }
    }

    /// The current connection if it is alive. A dead connection is retired
    /// here: a crash counts as a failure, an intentional stop does not, and a
    /// connection that served a request resets the consecutive count first.
    fn live_connection(&self) -> Result<Option<Arc<Connection>>, PluginError> {
        let mut state = lock(&self.state);
        if state.stopped {
            return Err(PluginError::Stopped);
        }
        let Some(connection) = state.connection.as_ref() else {
            return Ok(None);
        };
        if connection.is_alive() {
            return Ok(Some(Arc::clone(connection)));
        }
        let dead = state.connection.take().expect("checked above");
        state.handshake = None;
        if !dead.stopped_intentionally() {
            if dead.served_ok() {
                state.failures = 0;
            }
            self.record_failure(&mut state);
        }
        drop(state);
        dead.kill();
        Ok(None)
    }

    fn record_failure(&self, state: &mut HostState) {
        state.failures += 1;
        if state.failures >= self.config.max_failures {
            state.disabled = true;
            state.retry_at = None;
            return;
        }
        let doublings = (state.failures - 1).min(16);
        let delay = self
            .config
            .restart_backoff
            .saturating_mul(1 << doublings)
            .min(self.config.max_restart_backoff);
        state.retry_at = Some(Instant::now() + delay);
    }

    fn launch(&self) -> Result<(Arc<Connection>, InitializeResult), PluginError> {
        let launched = self
            .launcher
            .launch()
            .map_err(|error| PluginError::Spawn(error.to_string()))?;
        let limits = ConnectionLimits {
            max_in_flight: self.config.max_in_flight,
            max_attachment_bytes: self.config.max_attachment_bytes,
        };
        let connection = Connection::open(launched, &limits, Arc::clone(&self.stderr_tail))?;
        match self.initialize(&connection) {
            Ok(handshake) => Ok((connection, handshake)),
            Err(error) => {
                connection.terminate();
                Err(error)
            }
        }
    }

    fn initialize(&self, connection: &Arc<Connection>) -> Result<InitializeResult, PluginError> {
        let deadline = Instant::now() + self.config.handshake_timeout;
        let params = serde_json::to_value(&self.initialize_params)
            .expect("initialize params always serialize");
        let reply = connection
            .start_request(method::INITIALIZE, params, deadline)
            .and_then(PendingCall::wait_unrecorded)
            .map_err(|error| match error {
                PluginError::Timeout => {
                    PluginError::Handshake("no initialize reply before the deadline".into())
                }
                PluginError::Crashed | PluginError::Stopped => {
                    PluginError::Handshake("the plugin exited during initialize".into())
                }
                other => other,
            })?;
        let handshake: InitializeResult =
            serde_json::from_value(reply.result).map_err(|error| {
                PluginError::Handshake(format!("invalid initialize result: {error}"))
            })?;
        if protocol_major(&handshake.protocol) != Some(PROTOCOL_MAJOR) {
            return Err(PluginError::Incompatible {
                protocol: handshake.protocol,
            });
        }
        Ok(handshake)
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        // Never wait here: dropping may happen on the UI thread. Callers that
        // want an orderly exit call `shutdown` first.
        let connection = lock(&self.state).connection.take();
        if let Some(connection) = connection {
            connection.terminate();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
