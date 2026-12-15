//! Swift, Kotlin and Python bindings (UniFFI) over `pirateface_bindings_shared::Core`.
//!
//! Calls are async in every language; each runs on the client's own tokio runtime, so the host needs
//! none. Cancelling a Kotlin coroutine or Python task drops the call. Swift `Task.cancel` does not
//! reach Rust (the generated code has no handler): use a `CancelToken` there.

mod types;

use std::sync::Arc;

use pirateface_bindings_shared::{CancelHandle, Core, Listener};

pub use types::*;

uniffi::setup_scaffolding!();

/// Receives download events, on a background thread. Keep it quick (hop to the main thread for UI).
/// An exception it raises is dropped: the download goes on.
#[uniffi::export(with_foreign)]
pub trait EventListener: Send + Sync {
    fn on_event(&self, event: Event) -> Result<(), ListenerError>;
}

/// What a listener's exception becomes on the Rust side. Without a `Result`, UniFFI panics on a
/// foreign exception, which would abort the download task the event came from.
#[derive(Debug, Clone, thiserror::Error, uniffi::Error)]
pub enum ListenerError {
    #[error("{message}")]
    Failed { message: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for ListenerError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        ListenerError::Failed { message: e.reason }
    }
}

fn listener(l: Option<Arc<dyn EventListener>>) -> Option<Listener> {
    l.map(|l| {
        Arc::new(move |e: pirateface_bindings_shared::EventData| {
            // A listener's failure is the host's to report; it never stops the download.
            let _ = l.on_event(e.into());
        }) as Listener
    })
}

/// Cancels the calls it is passed to. One token can be shared by several calls.
#[derive(uniffi::Object, Default)]
pub struct CancelToken(CancelHandle);

#[uniffi::export]
impl CancelToken {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

fn handle(t: &Option<Arc<CancelToken>>) -> Option<&CancelHandle> {
    t.as_deref().map(|t| &t.0)
}

/// A Pirate Face download client. Create one per app and share it.
#[derive(uniffi::Object)]
pub struct Client {
    core: Core,
}

#[uniffi::export]
impl Client {
    /// Settings come from the environment, like the `pf` CLI, then `options` on top.
    #[uniffi::constructor(default(options))]
    pub fn new(options: Options) -> Result<Arc<Self>, PirateFaceError> {
        Ok(Arc::new(Client {
            core: Core::new(&options.into())?,
        }))
    }

    /// Stop every call in progress (they throw `Cancelled`). Later calls still run.
    pub fn cancel_all(&self) {
        self.core.cancel_all();
    }

    /// What a request covers (commit, files, sizes, fingerprints), without downloading.
    #[uniffi::method(default(cancel))]
    pub async fn plan(
        &self,
        request: DownloadRequest,
        cancel: Option<Arc<CancelToken>>,
    ) -> Result<Plan, PirateFaceError> {
        Ok(self
            .core
            .plan(request.into(), handle(&cancel))
            .await?
            .into())
    }

    /// Download a repo (or some of its files) into the hub cache or `request.local_dir`.
    #[uniffi::method(default(events = None, cancel = None))]
    pub async fn download(
        &self,
        request: DownloadRequest,
        events: Option<Arc<dyn EventListener>>,
        cancel: Option<Arc<CancelToken>>,
    ) -> Result<Outcome, PirateFaceError> {
        let out = self
            .core
            .download(request.into(), listener(events), handle(&cancel))
            .await?;
        Ok(out.into())
    }

    /// One file, like `hf_hub_download`: returns its local path.
    #[uniffi::method(default(revision = None, events = None, cancel = None))]
    pub async fn get(
        &self,
        repo: String,
        path: String,
        revision: Option<String>,
        events: Option<Arc<dyn EventListener>>,
        cancel: Option<Arc<CancelToken>>,
    ) -> Result<String, PirateFaceError> {
        Ok(self
            .core
            .get(repo, revision, path, listener(events), handle(&cancel))
            .await?)
    }

    /// The site's answer for a repo (optionally one quant of it).
    #[uniffi::method(default(quant = None, cancel = None))]
    pub async fn lookup(
        &self,
        repo: String,
        quant: Option<String>,
        cancel: Option<Arc<CancelToken>>,
    ) -> Result<Lookup, PirateFaceError> {
        Ok(self.core.lookup(repo, quant, handle(&cancel)).await?.into())
    }
}
