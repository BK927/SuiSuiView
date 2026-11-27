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
        let (Some(stdin), Some(stdout), stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("plugin stdio pipes were not created"));
        };
        Ok(LaunchedPlugin {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: stderr.map(|stderr| Box::new(stderr) as Box<dyn Read + Send>),
            process: Box::new(ChildProcess(child)),
        })
    }
}

struct ChildProcess(Child);

impl PluginProcess for ChildProcess {
    fn has_exited(&mut self) -> bool {
        // An error means the handle is unusable; treat the process as gone.
        !matches!(self.0.try_wait(), Ok(None))
    }

    fn kill(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
