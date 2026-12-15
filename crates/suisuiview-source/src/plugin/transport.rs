//! Starting a plugin process. The host only sees `LaunchedPlugin`, so tests
//! can drive it with an in-process fake instead of a real executable.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub struct LaunchedPlugin {
    pub stdin: Box<dyn Write + Send>,
    pub stdout: Box<dyn Read + Send>,
    pub stderr: Option<Box<dyn Read + Send>>,
    pub process: Box<dyn PluginProcess>,
}

pub trait PluginProcess: Send {
    /// Non-blocking check whether the process has exited.
    fn has_exited(&mut self) -> bool;
    /// Terminate the process. Killing an exited process is not an error.
    fn kill(&mut self);
}

pub trait Launcher: Send + Sync {
    fn launch(&self) -> io::Result<LaunchedPlugin>;
}

/// Launches an executable with piped stdio. The working directory is the
/// plugin directory, and on Windows no console window is created for it.
#[derive(Debug, Clone)]
pub struct CommandLauncher {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub current_dir: PathBuf,
}

impl Launcher for CommandLauncher {
    fn launch(&self) -> io::Result<LaunchedPlugin> {
        // The plugin scan checked `program`; never let Windows start another
        // file in its place.
        if exe_substitute(&self.program).is_some() {
            return Err(io::Error::other(
                "a program named like the plugin command plus .exe appeared next to it; \
                 rescan the plugins",
            ));
        }
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .current_dir(&self.current_dir)
            .stderr(Stdio::piped());
        launch_contained(&mut command, ProcessLimits::default())
    }
}

/// The file Windows starts instead of `program`, if any: for a program path
/// that does not end in `.exe`, `std::process::Command` first tries
/// `<program>.exe` and starts that when anything by that name exists.
pub(crate) fn exe_substitute(program: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let bytes = program.as_os_str().as_encoded_bytes();
    let has_exe_suffix = bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe");
    if has_exe_suffix {
        return None;
    }
    let mut substitute = program.as_os_str().to_owned();
    substitute.push(".exe");
    let substitute = PathBuf::from(substitute);
    // Like the lookup, without following a link.
    std::fs::symlink_metadata(&substitute)
        .is_ok()
        .then_some(substitute)
}

/// Job Object limits beyond kill-on-close, for a process that reads
/// untrusted data and needs nothing else (the RAR worker).
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessLimits {
    /// Committed memory the process may use, in bytes.
    pub memory: Option<usize>,
    /// The process may not start processes of its own.
    pub single_process: bool,
    /// An unhandled exception ends the process at once, without Windows
    /// Error Reporting.
    pub fail_fast: bool,
}

/// Starts `command` with piped stdin and stdout (stderr as the caller set
/// it) and, on Windows, without a console window and inside a kill-on-close
/// Job Object with `limits`.
pub fn launch_contained(
    command: &mut Command,
    limits: ProcessLimits,
) -> io::Result<LaunchedPlugin> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = limits;
    let mut child = command.spawn()?;
    #[cfg(windows)]
    let job = job::JobGuard::attach(&child, limits);
    let (Some(stdin), Some(stdout), stderr) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        #[cfg(windows)]
        drop(job);
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("child stdio pipes were not created"));
    };
    Ok(LaunchedPlugin {
        stdin: Box::new(stdin),
        stdout: Box::new(stdout),
        stderr: stderr.map(|stderr| Box::new(stderr) as Box<dyn Read + Send>),
        process: Box::new(ChildProcess {
            child,
            #[cfg(windows)]
            job,
        }),
    })
}

/// Starts `program` like `launch_contained`, but at Low integrity: with a
/// Low-integrity copy of this process's token, so it can read the user's
/// files but not write them or HKCU. Its stderr goes nowhere. See
/// `low_integrity` for how and why; failing to lower is an error, never a
/// silent start at the user's own integrity.
#[cfg(windows)]
pub fn launch_low_integrity(
    program: &Path,
    args: &[OsString],
    current_dir: Option<&Path>,
    limits: ProcessLimits,
) -> io::Result<LaunchedPlugin> {
    low_integrity::launch(program, args, current_dir, limits)
}

#[cfg(windows)]
mod low_integrity;

struct ChildProcess {
    child: Child,
    #[cfg(windows)]
    job: Option<job::JobGuard>,
}

impl PluginProcess for ChildProcess {
    fn has_exited(&mut self) -> bool {
        // An error means the handle is unusable; treat the process as gone.
        !matches!(self.child.try_wait(), Ok(None))
    }

    fn kill(&mut self) {
        // Dropping the Job Object closes the handle with KILL_ON_JOB_CLOSE,
        // terminating both the plugin process and any grandchildren (e.g. a
        // `.cmd` wrapper's child) together.
        #[cfg(windows)]
        {
            self.job.take();
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
mod job {
    use super::ProcessLimits;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };

    pub(super) struct JobGuard(HANDLE);

    // SAFETY: A Windows Job Object HANDLE is a process-wide kernel object
    // handle that can be closed from any thread.
    unsafe impl Send for JobGuard {}

    impl JobGuard {
        pub(super) fn attach(child: &Child, limits: ProcessLimits) -> Option<Self> {
            let guard = Self::new(limits)?;
            guard.assign(child.as_raw_handle()).then_some(guard)
        }

        /// A kill-on-close job with `limits`, or `None` if Windows refused.
        pub(super) fn new(limits: ProcessLimits) -> Option<Self> {
            // SAFETY: null security attributes and name create an unnamed job.
            let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let guard = Self(handle);
            // SAFETY: JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a plain C struct.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Some(memory) = limits.memory {
                info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                info.ProcessMemoryLimit = memory;
            }
            if limits.single_process {
                info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                info.BasicLimitInformation.ActiveProcessLimit = 1;
            }
            if limits.fail_fast {
                info.BasicLimitInformation.LimitFlags |=
                    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            }
            // SAFETY: `guard.0` is a valid job handle and `info` has the exact
            // layout and size required for JobObjectExtendedLimitInformation.
            let configured = unsafe {
                SetInformationJobObject(
                    guard.0,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if configured == 0 {
                return None;
            }
            Some(guard)
        }

        /// Puts `process` (a live process handle) in the job.
        pub(super) fn assign(&self, process: HANDLE) -> bool {
            // SAFETY: both handles are valid for the duration of this call.
            unsafe { AssignProcessToJobObject(self.0, process) != 0 }
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid non-null handle owned exclusively by this guard.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
