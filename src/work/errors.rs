//! Why one job or poll of `pf work` did not finish. The runner picks its pause (or exit) by kind, the way
//! the Python client picks it by exception class, so the kinds are kept apart here.

use crate::error::Error;

#[derive(Debug, Clone, thiserror::Error)]
pub enum WorkError {
    /// No answer this lane can act on: the site or Hugging Face could not be reached, or answered
    /// something the client cannot use (a 409 naming no lease). Not a job failure: pause and retry.
    #[error("{0}")]
    Unreachable(String),
    /// The build lost its lease (lapsed, taken away, or not renewable in time). The job goes back to the
    /// queue and may come back to this lane, so its finished files are kept.
    #[error("{0}")]
    LeaseLost(String),
    /// The site leased a job bigger than --max-size asked for. Skipped with a pause: the same row may be
    /// offered again, so retrying it at once only spins. The lease is kept to lapse on its own.
    #[error("{0}")]
    Oversize(String),
    /// A 409 naming a lease this account holds that no checkpoint here names. The lane does not release
    /// it (a release carries no proof of who holds it, so it could cancel another worker's build); it
    /// waits one pause longer than the site's 10-minute lapse instead.
    #[error("{0}")]
    LeaseHeld(String),
    /// The job failed: the source bytes or the build did not check out, or Hugging Face refused.
    #[error("{0}")]
    Failed(String),
    /// A refusal that stops the run (the Python client's SeedError): a lease refused outright, an
    /// oversized .torrent.
    #[error("{0}")]
    Refused(String),
    /// A local failure (disk full, unreadable checkpoint folder): the run stops with the message.
    #[error("{0}")]
    Local(String),
    /// A saved checkpoint that does not check out. Rebuilt from scratch when there was one to discard.
    #[error("{0}")]
    Checkpoint(String),
    /// The run was stopped (Ctrl-C, or a parallel stream's sibling failed).
    #[error("stopped")]
    Stopped,
}

impl WorkError {
    /// Wrap as an io::Error, so a failure deep in a stream read comes back out of the hasher intact.
    pub(crate) fn into_io(self) -> std::io::Error {
        std::io::Error::other(self)
    }

    /// The WorkError inside an io::Error from a stream, or a local failure for any other I/O error.
    pub(crate) fn from_io(e: std::io::Error, path: &str) -> Self {
        if e.get_ref().is_some_and(|r| r.is::<WorkError>()) {
            if let Some(w) = e.into_inner().and_then(|b| b.downcast::<WorkError>().ok()) {
                return *w;
            }
            return WorkError::Local(format!("{path}: read failed"));
        }
        if matches!(
            e.kind(),
            std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidData
        ) {
            return WorkError::Checkpoint(format!("{path}: {e}"));
        }
        WorkError::Local(format!("{path}: {e}"))
    }
}

impl From<Error> for WorkError {
    fn from(e: Error) -> Self {
        match e {
            Error::Refused(m) | Error::RateLimited(m) => WorkError::Refused(m),
            Error::Cancelled => WorkError::Stopped,
            other => WorkError::Local(other.to_string()),
        }
    }
}

impl From<WorkError> for Error {
    fn from(e: WorkError) -> Self {
        match e {
            WorkError::Stopped => Error::Cancelled,
            other => Error::Refused(other.to_string()),
        }
    }
}

pub type WorkResult<T> = std::result::Result<T, WorkError>;
