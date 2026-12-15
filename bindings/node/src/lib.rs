//! Node.js bindings over `pirateface_bindings_shared::Core`. Every call returns a Promise; work runs
//! on the client's own tokio runtime, never on the JS thread.
//!
//! Errors are JS `Error`s whose message starts with the stable code shared with the other bindings,
//! then `: ` (`invalid: ...`, `unreachable: ...`, `license_required: ...`). napi only carries its own
//! status as `err.code`: `Cancelled` for cancellations, `GenericFailure` otherwise.

mod types;

use std::sync::Arc;

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;
use pirateface_bindings_shared::{BindError, CancelHandle, Core, Listener};

pub use types::*;

fn js_error(e: BindError) -> napi::Error {
    let status = match e.code {
        "cancelled" => Status::Cancelled,
        _ => Status::GenericFailure,
    };
    napi::Error::new(status, e.to_string())
}

/// `(event) => void`, called on the JS thread. (Spelled out in signatures: napi's TypeScript
/// generator does not resolve type aliases.)
///
/// The queue to the JS thread holds 256 events (napi's default, 0, is unbounded). The shared core
/// calls this from the download's own delivery thread, never a runtime thread, so a blocking call
/// is safe: when a slow listener fills the queue, only delivery waits (progress piles up as one
/// pending total per file meanwhile), never the download.
fn listener(
    cb: Option<Arc<ThreadsafeFunction<Event, (), Event, Status, false, false, 256>>>,
) -> Option<Listener> {
    cb.map(|cb| {
        Arc::new(move |e: pirateface_bindings_shared::EventData| {
            // Ok, or Closing: the JS environment is shutting down and no one is left to tell. A
            // listener's trouble must never fail the download itself.
            let _ = cb.call(e.into(), ThreadsafeFunctionCallMode::Blocking);
        }) as Listener
    })
}

/// Cancels the calls it is passed to. One token can be shared by several calls.
#[napi]
#[derive(Default)]
pub struct CancelToken(CancelHandle);

#[napi]
impl CancelToken {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self::default()
    }

    #[napi]
    pub fn cancel(&self) {
        self.0.cancel();
    }

    #[napi]
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

fn handle(t: Option<&CancelToken>) -> Option<&CancelHandle> {
    t.map(|t| &t.0)
}

/// A Pirate Face download client. Create one and share it.
#[napi]
pub struct Client {
    core: Core,
}

#[napi]
impl Client {
    /// Settings come from the environment, like the `pf` CLI, then `options` on top.
    #[napi(constructor)]
    pub fn new(options: Option<ClientOptions>) -> Result<Self> {
        let core = Core::new(&options.unwrap_or_default().into()).map_err(js_error)?;
        Ok(Client { core })
    }

    /// Stop every call in progress (they reject with code `cancelled`). Later calls still run.
    #[napi]
    pub fn cancel_all(&self) {
        self.core.cancel_all();
    }

    /// What a request covers (commit, files, sizes, fingerprints), without downloading.
    #[napi]
    pub async fn plan(
        &self,
        request: DownloadRequest,
        cancel: Option<&CancelToken>,
    ) -> Result<Plan> {
        let out = self.core.plan(request.into(), handle(cancel)).await;
        out.map(Into::into).map_err(js_error)
    }

    /// Download a repo (or some of its files) into the hub cache or `request.localDir`.
    #[napi]
    pub async fn download(
        &self,
        request: DownloadRequest,
        on_event: Option<Arc<ThreadsafeFunction<Event, (), Event, Status, false, false, 256>>>,
        cancel: Option<&CancelToken>,
    ) -> Result<Outcome> {
        let out = self
            .core
            .download(request.into(), listener(on_event), handle(cancel))
            .await;
        out.map(Into::into).map_err(js_error)
    }

    /// One file, like `hf_hub_download`: resolves to its local path.
    #[napi]
    pub async fn get(
        &self,
        repo: String,
        path: String,
        revision: Option<String>,
        on_event: Option<Arc<ThreadsafeFunction<Event, (), Event, Status, false, false, 256>>>,
        cancel: Option<&CancelToken>,
    ) -> Result<String> {
        self.core
            .get(repo, revision, path, listener(on_event), handle(cancel))
            .await
            .map_err(js_error)
    }

    /// The site's answer for a repo (optionally one quant of it).
    #[napi]
    pub async fn lookup(
        &self,
        repo: String,
        quant: Option<String>,
        cancel: Option<&CancelToken>,
    ) -> Result<Lookup> {
        let out = self.core.lookup(repo, quant, handle(cancel)).await;
        out.map(Into::into).map_err(js_error)
    }
}
