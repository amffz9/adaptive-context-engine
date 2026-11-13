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

/// A store failure, reported as internal with the store's own message.
pub(crate) fn store_error(error: StoreError) -> CliError {
    internal(error.to_string())
}
