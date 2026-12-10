//! The worker runs at Low integrity: it still reads books by path, Korean
//! ones included, while Windows refuses its writes to the user's files and
//! registry. A test binary of its own, so the only worker processes this
//! process started are this file's.
#![cfg(windows)]

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use suisuiview_source::plugin::transport::{launch_low_integrity, ProcessLimits};
use suisuiview_source::source::{BookSource, RarSource};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
    KEY_CREATE_SUB_KEY, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

const WORKER: &str = env!("CARGO_BIN_EXE_suisuiview-archive-worker");
/// SECURITY_MANDATORY_LOW_RID (S-1-16-4096).
const LOW_RID: u32 = 0x1000;
/// SECURITY_MANDATORY_MEDIUM_RID (S-1-16-8192).
const MEDIUM_RID: u32 = 0x2000;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The integrity RID of the process behind `process`.
fn integrity_rid(process: HANDLE) -> u32 {
    // SAFETY: the token handle is closed below; GetTokenInformation fills a
    // buffer of the size it asked for; the label's SID lives in that buffer.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        assert_ne!(OpenProcessToken(process, TOKEN_QUERY, &mut token), 0);
        let mut needed = 0u32;
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        let mut buffer = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        );
        CloseHandle(token);
        assert_ne!(ok, 0, "the token's integrity level can be read");
        let label = &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let count = u32::from(*GetSidSubAuthorityCount(label.Label.Sid));
        *GetSidSubAuthority(label.Label.Sid, count - 1)
    }
}

fn process_integrity_rid(pid: u32) -> u32 {
    // SAFETY: a query handle opened for this call and closed after it.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        assert!(!process.is_null(), "worker {pid} can be opened");
        let rid = integrity_rid(process);
        CloseHandle(process);
        rid
    }
}

fn own_integrity_rid() -> u32 {
    // SAFETY: the pseudo handle needs no closing.
    integrity_rid(unsafe { GetCurrentProcess() })
}

/// Process ids of this process's own worker children.
fn own_workers() -> Vec<u32> {
    let me = unsafe { GetCurrentProcessId() };
    // SAFETY: snapshot of the process list, closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    assert_ne!(snapshot, INVALID_HANDLE_VALUE);
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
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

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Opens HKCU\Software for creating subkeys and setting values, without
/// creating or writing anything. Returns the Win32 result.
fn open_software_for_writing() -> u32 {
    let name = wide("Software");
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: a key handle opened for this call and closed after it.
    unsafe {
        let result = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            name.as_ptr(),
            0,
            KEY_CREATE_SUB_KEY | KEY_SET_VALUE,
            &mut key,
        );
        if result == 0 {
            RegCloseKey(key);
        }
        result
    }
}

#[test]
fn the_worker_runs_at_low_integrity_and_reads_korean_paths() {
    let original = fixture("test_read_format_rar5_solid.rar");
    let dir = std::env::temp_dir()
        .join(format!("suisuiview-il-test-{}", std::process::id()))
        .join("한글 폴더 만화");
    std::fs::create_dir_all(&dir).unwrap();
    let book = dir.join("만화책 제1권.cbr");
    std::fs::copy(&original, &book).unwrap();

    let source = RarSource::open_every_file_with_worker(&book, WORKER).unwrap();
    let pages: Vec<_> = (0..source.page_count())
        .map(|page| source.read_page(page).unwrap())
        .collect();
    assert_eq!(pages.len(), 7);
    let workers = own_workers();
    assert_eq!(workers.len(), 1, "one worker per open book: {workers:?}");
    assert_eq!(
        process_integrity_rid(workers[0]),
        LOW_RID,
        "the worker runs at Low integrity"
    );
    assert!(
        own_integrity_rid() >= MEDIUM_RID,
        "the viewer side stays at its own level"
    );

    // The same bytes as the book at its plain path.
    let plain = RarSource::open_every_file_with_worker(&original, WORKER).unwrap();
    for (page, bytes) in pages.iter().enumerate() {
        assert_eq!(&plain.read_page(page).unwrap(), bytes);
    }
    drop((source, plain));
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

/// Run by `a_low_integrity_child_cannot_write_user_files` in a copy of this
/// test binary started at Low integrity; it reports what Windows allowed on
/// stdout. In an ordinary test run it is not at Low and does nothing.
#[test]
fn write_probe() {
    if own_integrity_rid() != LOW_RID {
        return;
    }
    println!("probe integrity=low");
    let target = std::env::temp_dir().join(format!(
        "suisuiview-low-integrity-probe-{}.tmp",
        std::process::id()
    ));
    match std::fs::File::create(&target) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&target);
            println!("probe file=allowed");
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            println!("probe file=denied")
        }
        Err(error) => println!("probe file=error {error}"),
    }

    let name = wide(&format!(
        "Software\\SuiSuiView low-integrity probe {}",
        std::process::id()
    ));
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the key, if created after all, is closed and deleted at once.
    let created = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            name.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    match created {
        0 => {
            unsafe {
                RegCloseKey(key);
                RegDeleteKeyW(HKEY_CURRENT_USER, name.as_ptr());
            }
            println!("probe registry=allowed");
        }
        ERROR_ACCESS_DENIED => println!("probe registry=denied"),
        other => println!("probe registry=error {other}"),
    }
    match open_software_for_writing() {
        0 => println!("probe registry_open=allowed"),
        ERROR_ACCESS_DENIED => println!("probe registry_open=denied"),
        other => println!("probe registry_open=error {other}"),
    }

    match std::fs::read(fixture("test_read_format_rar5_solid.rar")) {
        Ok(bytes) if bytes.starts_with(b"Rar!\x1a\x07\x01\x00") => println!("probe read=ok"),
        Ok(_) => println!("probe read=unexpected"),
        Err(error) => println!("probe read=error {error}"),
    }
}

#[test]
fn a_low_integrity_child_cannot_write_user_files() {
    // Control: at this process's own level the same writes are allowed.
    let control = std::env::temp_dir().join(format!(
        "suisuiview-low-integrity-control-{}.tmp",
        std::process::id()
    ));
    std::fs::write(&control, b"control").unwrap();
    std::fs::remove_file(&control).unwrap();
    assert_eq!(open_software_for_writing(), 0, "HKCU is writable here");

    let me = std::env::current_exe().unwrap();
    let args: Vec<OsString> = ["--exact", "write_probe", "--nocapture", "--test-threads=1"]
        .into_iter()
        .map(OsString::from)
        .collect();
    let limits = ProcessLimits {
        memory: Some(512 * 1024 * 1024),
        single_process: true,
        fail_fast: true,
    };
    let mut child = launch_low_integrity(&me, &args, None, limits).expect("probe starts");
    drop(child.stdin);
    let mut stdout = child.stdout;
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut output = String::new();
        let _ = stdout.read_to_string(&mut output);
        let _ = sender.send(output);
    });
    let output = receiver.recv_timeout(Duration::from_secs(60));
    child.process.kill();
    let output = output.expect("the probe finishes");
    // libtest prints "test write_probe ... " before the first line.
    let reported: Vec<&str> = output
        .lines()
        .filter_map(|line| line.rfind("probe ").map(|at| &line[at..]))
        .collect();
    assert_eq!(
        reported,
        [
            "probe integrity=low",
            "probe file=denied",
            "probe registry=denied",
            "probe registry_open=denied",
            "probe read=ok",
        ],
        "probe output:\n{output}"
    );
}
