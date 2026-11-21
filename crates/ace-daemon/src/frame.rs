//! Frames: a 4-byte little-endian length, then that many bytes of UTF-8 JSON (at most
//! [`MAX_FRAME`]), `{"v": <protocol version>, "msg": <message>}`. The same framing carries the
//! embedding worker's pipes ([`crate::embed_link::wire`]) and the daemon's sockets
//! ([`crate::protocol`]); each names its own version.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

/// The largest frame body.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// A frame: the version and one message.
#[derive(Debug, Serialize, Deserialize)]
struct Frame<T> {
    v: u32,
    msg: T,
}

/// Why a frame could not be read.
#[derive(Debug)]
pub enum FrameError {
    Io(std::io::Error),
    /// Too long, not JSON of the expected shape, or another protocol version.
    Malformed(String),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Io(error) => write!(f, "{error}"),
            FrameError::Malformed(detail) => write!(f, "malformed frame: {detail}"),
        }
    }
}

/// One frame's bytes, length first.
pub fn encode<T: Serialize>(version: u32, msg: &T) -> std::io::Result<Vec<u8>> {
    let body = serde_json::to_vec(&Frame { v: version, msg })
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if body.len() > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("a frame of {} bytes is over the limit", body.len()),
        ));
    }
    let length = u32::try_from(body.len())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let mut bytes = Vec::with_capacity(body.len() + 4);
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

/// Writes one frame and flushes.
pub fn write<T: Serialize>(out: &mut dyn Write, version: u32, msg: &T) -> std::io::Result<()> {
    out.write_all(&encode(version, msg)?)?;
    out.flush()
}

/// Reads one frame of protocol `version`: `None` at the end of input between frames. A length
/// over [`MAX_FRAME`] is refused without reading the body.
pub fn read<T: DeserializeOwned>(
    input: &mut dyn Read,
    version: u32,
) -> Result<Option<T>, FrameError> {
    let mut length = [0u8; 4];
    let mut filled = 0;
    while filled < length.len() {
        match input.read(&mut length[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => {
                return Err(FrameError::Io(std::io::ErrorKind::UnexpectedEof.into()));
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(FrameError::Io(error)),
        }
    }
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_FRAME {
        return Err(FrameError::Malformed(format!(
            "a frame of {length} bytes is over the limit"
        )));
    }
    let mut body = vec![0u8; length];
    input.read_exact(&mut body).map_err(FrameError::Io)?;
    let frame: Frame<T> =
        serde_json::from_slice(&body).map_err(|error| FrameError::Malformed(error.to_string()))?;
    if frame.v != version {
        return Err(FrameError::Malformed(format!(
            "protocol {} (this build speaks {version})",
            frame.v
        )));
    }
    Ok(Some(frame.msg))
}
