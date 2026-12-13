//! What a download reports while it runs. The library never prints; the CLI renders these.

use std::sync::Arc;

/// Where a file's bytes came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// Already on disk for this commit.
    Cached,
    /// BitTorrent peers (Pirate Face seeders).
    Swarm,
    /// The torrent's BEP 19 web seed on pirateface.co.
    WebSeed,
    HuggingFace,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Cached => "cache",
            Source::Swarm => "swarm",
            Source::WebSeed => "web seed",
            Source::HuggingFace => "Hugging Face",
        }
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    /// The repo resolved: commit, file count, total bytes, and where the file list came from.
    Plan {
        repo: String,
        commit: String,
        files: usize,
        bytes: u64,
        from: String,
    },
    FileStart {
        path: String,
        size: Option<u64>,
        source: Source,
    },
    Progress {
        path: String,
        done: u64,
        size: Option<u64>,
    },
    /// A source failed for this file and the next one is being tried.
    Fallback {
        path: String,
        from: Source,
        reason: String,
    },
    FileDone {
        path: String,
        source: Source,
        size: u64,
    },
    /// A fact worth one line (not listed, licence needed, rescue requested...).
    Note(String),
}

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

pub fn silent() -> EventSink {
    Arc::new(|_| {})
}
