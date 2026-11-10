//! Hand-written argument parser. Packet P8.
//! Contract: `plans/rust-port/contracts/front-end.md`.

use ace_core::request::Request;

/// A usage error from parsing; becomes an envelope with command `help`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
}

/// Parses `argv` without the program name.
pub fn parse_args(argv: &[String]) -> Result<Request, ParseError> {
    let _ = argv;
    unimplemented!("packet P8")
}
