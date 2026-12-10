//! Starting a process at Low integrity, for the RAR worker.
//!
//! The worker runs libarchive's C RAR parser over archives from anywhere. Its
//! Job Object caps its memory, stops it starting other processes and ends it
//! on a crash, but with the user's own (Medium) token a parser compromised by
//! a crafted archive could still write the user's files and registry. A
//! Low-integrity token removes that: Windows' default mandatory policy is
//! no-write-up, so the user's folders, files and HKCU keys (all Medium)
//! refuse its writes, while reads still pass (objects do not set no-read-up
//! by default) and the worker keeps opening books by path. Only folders made
//! for Low processes (`%LOCALAPPDATA%Low`, `HKCU\Software\AppDataLow`) stay
//! writable.
//!
//! `std::process::Command` cannot take a token, so this spawns with
//! CreateProcessAsUserW on a duplicate of the current process token lowered
//! to Low (S-1-16-4096). Lowering one's own token needs no privilege. The
//! process starts suspended, joins its Job Object and only then runs, so none
//! of its code runs outside the job, and it inherits exactly its two pipe
//! ends (PROC_THREAD_ATTRIBUTE_HANDLE_LIST), never another handle of the
//! viewer's that happened to be inheritable.
//!
//! The Store (MSIX) edition is a full-trust desktop-bridge app, not an
//! AppContainer, so the same lowering applies there; the duplicate keeps the
//! token's package-identity attributes. (An AppContainer build would start
//! below Medium already and need its own review.)

use super::job::JobGuard;
use super::{LaunchedPlugin, PluginProcess, ProcessLimits};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{
    SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, DuplicateTokenEx, GetLengthSid, SecurityImpersonation, SetTokenInformation,
    TokenIntegrityLevel, TokenPrimary, WinLowLabelSid, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES,
    TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, DeleteProcThreadAttributeList, GetCurrentProcess,
    InitializeProcThreadAttributeList, OpenProcessToken, ResumeThread, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// `SE_GROUP_INTEGRITY` (winnt.h): marks a SID as the integrity label.
const SE_GROUP_INTEGRITY: u32 = 0x20;
/// Pipe buffer; the worker writes through a 64 KiB buffer.
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

pub(super) fn launch(
    program: &Path,
    args: &[OsString],
    current_dir: Option<&Path>,
    limits: ProcessLimits,
) -> io::Result<LaunchedPlugin> {
    let token = low_integrity_token()?;
    let (stdin_read, stdin_write) = pipe()?;
    let (stdout_read, stdout_write) = pipe()?;
    let (process, thread) = create_suspended(
        &token,
        program,
        args,
        current_dir,
        &[&stdin_read, &stdout_write],
    )?;
    // The child holds its own copies now.
    drop((stdin_read, stdout_write, token));
    let mut started = LowIntegrityProcess { process, job: None };
    let Some(job) = JobGuard::new(limits).filter(|job| job.assign(handle(&started.process))) else {
        let error = os_error("could not place it in its Job Object");
        started.kill();
        return Err(error);
    };
    started.job = Some(job);
    // SAFETY: `thread` is the suspended primary thread's handle.
    if unsafe { ResumeThread(handle(&thread)) } == u32::MAX {
        let error = os_error("could not resume it");
        started.kill();
        return Err(error);
    }
    Ok(LaunchedPlugin {
        stdin: Box::new(File::from(stdin_write)),
        stdout: Box::new(File::from(stdout_read)),
        stderr: None,
        process: Box::new(started),
    })
}

/// A primary token like this process's, at Low integrity.
fn low_integrity_token() -> io::Result<OwnedHandle> {
    let mut own: HANDLE = ptr::null_mut();
    // SAFETY: the pseudo handle needs no closing; `own` receives a new handle.
    let opened = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT | TOKEN_ASSIGN_PRIMARY,
            &mut own,
        )
    };
    if opened == 0 {
        return Err(os_error("could not open this process's token"));
    }
    // SAFETY: OpenProcessToken returned a handle nothing else owns.
    let own = unsafe { OwnedHandle::from_raw_handle(own) };
    let mut duplicate: HANDLE = ptr::null_mut();
    // SAFETY: `own` is a token handle opened with TOKEN_DUPLICATE; access 0
    // asks for the same access as `own`.
    let duplicated = unsafe {
        DuplicateTokenEx(
            handle(&own),
            0,
            ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut duplicate,
        )
    };
    if duplicated == 0 {
        return Err(os_error("could not copy this process's token"));
    }
    // SAFETY: DuplicateTokenEx returned a handle nothing else owns.
    let duplicate = unsafe { OwnedHandle::from_raw_handle(duplicate) };

    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut sid_len = SECURITY_MAX_SID_SIZE;
    // SAFETY: `sid` has the room `sid_len` states; WinLowLabelSid needs no
    // domain.
    let created = unsafe {
        CreateWellKnownSid(
            WinLowLabelSid,
            ptr::null_mut(),
            sid.as_mut_ptr().cast(),
            &mut sid_len,
        )
    };
    if created == 0 {
        return Err(os_error("could not build the Low integrity label"));
    }
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: sid.as_mut_ptr().cast(),
            Attributes: SE_GROUP_INTEGRITY,
        },
    };
    // SAFETY: `label` points at the valid SID in `sid`, which outlives the
    // call; the size covers the structure and the SID as Windows expects.
    let lowered = unsafe {
        SetTokenInformation(
            handle(&duplicate),
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(label.Label.Sid),
        )
    };
    if lowered == 0 {
        return Err(os_error("could not lower the token to Low integrity"));
    }
    Ok(duplicate)
}

