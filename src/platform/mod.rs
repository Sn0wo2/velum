#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(windows))]
mod unix;
#[cfg(windows)]
mod win;

use std::{
    ffi::OsStr,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};

#[cfg(target_os = "macos")]
pub(crate) use mac::*;
#[cfg(not(windows))]
pub(crate) use unix::*;
#[cfg(windows)]
pub(crate) use win::*;

pub(crate) struct Process(Child);

impl Process {
    pub(crate) fn exited(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            match self.0.try_wait() {
                Ok(Some(_)) | Err(_) => return true,
                Ok(None) if Instant::now() >= deadline => return false,
                Ok(None) => thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    pub(crate) fn kill(&mut self) -> Result<()> {
        self.0.kill().context("Terminate process")
    }
}

pub(crate) fn spawn(args: &[&OsStr], escape_job: bool) -> Result<Process> {
    let mut command = Command::new(std::env::current_exe().context("Locate executable")?);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut command, escape_job)
        .map(Process)
        .context("Spawn process")
}
