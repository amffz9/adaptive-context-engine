//! What every adapter does with one request: register it with the core, let the adapter confirm
//! its client is still there, then run the new job, follow the joined one, or answer the refusal.
//! The MCP adapter (`ace mcp`) and the socket adapter ([`crate::serve`]) differ only in how they
//! learn that a client has gone, which is the `begin` callback of [`answer`].

use crate::Core;
use crate::jobs::Ticket;
use crate::runner::{Outcome, Request};

/// Who answered a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A job of the core (a new one, or a running long command joined).
    Served,
    /// The core refused it: another long command runs on the repository.
    Refused,
    /// The core took no job: it is full, draining or closing. The client runs it elsewhere.
    Busy,
}

impl Route {
    pub fn as_str(self) -> &'static str {
        match self {
            Route::Served => "served",
            Route::Refused => "refused",
            Route::Busy => "busy",
        }
    }
}

/// A request's outcome and who produced it; no outcome when the core was busy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub outcome: Option<Outcome>,
    pub route: Route,
}

/// What became of the request's job before it ran (`New`) or was followed (`Joined`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registered {
    New,
    Joined,
}

/// What the adapter decided once the job was registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Begin {
    /// The client is there: run or follow the job.
    Follow,
    /// The client interrupted (an MCP cancellation, a socket client gone before its `ok` on a
    /// new job): the job is cancelled when this client is its only one.
    Interrupt,
    /// The client is gone and leaves the job running for its other clients (a socket client gone
    /// before its `ok` on a joined long command).
    Leave,
}

/// Registers `request` with `core` and answers it on this thread. `begin` is called once a job
/// is registered (new or joined), before it runs or is followed, with the client's hold on it.
/// A new job is always run, so it ends (at once when `begin` cancelled it); a joined one is
/// followed while this client stays, and answers the refusal once it has left.
pub fn answer(
    core: &Core,
    request: &Request,
    begin: impl FnOnce(&Ticket, Registered) -> Begin,
) -> Answer {
    let Ok(registration) = core.register(request) else {
        return Answer {
            outcome: None,
            route: Route::Busy,
        };
    };
    let decide = |ticket: &Ticket, registered| match begin(ticket, registered) {
        Begin::Follow => {}
        Begin::Interrupt => core.interrupt(ticket),
        Begin::Leave => core.leave(ticket),
    };
    match registration {
        crate::Registration::New(ticket) => {
            decide(&ticket, Registered::New);
            Answer {
                outcome: Some(core.run(&ticket, request)),
                route: Route::Served,
            }
        }
        crate::Registration::Joined(ticket) => {
            decide(&ticket, Registered::Joined);
            match core.wait(&ticket) {
                Some(outcome) => Answer {
                    outcome: Some(outcome),
                    route: Route::Served,
                },
                None => Answer {
                    outcome: Some(Core::refusal(&ticket.job)),
                    route: Route::Refused,
                },
            }
        }
        crate::Registration::Refused(running) => Answer {
            outcome: Some(Core::refusal(&running)),
            route: Route::Refused,
        },
    }
}
