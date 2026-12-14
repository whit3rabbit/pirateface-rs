//! One error shape for every binding: a stable machine code plus a printable message.
//! Codes are part of the bindings' public contract; add new ones, never rename.

use pirateface::Error;
use pirateface::util::text::printable;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BindError {
    /// Stable code, e.g. `unreachable`, `license_required`, `cancelled`.
    pub code: &'static str,
    /// Human-readable, with terminal control characters escaped (it can quote remote text).
    pub message: String,
}

impl BindError {
    pub fn new(code: &'static str, message: impl AsRef<str>) -> Self {
        BindError {
            code,
            message: printable(message.as_ref()).into_owned(),
        }
    }

    pub fn invalid(message: impl AsRef<str>) -> Self {
        Self::new("invalid", message)
    }
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for BindError {}

/// The code for a library error. `Error` is non-exhaustive, so anything new maps to `other` until
/// it gets a code of its own.
pub fn code(e: &Error) -> &'static str {
    match e {
        Error::Unreachable(_) => "unreachable",
        Error::Unreadable(_) => "unreadable",
        Error::Unsafe(_) => "unsafe",
        Error::NotInTorrent(_) => "not_in_torrent",
        Error::Unavailable(_) => "unavailable",
        Error::LicenseRequired(_) => "license_required",
        Error::Timeout(_) => "timeout",
        Error::Verify { .. } => "verify",
        Error::Invalid(_) => "invalid",
        Error::NotFound(_) => "not_found",
        Error::Cancelled => "cancelled",
        Error::Io { .. } | Error::IoBare(_) => "io",
        Error::Http(_) => "http",
        Error::Refused(_) => "refused",
        Error::RateLimited(_) => "rate_limited",
        _ => "other",
    }
}

impl From<Error> for BindError {
    fn from(e: Error) -> Self {
        BindError::new(code(&e), e.to_string())
    }
}

pub type BindResult<T> = Result<T, BindError>;
