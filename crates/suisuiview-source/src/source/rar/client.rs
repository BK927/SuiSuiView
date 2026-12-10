//! One worker process and the requests to it.
//!
//! The worker runs at Low integrity, so a parser compromised by a crafted
//! archive cannot write the user's files or registry (it still reads books
//! by path), and in a Job Object that kills it with its handle, caps its
//! memory and lets it start nothing else. A reader thread turns its stdout
//! into frames; requests wait for each frame with a timeout that only long
//! silence trips, since the worker reports progress while it decodes. Any
//! failure of the process (exit, crash, silence, a malformed frame) ends the
//! client; the stream starts a new one for the next request.

use super::wire::{self, ArchiveInfo, EntryInfo, ErrorCode, Request, Response};
#[cfg(not(windows))]
use crate::plugin::transport::launch_contained;
use crate::plugin::transport::{LaunchedPlugin, Launcher, PluginProcess, ProcessLimits};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::time::Duration;

/// File name of the worker, beside the viewer's executable.
pub const WORKER_EXE: &str = "suisuiview-archive-worker.exe";

/// Longest silence from a working worker. It reports progress at least
/// every quarter second while decoding, so this only trips on a hang (or a
/// first start that the system holds up for this long).
pub(super) const SILENCE_TIMEOUT: Duration = Duration::from_secs(10);

/// The worker's committed-memory cap. RAR 3/4 PPMd models reach 256 MiB and
/// RAR5 windows 64 MiB (twice, with filters); data streams out in 1 MiB
/// chunks, so a legitimate archive stays well inside.
const WORKER_MEMORY_LIMIT: usize = 512 * 1024 * 1024;

/// Frames buffered between the reader thread and a request.
const FRAME_QUEUE: usize = 8;

/// Starts the real worker executable.
pub(super) struct WorkerLauncher {
    pub program: PathBuf,
}

/// The worker's Job Object limits.
const WORKER_LIMITS: ProcessLimits = ProcessLimits {
    memory: Some(WORKER_MEMORY_LIMIT),
    single_process: true,
    fail_fast: true,
};

impl Launcher for WorkerLauncher {
    /// On Windows the worker only ever starts at Low integrity: if Windows
    /// refuses the lowered token, the open fails with that reason instead of
    /// running the parser with the user's full rights.
    #[cfg(windows)]
    fn launch(&self) -> io::Result<LaunchedPlugin> {
        crate::plugin::transport::launch_low_integrity(
            &self.program,
            &[],
            self.program.parent(),
            WORKER_LIMITS,
        )
    }

    #[cfg(not(windows))]
    fn launch(&self) -> io::Result<LaunchedPlugin> {
        let mut command = Command::new(&self.program);
        command.stderr(Stdio::null());
        if let Some(dir) = self.program.parent() {
            command.current_dir(dir);
        }
        launch_contained(&mut command, WORKER_LIMITS)
    }
}

