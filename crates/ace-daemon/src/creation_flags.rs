//! The Windows process creation flags (`CreateProcessW`) this crate starts processes with.

/// A console of its own that is never shown. Console programs it starts (`git`) share that hidden
/// console instead of opening a window, and no terminal's close or Ctrl-C reaches it.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// No console at all. A console program it starts without [`CREATE_NO_WINDOW`] would open a
/// window, so only the trampoline runs this way: it starts the daemon, with [`CREATE_NO_WINDOW`],
/// and nothing else.
#[cfg(ace_inherit_handles)]
pub const DETACHED_PROCESS: u32 = 0x0000_0008;
/// A process group of its own: Ctrl-C and Ctrl-Break sent to the starter's group miss it.
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
