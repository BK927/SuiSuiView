use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use serde::{Deserialize, Serialize};

/// How long a launch keeps trying to hand its file to the running instance
/// before it opens a window of its own. A primary that is still starting has
/// its first pipe instance up within milliseconds of winning the mutex; the
/// budget only runs out when that instance is hung or never started.
const FORWARD_BUDGET: Duration = Duration::from_secs(2);
/// Pause before probing again while no pipe instance exists yet.
const FORWARD_RETRY_DELAY: Duration = Duration::from_millis(15);
/// Longest single WaitNamedPipeW while every pipe instance is busy. The loop
/// re-checks the instance mutex between waits.
const FORWARD_BUSY_WAIT: Duration = Duration::from_millis(200);

type WakeCallback = Arc<dyn Fn() + Send + Sync + 'static>;

#[derive(Default)]
struct ListenerWake {
    callback: Mutex<Option<WakeCallback>>,
}

impl ListenerWake {
    fn set_callback(&self, callback: WakeCallback) {
        *self
            .callback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(callback);
    }

    fn notify(&self) {
        let callback = self
            .callback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(callback) = callback {
            callback();
        }
    }
}

pub(crate) struct IpcListener {
    receiver: Receiver<Option<PathBuf>>,
    wake: Arc<ListenerWake>,
    #[cfg(target_os = "windows")]
    stop: Option<ListenerStop>,
}

#[cfg(target_os = "windows")]
struct ListenerStop {
    pipe_name: String,
    running: Arc<std::sync::atomic::AtomicBool>,
    claim: InstanceClaim,
}

impl IpcListener {
    fn channel() -> (Self, Sender<Option<PathBuf>>, Weak<ListenerWake>) {
        let (sender, receiver) = crossbeam_channel::unbounded();
        let wake = Arc::new(ListenerWake::default());
        let weak_wake = Arc::downgrade(&wake);
        (
            Self {
                receiver,
                wake,
                #[cfg(target_os = "windows")]
                stop: None,
            },
            sender,
            weak_wake,
        )
    }

    /// Attach the UI wake-up after winit/egui has created its event loop.
    /// Requests can arrive before that point; if one is already queued, wake
    /// immediately after installing the callback so it is not left idle.
    pub(crate) fn set_wake_callback(&self, callback: impl Fn() + Send + Sync + 'static) {
        let callback: WakeCallback = Arc::new(callback);
        self.wake.set_callback(callback.clone());
        if !self.receiver.is_empty() {
            callback();
        }
    }

    pub(crate) fn try_recv(&self) -> Result<Option<PathBuf>, TryRecvError> {
        self.receiver.try_recv()
    }
}

