//! Starting a plugin process. The host only sees `LaunchedPlugin`, so tests
//! can drive it with an in-process fake instead of a real executable.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::PathBuf;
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
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .current_dir(&self.current_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        #[cfg(windows)]
        let job = job::JobGuard::attach(&child);
        let (Some(stdin), Some(stdout), stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            #[cfg(windows)]
            drop(job);
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("plugin stdio pipes were not created"));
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
}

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
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub(super) struct JobGuard(HANDLE);

    // SAFETY: A Windows Job Object HANDLE is a process-wide kernel object
    // handle that can be closed from any thread.
    unsafe impl Send for JobGuard {}

    impl JobGuard {
        pub(super) fn attach(child: &Child) -> Option<Self> {
            // SAFETY: null security attributes and name create an unnamed job.
            let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let guard = Self(handle);
            // SAFETY: JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a plain C struct.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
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
            // SAFETY: `child.as_raw_handle()` is a valid process handle owned
            // by `child` for the duration of this call.
            let assigned = unsafe { AssignProcessToJobObject(guard.0, child.as_raw_handle()) };
            if assigned == 0 {
                return None;
            }
            Some(guard)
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
