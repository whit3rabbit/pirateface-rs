//! What every pirateface binding shares: options, plain data, stable error codes, and [`Core`], a
//! client that owns its own tokio runtime so any host (Swift, a JS event loop, a C thread) can drive it.
//!
//! Bindings expose the download side only (plan, download, get, lookup, cancel). Seeding, submitting
//! and restoring send data to the site behind the CLI's confirmation prompts and stay out of here.

pub mod data;
pub mod delivery;
pub mod error;
pub mod events;
pub mod limits;
pub mod options;

use std::future::Future;
use std::sync::{Arc, Mutex};

use pirateface::Config;
use pirateface::download::Downloader;
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

pub use data::{EventData, LookupData, OutcomeData, PlanData, RequestData};
pub use error::{BindError, BindResult};
pub use options::ClientOptions;

/// Receives download events, on a delivery thread of the call's own (never a runtime thread), one at
/// a time and in order. A slow listener delays later events, not the download; the call returns
/// once every event has been handed over.
pub type Listener = Arc<dyn Fn(EventData) + Send + Sync>;

/// Cancels one call (or several, if shared). Cancelling the client cancels these too.
#[derive(Clone, Debug, Default)]
pub struct CancelHandle(CancellationToken);

impl CancelHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

pub struct Core {
    // Field order matters: the downloader (and its swarm) drop before the runtime that drives them.
    dl: Downloader,
    /// Parent of every call's token. `cancel_all` cancels it and puts a fresh one in its place.
    client_token: Mutex<CancellationToken>,
    rt: Option<Runtime>,
}