#[cfg(target_os = "windows")]
impl Drop for IpcListener {
    fn drop(&mut self) {
        let Some(stop) = self.stop.take() else {
            return;
        };
        use std::sync::atomic::Ordering;
        // Give up the instance name before the pipe: a launch from here on
        // opens its own window instead of forwarding to a listener that is
        // about to stop.
        drop(stop.claim);
        stop.running.store(false, Ordering::Release);
        // Connect once to release a listener blocked in ConnectNamedPipe/ReadFile.
        // The byte is deliberately not valid JSON and is never delivered to the
        // app; the loop observes `running == false` before decoding it.
        let pipe_name = wide(&stop.pipe_name);
        if windows_pipe::send(&pipe_name, b"\0") == Err(SendFailure::Busy) {
            windows_pipe::wait(&pipe_name, FORWARD_BUSY_WAIT);
            let _ = windows_pipe::send(&pipe_name, b"\0");
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IpcRequest {
    pub path: Option<String>,
}

/// The pipe that carries open requests and the mutex that elects the launch
/// listening on it hash the same key, the profile's state path, so the
/// ZIP/MSI edition, the Store edition and each isolated profile keep separate
/// channels.
fn ipc_key_hash(key: &str) -> String {
    #[cfg(target_os = "windows")]
    let normalized = key.to_lowercase();
    #[cfg(not(target_os = "windows"))]
    let normalized = key;
    let hash = blake3::hash(normalized.as_bytes()).to_hex().to_string();
    hash[..16].to_owned()
}

fn pipe_name_for_key(key: &str) -> String {
    format!(r"\\.\pipe\SuiSuiView-{}", ipc_key_hash(key))
}

/// `Local\` is the session namespace: creating a name there needs no
/// privilege, and a user has one interactive session on client Windows.
/// Other users have other state paths, so other names.
fn mutex_name_for_key(key: &str) -> String {
    format!(r"Local\SuiSuiView-instance-{}", ipc_key_hash(key))
}

pub(crate) fn encode_request(path: Option<&Path>) -> Vec<u8> {
    serde_json::to_vec(&IpcRequest {
        path: path.map(|path| path.to_string_lossy().to_string()),
    })
    .unwrap_or_default()
}

pub(crate) fn decode_request(bytes: &[u8]) -> Option<IpcRequest> {
    serde_json::from_slice(bytes).ok()
}

/// What a launch with `single_instance` on does next.
pub(crate) enum Launch {
    /// The running instance accepted the request: exit without a window.
    Forwarded,
    /// Open a window and listen. The claim makes later launches forward
    /// here, so it has to live as long as the listener.
    Primary(InstanceClaim),
}

/// An open handle to the profile's instance mutex. The mutex is never owned
/// or waited on; only its name matters. While any handle is open the name
/// exists, and a launch that finds it existing forwards instead of opening a
/// window. Windows closes the handle when the process exits or crashes, so a
/// dead primary cannot keep the name and no launch ever blocks on it.
pub(crate) struct InstanceClaim {
    #[cfg(target_os = "windows")]
    _handle: Option<std::os::windows::io::OwnedHandle>,
}

impl InstanceClaim {
    /// Hold the name whether or not another process holds it too: a
    /// self-restart takes over from the instance it replaces, and turning the
    /// setting on makes this window the one later launches forward to.
    pub(crate) fn hold(ipc_key: &str) -> Self {
        #[cfg(target_os = "windows")]
        {
            Self {
                _handle: windows_mutex::create_or_open(&mutex_name_for_key(ipc_key))
                    .map(windows_mutex::Opened::into_handle),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = ipc_key;
            Self {}
        }
    }
}

/// Why one attempt to hand a request to the running instance failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendFailure {
    /// Every pipe instance is serving another launch.
    Busy,
    /// No pipe instance exists: the primary has not started listening yet.
    NotListening,
    /// Connected, but the write failed: the instance closed under us.
    Interrupted,
    /// Anything else (access denied, bad name): retrying will not help.
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForwardRetry {
    WaitForInstance(Duration),
    Sleep(Duration),
    GiveUp,
}

fn forward_retry(failure: SendFailure, elapsed: Duration, budget: Duration) -> ForwardRetry {
    let remaining = budget.saturating_sub(elapsed);
    if remaining.is_zero() {
        return ForwardRetry::GiveUp;
    }
    match failure {
        SendFailure::Busy => ForwardRetry::WaitForInstance(remaining.min(FORWARD_BUSY_WAIT)),
        SendFailure::NotListening | SendFailure::Interrupted => {
            ForwardRetry::Sleep(remaining.min(FORWARD_RETRY_DELAY))
        }
        SendFailure::Refused => ForwardRetry::GiveUp,
    }
}

#[cfg(target_os = "windows")]
fn open_failure(error: u32) -> SendFailure {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};
    match error {
        ERROR_PIPE_BUSY => SendFailure::Busy,
        ERROR_FILE_NOT_FOUND => SendFailure::NotListening,
        _ => SendFailure::Refused,
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn start_listener(ipc_key: &str, claim: InstanceClaim) -> IpcListener {
    use std::sync::atomic::AtomicBool;

    let pipe_name = pipe_name_for_key(ipc_key);
    let (mut listener, sender, wake) = IpcListener::channel();
    let running = Arc::new(AtomicBool::new(true));
    listener.stop = Some(ListenerStop {
        pipe_name: pipe_name.clone(),
        running: running.clone(),
        claim,
    });
    std::thread::Builder::new()
        .name("suisuiview-ipc".to_owned())
        .spawn(move || ipc_listener_loop(pipe_name, sender, wake, running))
        .ok();
    listener
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn start_listener(_ipc_key: &str, _claim: InstanceClaim) -> IpcListener {
    let (listener, _sender, _wake) = IpcListener::channel();
    listener
}

#[cfg(target_os = "windows")]
pub(crate) fn forward_or_claim(ipc_key: &str, path: Option<&Path>) -> Launch {
    forward_or_claim_within(ipc_key, path, FORWARD_BUDGET)
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn forward_or_claim(_ipc_key: &str, _path: Option<&Path>) -> Launch {
    Launch::Primary(InstanceClaim {})
}

/// The launch that creates the instance mutex is the primary; every other
/// launch forwards. Creating the mutex is atomic, so a burst of launches (ten
/// files opened from Explorer at once) elects exactly one primary even before
/// it has a pipe up. A forwarding launch retries while the pipe is missing or
/// busy and re-checks the mutex each time, so it takes over if the primary
/// exits first.
#[cfg(target_os = "windows")]
fn forward_or_claim_within(ipc_key: &str, path: Option<&Path>, budget: Duration) -> Launch {
    let mutex_name = mutex_name_for_key(ipc_key);
    let pipe_name = wide(&pipe_name_for_key(ipc_key));
    let request = encode_request(path);
    let started = std::time::Instant::now();
    loop {
        match windows_mutex::create_or_open(&mutex_name) {
            Some(windows_mutex::Opened::Created(handle)) => {
                return Launch::Primary(InstanceClaim {
                    _handle: Some(handle),
                });
            }
            // Close at once: a forwarding launch must not keep the name alive
            // once the primary is gone.
            Some(windows_mutex::Opened::Existing(handle)) => drop(handle),
            // Windows refused the name (e.g. an elevated instance created it):
            // the pipe alone decides, as it did before the mutex.
            None => {}
        }
        let failure = match windows_pipe::send(&pipe_name, &request) {
            Ok(()) => return Launch::Forwarded,
            Err(failure) => failure,
        };
        match forward_retry(failure, started.elapsed(), budget) {
            ForwardRetry::WaitForInstance(timeout) => windows_pipe::wait(&pipe_name, timeout),
            ForwardRetry::Sleep(delay) => std::thread::sleep(delay),
            // The primary cannot be reached: open a window rather than lose
            // the file.
            ForwardRetry::GiveUp => return Launch::Primary(InstanceClaim::hold(ipc_key)),
        }
    }
}

#[cfg(target_os = "windows")]
fn ipc_listener_loop(
    pipe_name: String,
    sender: Sender<Option<PathBuf>>,
    wake: Weak<ListenerWake>,
    running: Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;

    let pipe_name = wide(&pipe_name);
    let mut listening: Option<windows_pipe::ServerInstance> = None;
    while running.load(Ordering::Acquire) {
        let Some(instance) = listening
            .take()
            .or_else(|| windows_pipe::ServerInstance::create(&pipe_name))
        else {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        };
        let connected = instance.accept();
        // Put up the next instance before serving this one. Without it the
        // pipe name stops existing until the loop comes around, and a launch
        // probing in that moment gets ERROR_FILE_NOT_FOUND.
        listening = windows_pipe::ServerInstance::create(&pipe_name);
        if !connected {
            drop(instance);
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let bytes = instance.read_message();
        drop(instance);
        if !running.load(Ordering::Acquire) {
            break;
        }
        let Some(request) = bytes.as_deref().and_then(decode_request) else {
            continue;
        };
        if !enqueue_request(&sender, &wake, request.path.map(PathBuf::from)) {
            break;
        }
    }
}

fn enqueue_request(
    sender: &Sender<Option<PathBuf>>,
    wake: &Weak<ListenerWake>,
    request: Option<PathBuf>,
) -> bool {
    if sender.send(request).is_err() {
        return false;
    }
    if let Some(wake) = wake.upgrade() {
        wake.notify();
    }
    true
}

#[cfg(target_os = "windows")]
fn wide(text: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(target_os = "windows")]
mod windows_mutex {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::ptr;

    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    pub(super) enum Opened {
        /// This call created the name: the caller is the primary.
        Created(OwnedHandle),
        /// Another process holds the name.
        Existing(OwnedHandle),
    }

    impl Opened {
        pub(super) fn into_handle(self) -> OwnedHandle {
            match self {
                Self::Created(handle) | Self::Existing(handle) => handle,
            }
        }
    }

    /// Create the named mutex, or open it if it exists. Windows serialises
    /// this, so of any number of concurrent callers exactly one gets
    /// `Created`. `None` when Windows refuses the name, e.g. one an elevated
    /// process created.
    pub(super) fn create_or_open(name: &str) -> Option<Opened> {
        let name = super::wide(name);
        // Not initially owned: only the name's existence matters, and
        // ownership would tie it to the creating thread.
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        // SAFETY: CreateMutexW returned a valid handle that nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        Some(if existed {
            Opened::Existing(handle)
        } else {
            Opened::Created(handle)
        })
    }
}

#[cfg(target_os = "windows")]
mod windows_pipe {
    use std::ptr;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, OPEN_EXISTING,
        PIPE_ACCESS_INBOUND,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW,
        PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    use super::SendFailure;

    const PIPE_BUFFER_SIZE: u32 = 64 * 1024;

    /// One attempt: connect, write the whole request, close. `pipe_name` is
    /// NUL-terminated UTF-16.
    pub(super) fn send(pipe_name: &[u16], bytes: &[u8]) -> Result<(), SendFailure> {
        let handle = unsafe {
            CreateFileW(
                pipe_name.as_ptr(),
                FILE_GENERIC_WRITE,
                0,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(super::open_failure(unsafe { GetLastError() }));
        }
        let ok = write_all(handle, bytes);
        unsafe {
            CloseHandle(handle);
        }
        if ok {
            Ok(())
        } else {
            Err(SendFailure::Interrupted)
        }
    }

    /// Wait until a pipe instance is free to connect to, or `timeout` passes.
    /// Returns at once when no instance exists.
    pub(super) fn wait(pipe_name: &[u16], timeout: Duration) {
        let timeout_ms = u32::try_from(timeout.as_millis())
            .unwrap_or(u32::MAX)
            .max(1);
        unsafe {
            WaitNamedPipeW(pipe_name.as_ptr(), timeout_ms);
        }
    }

    /// One server end of the pipe, disconnected and closed on drop.
    pub(super) struct ServerInstance(HANDLE);

    impl ServerInstance {
        pub(super) fn create(pipe_name: &[u16]) -> Option<Self> {
            let handle = unsafe {
                CreateNamedPipeW(
                    pipe_name.as_ptr(),
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_MESSAGE
                        | PIPE_READMODE_MESSAGE
                        | PIPE_WAIT
                        | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    PIPE_BUFFER_SIZE,
                    PIPE_BUFFER_SIZE,
                    0,
                    ptr::null_mut(),
                )
            };
            (handle != INVALID_HANDLE_VALUE).then_some(Self(handle))
        }

        /// Block until a client connects. A client that connected, wrote and
        /// closed before this call left its message to read; Windows reports
        /// it as ERROR_PIPE_CONNECTED, or ERROR_NO_DATA once it has closed.
        pub(super) fn accept(&self) -> bool {
            let connected = unsafe { ConnectNamedPipe(self.0, ptr::null_mut()) } != 0;
            connected
                || matches!(
                    unsafe { GetLastError() },
                    ERROR_PIPE_CONNECTED | ERROR_NO_DATA
                )
        }

        pub(super) fn read_message(&self) -> Option<Vec<u8>> {
            let mut buffer = vec![0_u8; PIPE_BUFFER_SIZE as usize];
            let mut read = 0_u32;
            let ok = unsafe {
                ReadFile(
                    self.0,
                    buffer.as_mut_ptr().cast(),
                    PIPE_BUFFER_SIZE,
                    &mut read,
                    ptr::null_mut(),
                )
            } != 0;
            if !ok || read == 0 {
                return None;
            }
            buffer.truncate(read as usize);
            Some(buffer)
        }
    }

    impl Drop for ServerInstance {
        fn drop(&mut self) {
            unsafe {
                DisconnectNamedPipe(self.0);
                CloseHandle(self.0);
            }
        }
    }

    fn write_all(handle: HANDLE, mut bytes: &[u8]) -> bool {
        while !bytes.is_empty() {
            let chunk_len = bytes.len().min(PIPE_BUFFER_SIZE as usize);
            let mut written = 0_u32;
            let ok = unsafe {
                WriteFile(
                    handle,
                    bytes.as_ptr().cast(),
                    chunk_len as u32,
                    &mut written,
                    ptr::null_mut(),
                )
            } != 0;
            if !ok || written == 0 {
                return false;
            }
            bytes = &bytes[written as usize..];
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        decode_request, encode_request, enqueue_request, forward_retry, mutex_name_for_key,
        pipe_name_for_key, ForwardRetry, IpcListener, SendFailure, FORWARD_BUSY_WAIT,
        FORWARD_RETRY_DELAY,
    };
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn ipc_request_round_trips_path() {
        let encoded = encode_request(Some(Path::new(r"C:\images\a.png")));
        let decoded = decode_request(&encoded).unwrap();

        assert_eq!(decoded.path.as_deref(), Some(r"C:\images\a.png"));
    }

    #[test]
    fn pipe_name_hash_is_stable_and_namespaced() {
        let first = pipe_name_for_key(r"C:\Users\me\AppData\Local\SuiSuiView\state.json");
        let second = pipe_name_for_key(r"C:\Users\me\AppData\Local\SuiSuiView\state.json");

        assert_eq!(first, second);
        assert!(first.starts_with(r"\\.\pipe\SuiSuiView-"));
        assert_ne!(first, pipe_name_for_key("other"));
    }

    #[test]
    fn isolated_profile_state_paths_use_independent_ipc_namespaces() {
        let personal = pipe_name_for_key(r"C:\Users\me\AppData\Local\SuiSuiView\state.json");
        let profile_a = pipe_name_for_key(r"C:\test-profiles\a\state.json");
        let profile_b = pipe_name_for_key(r"C:\test-profiles\b\state.json");
        assert_ne!(profile_a, personal);
        assert_ne!(profile_b, personal);
        assert_ne!(profile_a, profile_b);
    }

    #[test]
    fn instance_mutex_is_named_from_the_same_key_as_the_pipe() {
        let personal = r"C:\Users\me\AppData\Local\SuiSuiView\state.json";
        let isolated = r"C:\test-profiles\a\state.json";
        let pipe = pipe_name_for_key(personal);
        let mutex = mutex_name_for_key(personal);

        assert!(mutex.starts_with(r"Local\SuiSuiView-instance-"));
        assert_eq!(pipe.rsplit('-').next(), mutex.rsplit('-').next());
        assert_eq!(mutex, mutex_name_for_key(personal));
        assert_ne!(mutex, mutex_name_for_key(isolated));
        assert_eq!(
            mutex_name_for_key(isolated).rsplit('-').next(),
            pipe_name_for_key(isolated).rsplit('-').next()
        );
    }

    #[test]
    fn forward_retry_waits_out_a_busy_or_missing_pipe_within_the_budget() {
        let budget = Duration::from_secs(2);
        assert_eq!(
            forward_retry(SendFailure::Busy, Duration::ZERO, budget),
            ForwardRetry::WaitForInstance(FORWARD_BUSY_WAIT)
        );
        assert_eq!(
            forward_retry(SendFailure::NotListening, Duration::ZERO, budget),
            ForwardRetry::Sleep(FORWARD_RETRY_DELAY)
        );
        assert_eq!(
            forward_retry(SendFailure::Interrupted, Duration::ZERO, budget),
            ForwardRetry::Sleep(FORWARD_RETRY_DELAY)
        );
        // Waits never run past the budget.
        assert_eq!(
            forward_retry(SendFailure::Busy, Duration::from_millis(1950), budget),
            ForwardRetry::WaitForInstance(Duration::from_millis(50))
        );
        assert_eq!(
            forward_retry(
                SendFailure::NotListening,
                Duration::from_millis(1995),
                budget
            ),
            ForwardRetry::Sleep(Duration::from_millis(5))
        );
        // A refusal is final, and so is a spent budget.
        assert_eq!(
            forward_retry(SendFailure::Refused, Duration::ZERO, budget),
            ForwardRetry::GiveUp
        );
        for failure in [
            SendFailure::Busy,
            SendFailure::NotListening,
            SendFailure::Interrupted,
            SendFailure::Refused,
        ] {
            assert_eq!(forward_retry(failure, budget, budget), ForwardRetry::GiveUp);
            assert_eq!(
                forward_retry(failure, budget * 2, budget),
                ForwardRetry::GiveUp
            );
        }
    }

    #[test]
    fn queued_request_wakes_when_callback_is_attached_late() {
        let (listener, sender, wake) = IpcListener::channel();
        assert!(enqueue_request(
            &sender,
            &wake,
            Some(PathBuf::from("first.cbz"))
        ));

        let wake_count = Arc::new(AtomicUsize::new(0));
        let callback_count = wake_count.clone();
        listener.set_wake_callback(move || {
            callback_count.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(wake_count.load(Ordering::Relaxed), 1);

        assert!(enqueue_request(&sender, &wake, None));
        assert_eq!(wake_count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn no_path_request_does_not_discard_neighboring_file_requests() {
        let (listener, sender, wake) = IpcListener::channel();
        let first = PathBuf::from("first.cbz");
        let second = PathBuf::from("second.cbz");
        assert!(enqueue_request(&sender, &wake, Some(first.clone())));
        assert!(enqueue_request(&sender, &wake, None));
        assert!(enqueue_request(&sender, &wake, Some(second.clone())));

        assert_eq!(listener.try_recv().unwrap(), Some(first));
        assert_eq!(listener.try_recv().unwrap(), None);
        assert_eq!(listener.try_recv().unwrap(), Some(second));
        assert!(listener.try_recv().is_err());
    }

    #[cfg(target_os = "windows")]
    mod windows {
        use super::super::{
            forward_or_claim_within, open_failure, start_listener, wide, windows_mutex,
            windows_pipe, InstanceClaim, Launch, SendFailure,
        };
        use std::collections::HashSet;
        use std::path::PathBuf;
        use std::time::{Duration, Instant};

        /// A state path no other test or app instance uses.
        fn unique_key(label: &str) -> String {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            format!(
                r"C:\suisuiview-ipc-test\{label}-{}-{nanos}\state.json",
                std::process::id()
            )
        }

        #[test]
        fn pipe_open_errors_map_to_retry_reasons() {
            use windows_sys::Win32::Foundation::{
                ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY,
            };
            assert_eq!(open_failure(ERROR_PIPE_BUSY), SendFailure::Busy);
            assert_eq!(
                open_failure(ERROR_FILE_NOT_FOUND),
                SendFailure::NotListening
            );
            assert_eq!(open_failure(ERROR_ACCESS_DENIED), SendFailure::Refused);
        }

        #[test]
        fn first_creator_is_primary_until_every_handle_closes() {
            let name = super::super::mutex_name_for_key(&unique_key("mutex"));
            let first = windows_mutex::create_or_open(&name).unwrap();
            assert!(matches!(first, windows_mutex::Opened::Created(_)));
            let second = windows_mutex::create_or_open(&name).unwrap();
            assert!(matches!(second, windows_mutex::Opened::Existing(_)));
            drop(second);
            assert!(matches!(
                windows_mutex::create_or_open(&name),
                Some(windows_mutex::Opened::Existing(_))
            ));
            // Windows closes a crashed primary's handle the same way.
            drop(first);
            assert!(matches!(
                windows_mutex::create_or_open(&name),
                Some(windows_mutex::Opened::Created(_))
            ));
        }

        #[test]
        fn a_message_written_before_the_listener_accepts_is_still_read() {
            let pipe_name = wide(&super::super::pipe_name_for_key(&unique_key("early")));
            let server = windows_pipe::ServerInstance::create(&pipe_name).unwrap();
            // Connect, write and close before the server calls ConnectNamedPipe,
            // as a launch does while the listener serves the previous one.
            windows_pipe::send(&pipe_name, b"early").unwrap();
            assert!(server.accept());
            assert_eq!(server.read_message().as_deref(), Some(&b"early"[..]));
        }

        #[test]
        fn a_running_listener_never_leaves_the_pipe_name_missing() {
            const SENDERS: usize = 8;
            const SENDS: usize = 40;
            let key = unique_key("gapless");
            let _listener = start_listener(&key, InstanceClaim::hold(&key));
            let pipe_name = wide(&super::super::pipe_name_for_key(&key));
            let request = super::super::encode_request(None);
            let deadline = Instant::now() + Duration::from_secs(5);
            while windows_pipe::send(&pipe_name, &request).is_err() {
                assert!(Instant::now() < deadline, "the listener never came up");
                std::thread::sleep(Duration::from_millis(5));
            }

            let senders: Vec<_> = (0..SENDERS)
                .map(|_| {
                    let pipe_name = pipe_name.clone();
                    let request = request.clone();
                    std::thread::spawn(move || {
                        let mut missing = 0;
                        for _ in 0..SENDS {
                            loop {
                                match windows_pipe::send(&pipe_name, &request) {
                                    Ok(()) => break,
                                    Err(SendFailure::Busy) => {
                                        windows_pipe::wait(&pipe_name, Duration::from_millis(200))
                                    }
                                    Err(SendFailure::NotListening) => missing += 1,
                                    Err(other) => panic!("send failed: {other:?}"),
                                }
                            }
                        }
                        missing
                    })
                })
                .collect();
            let missing: usize = senders
                .into_iter()
                .map(|sender| sender.join().unwrap())
                .sum();
            // Busy is fine (the launch waits); a missing name is what used to
            // make a launch open its own window.
            assert_eq!(missing, 0);
        }

        #[test]
        fn a_burst_of_launches_reaches_the_one_primary() {
            const LAUNCHES: usize = 16;
            let key = unique_key("burst");
            let Launch::Primary(claim) =
                forward_or_claim_within(&key, None, Duration::from_secs(5))
            else {
                panic!("nothing else holds this profile, so the first launch is primary");
            };
            // Start the launches before the primary listens, as Explorer does.
            let launches: Vec<_> = (0..LAUNCHES)
                .map(|index| {
                    let key = key.clone();
                    std::thread::spawn(move || {
                        let path = PathBuf::from(format!("{index}.png"));
                        matches!(
                            forward_or_claim_within(&key, Some(&path), Duration::from_secs(5)),
                            Launch::Forwarded
                        )
                    })
                })
                .collect();
            std::thread::sleep(Duration::from_millis(50));
            let listener = start_listener(&key, claim);
            for launch in launches {
                assert!(launch.join().unwrap(), "every launch must forward");
            }

            let mut received = HashSet::new();
            let deadline = Instant::now() + Duration::from_secs(5);
            while received.len() < LAUNCHES && Instant::now() < deadline {
                match listener.try_recv() {
                    Ok(path) => {
                        received.insert(path.expect("each launch sent a path"));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
            let expected: HashSet<_> = (0..LAUNCHES)
                .map(|index| PathBuf::from(format!("{index}.png")))
                .collect();
            assert_eq!(received, expected);
        }

        #[test]
        fn a_launch_takes_over_when_the_primary_exits_before_listening() {
            let key = unique_key("handover");
            let primary = InstanceClaim::hold(&key);
            let waiter_key = key.clone();
            let started = Instant::now();
            let waiter = std::thread::spawn(move || {
                forward_or_claim_within(&waiter_key, None, Duration::from_secs(5))
            });
            std::thread::sleep(Duration::from_millis(50));
            drop(primary);
            assert!(matches!(waiter.join().unwrap(), Launch::Primary(_)));
            // It won the freed name; it did not sit out the budget.
            assert!(started.elapsed() < Duration::from_secs(2));
        }

        #[test]
        fn an_unreachable_primary_does_not_cost_the_launch_its_file() {
            let key = unique_key("unreachable");
            // Holds the name but never listens, like a hung primary.
            let _primary = InstanceClaim::hold(&key);
            let budget = Duration::from_millis(150);
            let started = Instant::now();
            assert!(matches!(
                forward_or_claim_within(&key, None, budget),
                Launch::Primary(_)
            ));
            assert!(started.elapsed() >= budget);
        }
    }
}
