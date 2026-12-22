//! The download orchestrator: the Rust counterpart of the Python client's huggingface_hub hook.
//! Per file it tries the swarm, then the Pirate Face web seed, then Hugging Face (or Hugging Face first),
//! checks the bytes against Hugging Face's fingerprint, and places them in the hub cache or a local dir.

pub mod context;
pub mod events;
mod file;
mod http;
pub mod plan;

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::stream::{self, StreamExt, TryStreamExt};
use tokio_util::sync::CancellationToken;

pub use events::{Event, EventSink, Source};
pub use plan::{Plan, PlanSource, PlannedFile};

use crate::api::SiteClient;
use crate::config::Config;
use crate::error::Result;
use crate::hf::{HfClient, Placement, RepoCache};

/// One download request.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub repo: String,
    /// Branch, tag or commit; "main" when None.
    pub revision: Option<String>,
    /// Only these files (exact paths). Empty means the whole repo.
    pub files: Vec<String>,
    /// Put files here instead of the hub cache.
    pub local_dir: Option<PathBuf>,
    /// Files downloaded at once; 0 means `Config::max_workers` (`PF_MAX_WORKERS`, default 8).
    pub concurrency: usize,
}

/// Files downloaded at once when a request does not say: the Python client's `pf download` fetches 8
/// at a time (huggingface_hub's snapshot_download default). `PF_MAX_WORKERS` overrides it.
pub const DEFAULT_CONCURRENCY: usize = 8;

/// Downloaded and checked files that may wait for the drive at once, on top of those downloading.
/// Each holds its lock file open, so this also bounds open files.
const SETTLING: usize = 64;

#[derive(Debug, Clone)]
pub struct FileOutcome {
    pub path: String,
    pub local: PathBuf,
    pub source: Source,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub repo: String,
    pub commit: String,
    /// The snapshot folder (hub cache) or the local dir.
    pub root: PathBuf,
    pub files: Vec<FileOutcome>,
}

/// Shared clients and settings for downloads. Cheap to clone.
#[derive(Clone)]
pub struct Downloader {
    pub(crate) config: Arc<Config>,
    pub(crate) site: Arc<SiteClient>,
    pub(crate) hf: Arc<HfClient>,
    pub(crate) webseed: reqwest::Client,
    pub(crate) events: EventSink,
    pub(crate) cancel: CancellationToken,
    pub(crate) durable: Arc<crate::util::durable::Durable>,
    #[cfg(feature = "torrent")]
    pub(crate) swarm: Arc<tokio::sync::OnceCell<Arc<crate::swarm::Swarm>>>,
}

impl Downloader {
    pub fn new(config: Config) -> Result<Self> {
        Ok(Downloader {
            site: Arc::new(SiteClient::new(&config)?),
            hf: Arc::new(HfClient::new(&config)?),
            webseed: crate::net::webseed_client()?,
            config: Arc::new(config),
            events: events::silent(),
            cancel: CancellationToken::new(),
            durable: Arc::default(),
            #[cfg(feature = "torrent")]
            swarm: Arc::new(tokio::sync::OnceCell::new()),
        })
    }

    pub fn with_events(mut self, sink: EventSink) -> Self {
        self.events = sink;
        self
    }

    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// Cancelling this token stops every download in progress.
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn site(&self) -> &SiteClient {
        &self.site
    }

    pub fn hf(&self) -> &HfClient {
        &self.hf
    }

    /// Resolve what `req` covers without downloading anything.
    pub async fn plan(&self, req: &Request) -> Result<Plan> {
        // Library and blocking callers skip the CLI's check; the repo becomes URL parts and cache folders.
        if !crate::util::patterns::is_repo(&req.repo) {
            return Err(crate::Error::Invalid(format!(
                "{:?} is not an owner/name repo id",
                req.repo
            )));
        }
        let resolved = plan::resolve_with(
            &self.hf,
            &self.site,
            &req.repo,
            req.revision.as_deref(),
            !self.config.disabled,
        )
        .await;
        let mut plan = match resolved {
            #[cfg(feature = "torrent")]
            Err(crate::Error::Unreachable(why)) if !self.config.disabled => {
                // Both Hugging Face and Pirate Face are down: the cached index is the last stand-in.
                match crate::index::mirror::listing(self, &req.repo).await {
                    Ok(Some(l)) => plan::from_listing(
                        &req.repo,
                        req.revision.as_deref().unwrap_or("main"),
                        l,
                        PlanSource::IndexStandIn,
                    )?,
                    _ => return Err(crate::Error::Unreachable(why)),
                }
            }
            other => other?,
        };
        plan::select(&mut plan, &req.files)?;
        Ok(plan)
    }

