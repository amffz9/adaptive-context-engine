//! The messages on a daemon's sockets, carried in [`crate::frame`]s of version [`PROTOCOL`].
//!
//! A connection carries one request. The client's first frame is an [`Opening`]; over loopback
//! TCP it carries the token from `<name>.port`. For `run` the daemon answers `accepted`, the
//! client confirms with `ok`, and the daemon sends `alive` (every second while nothing else is
//! sent), `stderr` and `progress` frames, then exactly one final frame: `outcome` (after its
//! numbered `stdout` parts when it is larger than one frame), `cancelled` or `failed`. While it
//! follows the job the client may send `cancel`: an interrupt (the job is cancelled when that
//! client is its only one). `status`, `jobs` and `cancel` are answered by one `report` or
//! `failed`.

use crate::jobs::JobId;
use ace_engine::commands::EnvVars;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The protocol version every frame on a daemon socket carries (part of the endpoint key).
pub const PROTOCOL: u32 = 1;

/// The longest `stdout` part of an `outcome`, in bytes (its frame stays under the frame limit).
pub const STDOUT_PART: usize = 8 * 1024 * 1024;

/// A client's first frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opening {
    /// The token from `<name>.port`; required on loopback TCP, ignored on `AF_UNIX`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub request: ClientRequest,
}

/// What a client asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientRequest {
    /// Run a command line as the client would one-shot.
    Run(RunRequest),
    /// The daemon's own status: [`Report::Status`].
    Status,
    /// Running jobs, and the recently finished ones when `all`: [`Report::Jobs`].
    Jobs { all: bool },
    /// Cancel jobs (`ace daemon cancel`): [`Report::Cancel`].
    Cancel(CancelRequest),
}

/// One command line and what it runs with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    pub argv: Vec<String>,
    /// The client's working directory.
    pub cwd: PathBuf,
    /// The client's environment variables that a command reads.
    pub env: EnvVars,
}

/// Which jobs to cancel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum CancelRequest {
    Job { job: JobId },
    All,
}

/// What a client sends after its opening, on a `run` connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientFrame {
    /// Confirms `accepted`: the client follows the job.
    Ok,
    /// The client was interrupted.
    Cancel,
}

/// Why the daemon did not answer a request with an outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// Every job slot is taken.
    Busy,
    /// The daemon is exiting, or drains after a job that did not stop.
    Draining,
    /// The request could not be read.
    BadRequest,
    ModelError,
    Stalled,
    Internal,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Busy => "busy",
            Reason::Draining => "draining",
            Reason::BadRequest => "bad-request",
            Reason::ModelError => "model-error",
            Reason::Stalled => "stalled",
            Reason::Internal => "internal",
        }
    }
}

/// What the daemon sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonFrame {
    /// The request is job `job` (`joined`: a running long command the client now follows).
    Accepted {
        job: JobId,
        joined: bool,
    },
    /// The daemon is there and the job is working; sent when a second passes without a frame.
    Alive,
    /// A line of the command's stderr.
    Stderr {
        text: String,
    },
    /// How far the job has got, or a line the command does not print (a wait line under
    /// `--quiet`, the latest line replayed to a client that joins) with no counts.
    Progress {
        done: Option<usize>,
        total: Option<usize>,
        text: String,
    },
    /// Part `part` (from 0) of an outcome's stdout.
    Stdout {
        part: u32,
        text: String,
    },
    /// The command's stdout (after `parts` `stdout` frames, which come first) and exit code.
    /// `hybrid`: a query answered in hybrid mode with a vector from the embedding worker, the
    /// answers `status` counts as hybrid queries.
    Outcome {
        stdout: String,
        code: i32,
        parts: u32,
        #[serde(default)]
        hybrid: bool,
    },
    Report(Report),
    /// The job was cancelled by someone other than this client (`by`: `ace daemon cancel`,
    /// `ace daemon stop`, the watchdog).
    Cancelled {
        job: JobId,
        by: String,
    },
    Failed {
        reason: Reason,
        detail: String,
    },
}

impl DaemonFrame {
    /// A final frame ends the request.
    pub fn is_final(&self) -> bool {
        !matches!(
            self,
            DaemonFrame::Accepted { .. }
                | DaemonFrame::Alive
                | DaemonFrame::Stderr { .. }
                | DaemonFrame::Progress { .. }
                | DaemonFrame::Stdout { .. }
        )
    }
}

/// The answer to `status`, `jobs` or `cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "report", rename_all = "snake_case")]
pub enum Report {
    Status(DaemonStatus),
    Jobs {
        jobs: Vec<JobRow>,
    },
    Cancel {
        cancelled: Vec<JobId>,
        missing: Vec<JobId>,
    },
}

/// A live daemon's own account of itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub pid: u32,
    pub build: String,
    pub jobs_running: usize,
    pub served: Vec<Served>,
    /// Queries done in hybrid mode with a vector from the embedding worker.
    #[serde(default)]
    pub hybrid_served: u64,
    pub model_loads: u64,
    pub repos: Vec<RepoRow>,
    /// Bytes: the memory total and what open repositories are allotted of it.
    pub memory_total: u64,
    pub memory_allotted: u64,
    pub repos_opened: u64,
    /// Repositories released after their idle time.
    #[serde(default)]
    pub repos_released_idle: u64,
    pub connections_opened: u64,
    /// Requests the daemon answered `failed`, by reason.
    pub failed: Vec<FailedCount>,
}

/// Jobs that ended in `state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Served {
    pub kind: String,
    pub state: String,
    pub count: u64,
}

/// Requests answered `failed` for `reason`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedCount {
    pub reason: String,
    pub count: u64,
}

/// One open repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRow {
    pub index: PathBuf,
    /// Kept connections idle, and lent to jobs now.
    pub idle: usize,
    pub lent: usize,
    pub matrix_rows: Option<usize>,
}

/// One job as `ace daemon jobs` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRow {
    pub id: JobId,
    pub kind: String,
    pub command: String,
    pub argv: Vec<String>,
    pub state: String,
    /// `done/total unit`.
    pub progress: Option<String>,
    pub done: Option<usize>,
    pub total: Option<usize>,
    pub waits_for: Option<String>,
    pub root: Option<PathBuf>,
    pub clients: usize,
    pub detached: bool,
    /// A full index or rebuild: `ace daemon stop` waits for it.
    pub bulk: bool,
}