/// The worker next to this executable. Test binaries run from Cargo's
/// `deps` folder, one level below the built binaries.
pub fn default_worker_path() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let beside = exe_dir.join(WORKER_EXE);
    if !beside.is_file() && exe_dir.file_name().is_some_and(|name| name == "deps") {
        if let Some(parent) = exe_dir.parent() {
            let candidate = parent.join(WORKER_EXE);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    beside
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ClientError {
    /// The process could not be started.
    Spawn(String),
    /// It exited or closed its output.
    Stopped,
    /// It said nothing for `SILENCE_TIMEOUT`.
    Silent,
    /// It sent something the protocol does not allow.
    Protocol(&'static str),
    /// It refused the request.
    Failed { code: ErrorCode, message: String },
}

pub(super) struct Listing {
    pub info: ArchiveInfo,
    pub entries: Vec<EntryInfo>,
}

/// One entry's outcome within a `read`.
pub(super) type EntryOutcome = Result<Vec<u8>, (ErrorCode, String)>;

pub(super) struct WorkerClient {
    stdin: Option<Box<dyn Write + Send>>,
    frames: Receiver<io::Result<Vec<u8>>>,
    process: Box<dyn PluginProcess>,
    timeout: Duration,
}

impl WorkerClient {
    pub(super) fn start(launcher: &dyn Launcher, timeout: Duration) -> Result<Self, ClientError> {
        let LaunchedPlugin {
            stdin,
            stdout,
            stderr,
            mut process,
        } = launcher
            .launch()
            .map_err(|error| ClientError::Spawn(error.to_string()))?;
        drop(stderr);
        let (sender, frames) = bounded(FRAME_QUEUE);
        let spawned = std::thread::Builder::new()
            .name("suisuiview-rar-reader".to_owned())
            .spawn(move || {
                let mut stdout = BufReader::with_capacity(256 * 1024, stdout);
                loop {
                    match wire::read_frame(&mut stdout, wire::MAX_RESPONSE_BYTES) {
                        Ok(Some(body)) => {
                            if sender.send(Ok(body)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => return,
                        Err(error) => {
                            let _ = sender.send(Err(error));
                            return;
                        }
                    }
                }
            });
        if let Err(error) = spawned {
            process.kill();
            return Err(ClientError::Spawn(error.to_string()));
        }
        Ok(Self {
            stdin: Some(stdin),
            frames,
            process,
            timeout,
        })
    }

    /// Lists the archive at `path`.
    pub(super) fn open(&mut self, path: &Path) -> Result<Listing, ClientError> {
        self.send(&Request::Open {
            path: path_units(path),
        })?;
        let mut entries = Vec::new();
        loop {
            match self.receive()? {
                Response::Entry(entry) => {
                    if entry.index as usize != entries.len() {
                        return Err(ClientError::Protocol("entries out of order"));
                    }
                    entries.push(entry);
                }
                Response::Opened(info) => {
                    if info.entries as usize != entries.len() {
                        return Err(ClientError::Protocol("entry count differs"));
                    }
                    return Ok(Listing { info, entries });
                }
                Response::Failed { code, message } => {
                    return Err(ClientError::Failed { code, message })
                }
                Response::Progress => {}
                _ => return Err(ClientError::Protocol("unexpected answer to open")),
            }
        }
    }

    /// Reads entry `target` (at most `cap` bytes) and any `keep` entries the
    /// worker passes on the way, handing each to `deliver` as it completes.
    pub(super) fn read(
        &mut self,
        target: u32,
        cap: u64,
        keep: &[u32],
        mut deliver: impl FnMut(u32, EntryOutcome),
    ) -> Result<(), ClientError> {
        self.send(&Request::Read {
            entry: target,
            cap,
            keep: keep.to_vec(),
        })?;
        let expected = |entry: u32| entry == target || keep.contains(&entry);
        let mut current: Option<(u32, Vec<u8>)> = None;
        let mut target_answered = false;
        loop {
            match self.receive()? {
                Response::Chunk { entry, bytes } => {
                    if !expected(entry) {
                        return Err(ClientError::Protocol("unrequested entry"));
                    }
                    let (owner, data) = current.get_or_insert_with(|| (entry, Vec::new()));
                    if *owner != entry {
                        return Err(ClientError::Protocol("interleaved entries"));
                    }
                    if data.len() as u64 + bytes.len() as u64 > cap {
                        return Err(ClientError::Protocol("entry exceeds the cap"));
                    }
                    if data.is_empty() {
                        *data = bytes;
                    } else {
                        data.extend_from_slice(&bytes);
                    }
                }
                Response::EntryEnd { entry, size } => {
                    let (owner, data) = current.take().unwrap_or((entry, Vec::new()));
                    if owner != entry || !expected(entry) || data.len() as u64 != size {
                        return Err(ClientError::Protocol("entry end does not match"));
                    }
                    target_answered |= entry == target;
                    deliver(entry, Ok(data));
                }
                Response::EntryFailed {
                    entry,
                    code,
                    message,
                } => {
                    if !expected(entry)
                        || current.as_ref().is_some_and(|(owner, _)| *owner != entry)
                    {
                        return Err(ClientError::Protocol("entry failure does not match"));
                    }
                    current = None;
                    target_answered |= entry == target;
                    deliver(entry, Err((code, message)));
                }
                Response::Progress => {}
                Response::Done => {
                    return if target_answered && current.is_none() {
                        Ok(())
                    } else {
                        Err(ClientError::Protocol("read ended without its entry"))
                    };
                }
                Response::Failed { code, message } => {
                    return Err(ClientError::Failed { code, message })
                }
                Response::Entry(_) | Response::Opened(_) => {
                    return Err(ClientError::Protocol("unexpected answer to read"))
                }
            }
        }
    }

    fn send(&mut self, request: &Request) -> Result<(), ClientError> {
        let stdin = self.stdin.as_mut().ok_or(ClientError::Stopped)?;
        // Requests are a few bytes and the worker reads one at a time, so a
        // write cannot block for long; a dead worker fails it at once.
        wire::write_request(stdin, request)
            .and_then(|()| stdin.flush())
            .map_err(|_| ClientError::Stopped)
    }

    fn receive(&mut self) -> Result<Response, ClientError> {
        match self.frames.recv_timeout(self.timeout) {
            Ok(Ok(body)) => {
                wire::decode_response(body).ok_or(ClientError::Protocol("malformed frame"))
            }
            Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                Err(ClientError::Protocol("malformed frame"))
            }
            Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => Err(ClientError::Stopped),
            Err(RecvTimeoutError::Timeout) => Err(ClientError::Silent),
        }
    }
}

impl Drop for WorkerClient {
    fn drop(&mut self) {
        // Closing stdin ends a healthy worker; the kill (and the Job
        // Object's kill-on-close) ends any other.
        self.stdin = None;
        self.process.kill();
    }
}

fn path_units(path: &Path) -> Vec<u16> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().collect()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().encode_utf16().collect()
    }
}