/// An anonymous pipe; neither end is inheritable yet.
fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write): (HANDLE, HANDLE) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: null attributes make both ends non-inheritable.
    if unsafe { CreatePipe(&mut read, &mut write, ptr::null(), PIPE_BUFFER_BYTES) } == 0 {
        return Err(os_error("could not create its pipes"));
    }
    // SAFETY: CreatePipe returned two handles nothing else owns.
    unsafe {
        Ok((
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        ))
    }
}

/// CreateProcessAsUserW with `token`, suspended, without a console window,
/// with `inherited[0]` as stdin and `inherited[1]` as stdout and no other
/// handle inherited. Returns the process and primary-thread handles.
fn create_suspended(
    token: &OwnedHandle,
    program: &Path,
    args: &[OsString],
    current_dir: Option<&Path>,
    inherited: &[&OwnedHandle; 2],
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let handles: [HANDLE; 2] = [handle(inherited[0]), handle(inherited[1])];
    let mut attributes = AttributeList::with_handles(&handles)?;
    let application = wide_z(program.as_os_str());
    let mut command_line = command_line(program, args);
    let directory = current_dir.map(|dir| wide_z(dir.as_os_str()));

    // SAFETY: STARTUPINFOEXW is a plain C struct.
    let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = ptr::null_mut();
    startup.lpAttributeList = attributes.as_ptr();
    // SAFETY: PROCESS_INFORMATION is a plain C struct.
    let mut info: PROCESS_INFORMATION = unsafe { zeroed() };

    // Inheritable only for this call; the handle list keeps any other
    // inheritable handle out of the child.
    for handle in handles {
        set_inheritable(handle, true)?;
    }
    // SAFETY: every pointer is valid for the call: NUL-terminated strings,
    // a mutable command line as CreateProcessW requires, and an attribute
    // list whose handle array (`handles`) outlives it.
    let created = unsafe {
        CreateProcessAsUserW(
            handle(token),
            application.as_ptr(),
            command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            CREATE_NO_WINDOW
                | CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            ptr::null(),
            directory.as_ref().map_or(ptr::null(), |dir| dir.as_ptr()),
            &startup.StartupInfo,
            &mut info,
        )
    };
    let error = (created == 0).then(|| os_error("Windows refused to start it at Low integrity"));
    for handle in handles {
        let _ = set_inheritable(handle, false);
    }
    drop(attributes);
    if let Some(error) = error {
        return Err(error);
    }
    // SAFETY: CreateProcessAsUserW returned two handles nothing else owns.
    unsafe {
        Ok((
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        ))
    }
}

/// A PROC_THREAD_ATTRIBUTE_LIST holding one handle list.
struct AttributeList {
    /// usize-aligned storage for the opaque list.
    buffer: Vec<usize>,
}