impl Drop for Core {
    fn drop(&mut self) {
        // A host may drop the client from inside an async context (a JS callback, a Swift task);
        // a plain runtime drop would panic there.
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl Core {
    /// Settings from the environment (as the `pf` CLI reads them), then `options` on top.
    pub fn new(options: &ClientOptions) -> BindResult<Self> {
        let mut config = Config::from_env()?;
        options.apply(&mut config)?;
        Self::with_config(config)
    }

    /// A fully built `Config`, for Rust callers and tests.
    pub fn with_config(config: Config) -> BindResult<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("pirateface")
            .enable_all()
            .build()
            .map_err(|e| BindError::new("io", format!("could not start the runtime: {e}")))?;
        // reqwest clients are built inside the runtime so their connection pools belong to it.
        let dl = rt.block_on(async { Downloader::new(config) })?;
        Ok(Core {
            dl,
            client_token: Mutex::new(CancellationToken::new()),
            rt: Some(rt),
        })
    }

    pub fn downloader(&self) -> &Downloader {
        &self.dl
    }

    /// Stop every call in progress; they fail with `cancelled`. Calls made afterwards still run.
    pub fn cancel_all(&self) {
        let mut t = self
            .client_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        t.cancel();
        *t = CancellationToken::new();
    }

    /// A handle to cancel one call.
    pub fn new_cancel(&self) -> CancelHandle {
        CancelHandle(CancellationToken::new())
    }

    fn handle(&self) -> BindResult<tokio::runtime::Handle> {
        self.rt
            .as_ref()
            .map(|rt| rt.handle().clone())
            .ok_or_else(|| BindError::new("other", "the client is closed"))
    }

    /// The token for one call: a child of the client's, also cancelled by `cancel` when given.
    fn call_token(&self, cancel: Option<&CancelHandle>) -> BindResult<CancellationToken> {
        let token = self
            .client_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .child_token();
        if let Some(h) = cancel {
            // Already cancelled: settle it now rather than racing the watcher task.
            if h.is_cancelled() {
                token.cancel();
                return Ok(token);
            }
            let (h, t) = (h.0.clone(), token.clone());
            self.handle()?.spawn(async move {
                tokio::select! {
                    _ = h.cancelled() => t.cancel(),
                    _ = t.cancelled() => {}
                }
            });
        }
        Ok(token)
    }

    /// Run `fut` on this client's runtime and wait for it from any executor. Dropping the returned
    /// future cancels the call (a cancelled Kotlin coroutine or Python task), and the library then
    /// stops at its next check, as with `cancel`.
    async fn run<T, F>(&self, token: CancellationToken, fut: F) -> BindResult<T>
    where
        T: Send + 'static,
        F: Future<Output = BindResult<T>> + Send + 'static,
    {
        // Cancelled before it started: answer now, before any request goes out.
        if token.is_cancelled() {
            return Err(pirateface::Error::Cancelled.into());
        }
        let task = self.handle()?.spawn(fut);
        let guard = token.drop_guard();
        let out = task.await;
        // Finished: cancel this call's own token so its cancel-handle watcher task exits too.
        let token = guard.disarm();
        token.cancel();
        out.map_err(|e| BindError::new("other", format!("download task failed: {e}")))?
    }

    /// Plan-only calls never write, so they can simply stop waiting when cancelled.
    async fn until_cancelled<T, F>(token: CancellationToken, fut: F) -> BindResult<T>
    where
        F: Future<Output = BindResult<T>>,
    {
        tokio::select! {
            _ = token.cancelled() => Err(pirateface::Error::Cancelled.into()),
            out = fut => out,
        }
    }

    /// What `req` covers, without downloading.
    pub async fn plan(
        &self,
        req: RequestData,
        cancel: Option<&CancelHandle>,
    ) -> BindResult<PlanData> {
        req.validate()?;
        let token = self.call_token(cancel)?;
        let dl = self.dl.clone();
        let work = async move { Ok(dl.plan(&req.to_request()).await?.into()) };
        self.run(token.clone(), Self::until_cancelled(token, work))
            .await
    }

    /// Download a repo (or some of its files) into the hub cache or `req.local_dir`.
    pub async fn download(
        &self,
        req: RequestData,
        listener: Option<Listener>,
        cancel: Option<&CancelHandle>,
    ) -> BindResult<OutcomeData> {
        req.validate()?;
        let token = self.call_token(cancel)?;
        let mut dl = self.dl.clone().with_cancel(token.clone());
        // The listener runs on its own thread (see `delivery`): a slow one must never stall the
        // download. Dropped with this future if the call is abandoned, which discards its queue.
        let delivery = listener.map(delivery::Delivery::start).transpose()?;
        if let Some(d) = &delivery {
            let l = events::throttle(d.sink(), events::PROGRESS_EVERY);
            dl = dl.with_events(Arc::new(move |e| l(e.into())));
        }
        let work = async move { dl.download(&req.to_request()).await?.try_into() };
        let out = self.run(token, work).await;
        if let Some(d) = delivery {
            // Every event is handed over before the result, unless the call was cancelled: then
            // what is still queued is dropped rather than making the caller wait on the listener.
            // (Not `token.is_cancelled()`: `run` cancels the token on every exit.)
            let cancelled = matches!(&out, Err(e) if e.code == "cancelled");
            d.finish(&self.handle()?, cancelled).await;
        }
        out
    }

    /// One file, like `hf_hub_download`: its local path.
    pub async fn get(
        &self,
        repo: String,
        revision: Option<String>,
        path: String,
        listener: Option<Listener>,
        cancel: Option<&CancelHandle>,
    ) -> BindResult<String> {
        let req = RequestData {
            repo,
            revision,
            files: vec![path],
            ..RequestData::default()
        };
        let out = self.download(req, listener, cancel).await?;
        Ok(match out.files.into_iter().next() {
            Some(f) => f.local,
            None => out.root,
        })
    }

    /// The site's answer for a repo (optionally one quant of it).
    pub async fn lookup(
        &self,
        repo: String,
        quant: Option<String>,
        cancel: Option<&CancelHandle>,
    ) -> BindResult<LookupData> {
        if !pirateface::util::patterns::is_repo(&repo) {
            return Err(BindError::invalid(format!(
                "{repo:?} is not an owner/name repo id"
            )));
        }
        if let Some(q) = &quant {
            limits::check_len("quant", q, limits::MAX_FIELD_BYTES)?;
        }
        let token = self.call_token(cancel)?;
        let dl = self.dl.clone();
        let work = async move { Ok(dl.site().lookup(&repo, quant.as_deref()).await?.into()) };
        self.run(token.clone(), Self::until_cancelled(token, work))
            .await
    }

    /// Block the calling thread on `fut`, for hosts without an async runtime (the C binding).
    /// Refused on a thread that is already inside a tokio runtime, where blocking would deadlock.
    pub fn block_on<T>(&self, fut: impl Future<Output = BindResult<T>>) -> BindResult<T> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(BindError::new(
                "other",
                "blocking call made from inside an async runtime; use the async API",
            ));
        }
        self.handle()?.block_on(fut)
    }
}
