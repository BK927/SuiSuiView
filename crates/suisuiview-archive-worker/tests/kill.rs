//! Killing a real worker while a book is open. A test binary of its own, so
//! the only worker processes this process started are this test's.
#![cfg(windows)]

use std::path::Path;
use std::time::Duration;
use suisuiview_source::source::{BookSource, RarSource, SourceError};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE,
};

const WORKER: &str = env!("CARGO_BIN_EXE_suisuiview-archive-worker");

/// Process ids of this process's own worker children.
fn own_workers() -> Vec<u32> {
    let me = unsafe { GetCurrentProcessId() };
    // SAFETY: snapshot of the process list, closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    assert_ne!(snapshot, INVALID_HANDLE_VALUE);
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut pids = Vec::new();
    // SAFETY: `entry` is sized; the snapshot handle is valid.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let len = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(0);
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        if entry.th32ParentProcessID == me && name == "suisuiview-archive-worker.exe" {
            pids.push(entry.th32ProcessID);
        }
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    pids
}

fn kill(pid: u32) {
    // SAFETY: a process handle opened for this call and closed after it.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
        assert!(!process.is_null(), "worker {pid} can be opened");
        TerminateProcess(process, 9);
        WaitForSingleObject(process, 5000);
        CloseHandle(process);
    }
}

#[test]
fn killing_the_worker_fails_one_read_and_the_book_reads_on() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/test_read_format_rar5_solid.rar");
    let source = RarSource::open_every_file_with_worker(&path, WORKER).unwrap();
    let first = source.read_page(0).unwrap();
    let expected_last = {
        let other = RarSource::open_every_file_with_worker(&path, WORKER).unwrap();
        other.read_page(6).unwrap()
    };
    // Let read-ahead finish, so the dead worker is the idle one.
    std::thread::sleep(Duration::from_millis(300));
    let workers = own_workers();
    assert_eq!(workers.len(), 1, "one worker per open book: {workers:?}");
    kill(workers[0]);

    match source.read_page(6) {
        Err(SourceError::Unsupported(message)) => {
            assert!(message.contains("stopped unexpectedly"), "{message}");
            assert_eq!(source.read_page(6).unwrap(), expected_last);
        }
        other => panic!("expected a page error, got {other:?}"),
    }
    assert_eq!(source.read_page(0).unwrap(), first);
    let replacement = own_workers();
    assert_eq!(replacement.len(), 1);
    assert_ne!(replacement, workers);

    drop(source);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !own_workers().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(own_workers().is_empty(), "closing the book ends its worker");
}
