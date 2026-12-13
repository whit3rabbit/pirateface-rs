//! A synchronous facade over [`Downloader`] for callers without an async runtime (turbospark's
//! `reqwest::blocking` code paths, build scripts, plain CLIs).
//!
//! It owns a small multi-thread tokio runtime, so the BitTorrent session keeps working between calls.
//! Do not call it from inside an async context: tokio refuses to block a runtime thread.
//!
//! ```no_run
//! # fn main() -> pirateface::Result<()> {
//! let pf = pirateface::blocking::Client::from_env()?;
//! let config = pf.get("Qwen/Qwen3-0.6B", None, "config.json")?;
//! println!("{}", config.display());
//! # Ok(())
//! # }
//! ```

use std::path::PathBuf;

use crate::api::SiteAnswer;
use crate::config::Config;
use crate::download::{Downloader, EventSink, Outcome, Plan, Request};
use crate::error::{Error, Result};

pub struct Client {
    // Field order matters: the downloader (and its swarm) drop before the runtime that drives them.
    dl: Downloader,
    rt: tokio::runtime::Runtime,
}

impl Client {
    /// Settings from the environment, like the `pf` CLI (PF_*, HF_TOKEN, HF_HUB_CACHE, ...).
    pub fn from_env() -> Result<Self> {
        Self::new(Config::from_env()?)
    }

    pub fn new(config: Config) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("pirateface")
            .enable_all()
            .build()
            .map_err(Error::IoBare)?;
        // reqwest clients are built inside the runtime so their connection pools belong to it.
        let dl = rt.block_on(async { Downloader::new(config) })?;
        Ok(Client { dl, rt })
    }

    /// Receive progress, fallback and note events (called from runtime threads).
    pub fn with_events(mut self, sink: EventSink) -> Self {
        self.dl = self.dl.with_events(sink);
        self
    }

    /// The async downloader underneath, for callers that also have async code.
    pub fn downloader(&self) -> &Downloader {
        &self.dl
    }

    /// Stop every download in progress (their calls return `Error::Cancelled`).
    pub fn cancel(&self) {
        self.dl.cancel_token().cancel();
    }

    /// What `req` covers, without downloading.
    pub fn plan(&self, req: &Request) -> Result<Plan> {
        self.rt.block_on(self.dl.plan(req))
    }

    /// Download a repo (or some of its files) into the hub cache or `req.local_dir`.
    pub fn download(&self, req: &Request) -> Result<Outcome> {
        self.rt.block_on(self.dl.download(req))
    }

    /// One file, like `hf_hub_download`: its path in the hub cache.
    pub fn get(&self, repo: &str, revision: Option<&str>, path: &str) -> Result<PathBuf> {
        self.rt.block_on(self.dl.get(repo, revision, path))
    }

    /// The site's raw answer for a repo.
    pub fn lookup(&self, repo: &str, quant: Option<&str>) -> Result<SiteAnswer> {
        self.rt.block_on(self.dl.site().lookup(repo, quant))
    }
}
