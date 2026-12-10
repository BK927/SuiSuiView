//! A minimal client for the worker's wire format, driving the real binary.
#![allow(dead_code)]

#[path = "../../../suisuiview-source/src/source/rar/wire.rs"]
pub mod wire;

use std::io::{BufReader, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use wire::{ArchiveInfo, EntryInfo, ErrorCode, Request, Response};

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

pub struct Worker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum EntryResult {
    Bytes(Vec<u8>),
    Failed(ErrorCode, String),
}

impl Worker {
    pub fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_suisuiview-archive-worker"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("worker starts");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    pub fn send(&mut self, request: &Request) {
        let stdin = self.stdin.as_mut().unwrap();
        wire::write_request(stdin, request).unwrap();
        stdin.flush().unwrap();
    }

    pub fn send_raw(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(bytes).unwrap();
        stdin.flush().unwrap();
    }

    /// Closes stdin and waits for the worker to exit on its own.
    pub fn close_and_wait(&mut self) -> std::process::ExitStatus {
        self.stdin = None;
        self.child.wait().unwrap()
    }

    pub fn receive(&mut self) -> Option<Response> {
        let body = wire::read_frame(&mut self.stdout, wire::MAX_RESPONSE_BYTES).ok()??;
        Some(wire::decode_response(body).expect("well-formed response"))
    }

    pub fn open(
        &mut self,
        path: &Path,
    ) -> Result<(ArchiveInfo, Vec<EntryInfo>), (ErrorCode, String)> {
        let path = path.as_os_str().encode_wide().collect();
        self.send(&Request::Open { path });
        let mut entries = Vec::new();
        loop {
            match self.receive().expect("worker answers open") {
                Response::Entry(entry) => entries.push(entry),
                Response::Opened(info) => return Ok((info, entries)),
                Response::Failed { code, message } => return Err((code, message)),
                Response::Progress => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// Every entry the worker sent for one read, in arrival order.
    pub fn read(&mut self, entry: u32, cap: u64, keep: &[u32]) -> Vec<(u32, EntryResult)> {
        self.send(&Request::Read {
            entry,
            cap,
            keep: keep.to_vec(),
        });
        let mut results = Vec::new();
        let mut current: Option<(u32, Vec<u8>)> = None;
        loop {
            match self.receive().expect("worker answers read") {
                Response::Chunk { entry, bytes } => {
                    let buffer = current.get_or_insert_with(|| (entry, Vec::new()));
                    assert_eq!(buffer.0, entry, "chunks of one entry arrive together");
                    buffer.1.extend_from_slice(&bytes);
                }
                Response::EntryEnd { entry, size } => {
                    let (index, bytes) = current.take().unwrap_or((entry, Vec::new()));
                    assert_eq!(index, entry);
                    assert_eq!(bytes.len() as u64, size);
                    results.push((entry, EntryResult::Bytes(bytes)));
                }
                Response::EntryFailed {
                    entry,
                    code,
                    message,
                } => {
                    current = None;
                    results.push((entry, EntryResult::Failed(code, message)));
                }
                Response::Progress => {}
                Response::Done => return results,
                Response::Failed { code, message } => {
                    results.push((u32::MAX, EntryResult::Failed(code, message)));
                    return results;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// The target's bytes from `read`, ignoring kept entries.
    pub fn read_one(&mut self, entry: u32) -> EntryResult {
        self.read(entry, 256 << 20, &[])
            .into_iter()
            .find(|(index, _)| *index == entry || *index == u32::MAX)
            .map(|(_, result)| result)
            .expect("the target is answered")
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.kill();
    }
}
