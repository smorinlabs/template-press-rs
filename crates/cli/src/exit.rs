//! POSIX process exit-code taxonomy (`R67`, `OV-18`).

use std::process::ExitCode;

/// Process exit-code taxonomy from the org CLI Design Standard R6.1 (`R67`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Exit {
    /// Successful completion (`0`).
    Success = 0,
    /// A check or step failed, or an unexpected failure (`1`).
    Runtime = 1,
    /// Command usage, configuration, or precondition error (`2`).
    Usage = 2,
    /// Interrupted by `SIGINT` or Ctrl-C (`130`).
    SigInt = 130,
    /// Terminated by `SIGTERM` (`143`).
    SigTerm = 143,
}

impl Exit {
    /// Return the numeric POSIX exit code for this taxonomy variant.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

impl From<Exit> for ExitCode {
    fn from(value: Exit) -> Self {
        Self::from(value.code())
    }
}
