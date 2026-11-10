//! JSON and text renderers for envelopes. Packet P8.
//! Contract: `plans/rust-port/contracts/front-end.md`.

use ace_core::envelope::Envelope;

/// 2-space pretty JSON plus a newline.
pub fn render_json(envelope: &Envelope) -> String {
    let _ = envelope;
    unimplemented!("packet P8")
}

/// Text output for a command's envelope, trimmed and newline-terminated.
pub fn render_text(envelope: &Envelope) -> String {
    let _ = envelope;
    unimplemented!("packet P8")
}
