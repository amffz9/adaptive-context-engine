//! The engine's error constructors, shared by every command module.

use ace_core::envelope::{CliError, ErrorCode};
use ace_store::{InUse, StoreError};

/// An unexpected failure (exit code 1).
pub(crate) fn internal(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::Internal, message)
}

/// A request the caller got wrong (exit code 2).
pub(crate) fn usage(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::Usage, message)
}

/// Work stopped because its token was cancelled (exit code 130).
pub(crate) fn cancelled() -> CliError {
    CliError::new(ErrorCode::Cancelled, "cancelled")
}

/// A deleting command found the index held by a host and deleted nothing (exit code 1).
pub(crate) fn in_use(refusal: &InUse) -> CliError {
    CliError::new(ErrorCode::InUse, refusal.to_string())
}

/// A store failure, reported as internal with the store's own message; an interrupted statement
/// or a stopped lock wait is [`cancelled`], an index a host holds is [`in_use`].
pub(crate) fn store_error(error: StoreError) -> CliError {
    match error {
        StoreError::Cancelled => cancelled(),
        StoreError::InUse(refusal) => in_use(&refusal),
        other => internal(other.to_string()),
    }
}

/// An I/O failure, reported as internal with its message; a deletion refused by an in-use mark
/// ([`InUse::into_io`]) is [`in_use`].
pub(crate) fn io_failure(error: &std::io::Error) -> CliError {
    match InUse::from_io(error) {
        Some(refusal) => in_use(refusal),
        None => internal(error.to_string()),
    }
}
