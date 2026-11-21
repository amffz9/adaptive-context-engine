//! The engine's error constructors, shared by every command module.

use ace_core::envelope::{CliError, ErrorCode};
use ace_store::StoreError;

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

/// A store failure, reported as internal with the store's own message; an interrupted statement
/// or a stopped lock wait is [`cancelled`].
pub(crate) fn store_error(error: StoreError) -> CliError {
    match error {
        StoreError::Cancelled => cancelled(),
        other => internal(other.to_string()),
    }
}
