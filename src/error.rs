//! One error type for the library. Variants keep the distinctions the download path depends on:
//! "the site is down" (`Unreachable`) is never the same answer as "the repo is not listed".

use std::path::PathBuf;

/// Result alias used across the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Pirate Face (or another remote) gave no answer: connection failure, timeout, 5xx, rate limiting.
    #[error("could not reach {0}")]
    Unreachable(String),
    /// The remote answered, and the answer could not be read. Not an outage.
    #[error("{0}")]
    Unreadable(String),
    /// A torrent lists a path this client refuses to write.
    #[error("{0}")]
    Unsafe(String),
    /// The swarm's torrent does not carry this file.
    #[error("{0} is not in the torrent")]
    NotInTorrent(String),
    /// No swarm can serve this request; the caller should fall back (usually to Hugging Face).
    #[error("{0}")]
    Unavailable(String),
    /// The site wants licence terms accepted on the web first.
    #[error("accept the license terms at {0}")]
    LicenseRequired(String),
    /// No bytes arrived for too long, or no peer sent metadata in time.
    #[error("{0}")]
    Timeout(String),
    /// Downloaded bytes did not match the expected fingerprint.
    #[error("{path}: expected {expected}, got {actual}")]
    Verify {
        path: String,
        expected: String,
        actual: String,
    },
    /// Bad user input (flags, repo ids, sizes).
    #[error("{0}")]
    Invalid(String),
    /// Hugging Face answered with an error for a repo or file.
    #[error("{0}")]
    NotFound(String),
    /// The operation was cancelled by the caller.
    #[error("cancelled")]
    Cancelled,
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    IoBare(#[from] std::io::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    /// A seed, submit or restore step refused to go on; the message says why and what to do.
    #[error("{0}")]
    Refused(String),
    /// `-y` and no torrent client answered: nothing was submitted; the user has to open the .torrent.
    #[error("no torrent client answered for {repo}; open {} and save to {}", torrent.display(), save_dir.display())]
    NeedsYou {
        repo: String,
        torrent: PathBuf,
        save_dir: PathBuf,
    },
    /// The site rate-limited a submission (the CLI exits 75 so batch scripts can stop).
    #[error("{0}")]
    RateLimited(String),
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// Attach a path to an I/O error, so messages say which file failed.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }

    /// True when a fallback source should be tried (as opposed to a user error or cancellation).
    pub fn is_fallback(&self) -> bool {
        !matches!(self, Error::Cancelled | Error::Invalid(_))
    }
}

/// Extension to turn `io::Result` into `Result` with the path attached.
pub trait IoContext<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T> {
        self.map_err(|e| Error::io(path, e))
    }
}