    /// Download a repo (or some of its files) and return where everything is.
    pub async fn download(&self, req: &Request) -> Result<Outcome> {
        let plan = self.plan(req).await?;
        let bytes = plan
            .files
            .iter()
            .filter_map(|f| f.size)
            .fold(0u64, u64::saturating_add);
        let from = match plan.source {
            PlanSource::HuggingFace => "Hugging Face",
            PlanSource::PirateFaceOnly => "Pirate Face (only Pirate Face has it)",
            PlanSource::ListingStandIn => "Pirate Face's listing (Hugging Face did not answer)",
            PlanSource::IndexStandIn => {
                "the cached index (Pirate Face and Hugging Face did not answer)"
            }
        };
        (self.events)(Event::Plan {
            repo: plan.repo.clone(),
            commit: plan.commit.clone(),
            files: plan.files.len(),
            bytes,
            from: from.into(),
        });
        let placement = match &req.local_dir {
            Some(dir) => {
                if let Some(bad) = plan
                    .files
                    .iter()
                    .find(|f| crate::hf::cache::is_local_reserved(&f.path))
                {
                    return Err(crate::Error::Unsafe(format!(
                        "{}: collides with local-dir metadata",
                        bad.path
                    )));
                }
                Placement::Local(dir.clone())
            }
            None => Placement::Cache(RepoCache::new(&self.config.hf_cache, &plan.repo)),
        };
        let ctx = if self.config.disabled || plan.private {
            None
        } else {
            match context::build_with_peers(self, &plan).await {
                Ok(c) => c,
                Err(e) => self.index_context(&plan, e).await,
            }
        };
        if ctx.as_ref().is_some_and(|c| self.skips_swarm(&plan, c)) {
            (self.events)(Event::Note(format!(
                "{}: nobody is seeding it right now; using Hugging Face",
                plan.repo
            )));
        }
        let concurrency = match req.concurrency {
            0 => self.config.max_workers,
            n => n,
        };
        // `concurrency` files download at once; up to `SETTLING` more wait for the drive, which would
        // otherwise hold a download slot for most of a small file's time.
        let slots = tokio::sync::Semaphore::new(concurrency);
        let files: Vec<FileOutcome> = stream::iter(plan.files.iter().cloned())
            .map(|f| self.fetch_file(&plan, ctx.as_ref(), &placement, f, &slots))
            .buffer_unordered(concurrency.saturating_add(SETTLING))
            .try_collect()
            .await?;
        if let Placement::Cache(c) = &placement {
            c.write_ref(&plan.revision, &plan.commit)?;
        }
        let mut files = files;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Outcome {
            repo: plan.repo.clone(),
            root: placement.root(&plan.commit),
            commit: plan.commit,
            files,
        })
    }

    /// The site could not answer: the cached index names the swarm instead, when it lists the repo.
    async fn index_context(&self, plan: &Plan, why: crate::Error) -> Option<context::SwarmContext> {
        #[cfg(feature = "torrent")]
        match crate::index::mirror::context(self, &plan.repo, plan.listing.as_ref()).await {
            Ok(Some(c)) => {
                (self.events)(Event::Note(format!(
                    "Pirate Face: {why}; using the cached index"
                )));
                return Some(c);
            }
            Ok(None) => {}
            Err(e) => (self.events)(Event::Note(format!("cached index: {e}"))),
        }
        #[cfg(not(feature = "torrent"))]
        let _ = plan;
        (self.events)(Event::Note(format!("Pirate Face: {why}")));
        None
    }

    /// One file, like hf_hub_download: returns its local path.
    pub async fn get(&self, repo: &str, revision: Option<&str>, path: &str) -> Result<PathBuf> {
        let req = Request {
            repo: repo.into(),
            revision: revision.map(Into::into),
            files: vec![path.into()],
            ..Request::default()
        };
        let out = self.download(&req).await?;
        Ok(out
            .files
            .into_iter()
            .next()
            .map(|f| f.local)
            .unwrap_or(out.root))
    }
}