impl AttributeList {
    /// `handles` must outlive the list: Windows keeps the pointer.
    fn with_handles(handles: &[HANDLE]) -> io::Result<Self> {
        let mut bytes = 0usize;
        // SAFETY: a sizing call with no list; it fails and sets `bytes`.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut bytes) };
        if bytes == 0 {
            return Err(os_error("could not size its attribute list"));
        }
        let mut list = Self {
            buffer: vec![0; bytes.div_ceil(size_of::<usize>())],
        };
        // SAFETY: the buffer holds at least `bytes` bytes.
        if unsafe { InitializeProcThreadAttributeList(list.as_ptr(), 1, 0, &mut bytes) } == 0 {
            // Not initialised, so Drop must not delete it.
            list.buffer = Vec::new();
            return Err(os_error("could not create its attribute list"));
        }
        // SAFETY: the list is initialised; `handles` outlives it (caller).
        let updated = unsafe {
            UpdateProcThreadAttribute(
                list.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if updated == 0 {
            return Err(os_error("could not limit the handles it inherits"));
        }
        Ok(list)
    }

    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buffer.as_mut_ptr().cast()
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        if !self.buffer.is_empty() {
            // SAFETY: the list was initialised by InitializeProcThreadAttributeList.
            unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
        }
    }
}

/// A started process, killed with its Job Object.
struct LowIntegrityProcess {
    process: OwnedHandle,
    job: Option<JobGuard>,
}

impl PluginProcess for LowIntegrityProcess {
    fn has_exited(&mut self) -> bool {
        // SAFETY: a valid process handle; a zero timeout only polls. A
        // failed wait means the handle is unusable: treat it as gone.
        unsafe { WaitForSingleObject(handle(&self.process), 0) != WAIT_TIMEOUT }
    }

    fn kill(&mut self) {
        // Closing the job (kill-on-close) ends the process; terminate it
        // directly too in case it never joined one.
        self.job.take();
        if !self.has_exited() {
            // SAFETY: a valid process handle with terminate access.
            unsafe { TerminateProcess(handle(&self.process), 1) };
        }
        // SAFETY: a valid process handle; waits for the exit to finish.
        unsafe { WaitForSingleObject(handle(&self.process), INFINITE) };
    }
}

fn set_inheritable(handle: HANDLE, inheritable: bool) -> io::Result<()> {
    let flags = if inheritable { HANDLE_FLAG_INHERIT } else { 0 };
    // SAFETY: `handle` is a valid handle owned by the caller.
    if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, flags) } == 0 {
        return Err(os_error("could not pass it its pipes"));
    }
    Ok(())
}

fn handle(owned: &OwnedHandle) -> HANDLE {
    owned.as_raw_handle()
}

fn wide_z(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// The quoted program followed by each argument, quoted the way
/// CommandLineToArgvW and the MSVC runtime split them again.
fn command_line(program: &Path, args: &[OsString]) -> Vec<u16> {
    let mut line: Vec<u16> = Vec::new();
    // argv[0] ends at the closing quote; paths cannot contain quotes.
    line.push(u16::from(b'"'));
    line.extend(program.as_os_str().encode_wide());
    line.push(u16::from(b'"'));
    for arg in args {
        line.push(u16::from(b' '));
        push_quoted(&mut line, arg);
    }
    line.push(0);
    line
}

fn push_quoted(line: &mut Vec<u16>, arg: &OsStr) {
    const BACKSLASH: u16 = b'\\' as u16;
    const QUOTE: u16 = b'"' as u16;
    line.push(QUOTE);
    let mut backslashes = 0usize;
    for unit in arg.encode_wide() {
        if unit == BACKSLASH {
            backslashes += 1;
        } else {
            if unit == QUOTE {
                // Backslashes before a quote are doubled, and the quote escaped.
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    // Backslashes before the closing quote are doubled.
    line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    line.push(QUOTE);
}

/// The last Windows error with what was being done, for the open's message.
fn os_error(doing: &str) -> io::Error {
    let error = io::Error::last_os_error();
    io::Error::new(error.kind(), format!("{doing} ({error})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(units: &[u16]) -> String {
        String::from_utf16(units.strip_suffix(&[0]).unwrap()).unwrap()
    }

    #[test]
    fn command_lines_quote_like_the_msvc_runtime_splits() {
        let program = Path::new(r"C:\앱 폴더\suisuiview-archive-worker.exe");
        assert_eq!(
            text(&command_line(program, &[])),
            r#""C:\앱 폴더\suisuiview-archive-worker.exe""#
        );
        let args = [
            OsString::from("--exact"),
            OsString::from(r"a b"),
            OsString::from(r#"say "hi""#),
            OsString::from(r"trailing\"),
            OsString::from(r#"back\"quote"#),
            OsString::new(),
        ];
        assert_eq!(
            text(&command_line(Path::new("w.exe"), &args)),
            r#""w.exe" "--exact" "a b" "say \"hi\"" "trailing\\" "back\\\"quote" """#
        );
    }
}
