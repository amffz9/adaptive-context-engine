//! The production worker: `<host executable> daemon worker`, a child process on inherited pipes.
//!
//! Its standard input and output carry the frames; its standard error is read by a thread of the
//! host and handed on line by line, so the worker holds none of the host's own standard handles
//! (on Windows it still inherits the host's inheritable handles, which is why it exits at once at
//! the end of its input). On Windows it gets no console window of its own.

use super::host::{SpawnWorker, WorkerPipes};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

/// Where the worker's stderr lines go.
pub type OnWorkerStderr = dyn Fn(&str) + Send + Sync;

/// Starts `<exe> daemon worker`.
pub struct ProcessWorker {
    pub exe: PathBuf,
    pub on_stderr: Arc<OnWorkerStderr>,
}

impl std::fmt::Debug for ProcessWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessWorker")
            .field("exe", &self.exe)
            .finish_non_exhaustive()
    }
}

/// The arguments that start a worker.
pub const WORKER_ARGS: [&str; 2] = ["daemon", "worker"];

impl SpawnWorker for ProcessWorker {
    fn spawn(&self) -> std::io::Result<WorkerPipes> {
        let mut command = Command::new(&self.exe);
        command
            .args(WORKER_ARGS)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            /// `CREATE_NO_WINDOW`: a host without a console must not open one for its worker.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        let missing = || std::io::Error::other("the worker's pipes were not created");
        let input = child.stdin.take().ok_or_else(missing)?;
        let output = child.stdout.take().ok_or_else(missing)?;
        if let Some(stderr) = child.stderr.take() {
            let on_stderr = Arc::clone(&self.on_stderr);
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    on_stderr(&line);
                }
            });
        }
        Ok(WorkerPipes {
            input: Box::new(input),
            output: Box::new(output),
            process: Some(child),
        })
    }
}
