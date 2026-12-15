//! Records and the error enum the foreign languages see. Each mirrors a `pirateface_bindings_shared`
//! type, so the three binding families agree on fields and codes.

use pirateface_bindings_shared as shared;
use shared::BindError;

/// Settings on top of the environment (`PF_*`, `HF_TOKEN`, `HF_HUB_CACHE`, ...). Every field is
/// optional; unset keeps the environment's value.
///
/// `Debug` and `Display` are exported so the generated `__repr__`/`__str__` (Python), `description`
/// (Swift) and `toString` (Kotlin) come from Rust, which redacts `hf_token`. The generated defaults
/// would print every field.
#[derive(Clone, Default, uniffi::Record)]
#[uniffi::export(Debug, Display)]
pub struct Options {
    #[uniffi(default)]
    pub hf_token: Option<String>,
    #[uniffi(default)]
    pub hf_cache: Option<String>,
    #[uniffi(default)]
    pub cache_dir: Option<String>,
    #[uniffi(default)]
    pub hf_first: Option<bool>,
    #[uniffi(default)]
    pub use_swarm: Option<bool>,
    #[uniffi(default)]
    pub disabled: Option<bool>,
    #[uniffi(default)]
    pub no_upload: Option<bool>,
    /// Bytes per second, 0 = unlimited.
    #[uniffi(default)]
    pub upload_rate: Option<u32>,
    /// Bytes per second, 0 = unlimited.
    #[uniffi(default)]
    pub download_rate: Option<u32>,
    #[uniffi(default)]
    pub stall_timeout_secs: Option<f64>,
    #[uniffi(default)]
    pub metadata_timeout_secs: Option<f64>,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        shared::ClientOptions::from(self.clone()).fmt_redacted("Options", f)
    }
}

impl std::fmt::Display for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl From<Options> for shared::ClientOptions {
    fn from(o: Options) -> Self {
        shared::ClientOptions {
            hf_token: o.hf_token,
            hf_cache: o.hf_cache,
            cache_dir: o.cache_dir,
            hf_first: o.hf_first,
            use_swarm: o.use_swarm,
            disabled: o.disabled,
            no_upload: o.no_upload,
            upload_rate: o.upload_rate,
            download_rate: o.download_rate,
            stall_timeout_secs: o.stall_timeout_secs,
            metadata_timeout_secs: o.metadata_timeout_secs,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DownloadRequest {
    /// `owner/name`.
    pub repo: String,
    /// Branch, tag or commit; "main" when unset.
    #[uniffi(default)]
    pub revision: Option<String>,
    /// Only these files (exact paths). Empty means the whole repo.
    #[uniffi(default)]
    pub files: Vec<String>,
    /// Put files here instead of the hub cache.
    #[uniffi(default)]
    pub local_dir: Option<String>,
    /// Files downloaded at once; 0 means the default (8).
    #[uniffi(default)]
    pub concurrency: u32,
}

impl From<DownloadRequest> for shared::RequestData {
    fn from(r: DownloadRequest) -> Self {
        shared::RequestData {
            repo: r.repo,
            revision: r.revision,
            files: r.files,
            local_dir: r.local_dir,
            concurrency: r.concurrency,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DownloadedFile {
    pub path: String,
    pub local: String,
    /// `cache`, `swarm`, `web_seed` or `hugging_face`.
    pub source: String,
    pub size: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Outcome {
    pub repo: String,
    pub commit: String,
    pub root: String,
    pub files: Vec<DownloadedFile>,
}

impl From<shared::OutcomeData> for Outcome {
    fn from(o: shared::OutcomeData) -> Self {
        Outcome {
            repo: o.repo,
            commit: o.commit,
            root: o.root,
            files: o
                .files
                .into_iter()
                .map(|f| DownloadedFile {
                    path: f.path,
                    local: f.local,
                    source: f.source,
                    size: f.size,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PlannedFile {
    pub path: String,
    pub size: Option<u64>,
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Plan {
    pub repo: String,
    pub revision: String,
    pub commit: String,
    /// `hugging_face`, `pirate_face_only`, `listing_stand_in` or `index_stand_in`.
    pub source: String,
    pub bytes: u64,
    pub files: Vec<PlannedFile>,
}

impl From<shared::PlanData> for Plan {
    fn from(p: shared::PlanData) -> Self {
        Plan {
            repo: p.repo,
            revision: p.revision,
            commit: p.commit,
            source: p.source,
            bytes: p.bytes,
            files: p
                .files
                .into_iter()
                .map(|f| PlannedFile {
                    path: f.path,
                    size: f.size,
                    fingerprint: f.fingerprint,
                })
                .collect(),
        }
    }
}

/// A download event. `kind`: `plan`, `file_start`, `progress`, `fallback`, `file_done`, `note`.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Event {
    pub kind: String,
    pub path: Option<String>,
    pub source: Option<String>,
    pub done: Option<u64>,
    pub size: Option<u64>,
    pub message: Option<String>,
    pub repo: Option<String>,
    pub commit: Option<String>,
    pub files: Option<u64>,
}

impl From<shared::EventData> for Event {
    fn from(e: shared::EventData) -> Self {
        Event {
            kind: e.kind,
            path: e.path,
            source: e.source,
            done: e.done,
            size: e.size,
            message: e.message,
            repo: e.repo,
            commit: e.commit,
            files: e.files,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ListedFile {
    pub path: String,
    pub sha256: String,
}

/// The site's answer. `status`: `found`, `not_listed`, `license_required` or `unusable`.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Lookup {
    pub status: String,
    pub repo_id: Option<String>,
    pub revision: Option<String>,
    pub listing_status: Option<String>,
    pub seeders: Option<i64>,
    pub leechers: Option<i64>,
    pub pf_only: bool,
    pub infohash: Option<String>,
    pub files: Vec<ListedFile>,
}

impl From<shared::LookupData> for Lookup {
    fn from(l: shared::LookupData) -> Self {
        Lookup {
            status: l.status,
            repo_id: l.repo_id,
            revision: l.revision,
            listing_status: l.listing_status,
            seeders: l.seeders,
            leechers: l.leechers,
            pf_only: l.pf_only,
            infohash: l.infohash,
            files: l
                .files
                .into_iter()
                .map(|f| ListedFile {
                    path: f.path,
                    sha256: f.sha256,
                })
                .collect(),
        }
    }
}

/// Every failure. The common cases get their own variant; the rest arrive as `Other` with the stable
/// code the C and Node bindings use too.
#[derive(Debug, Clone, thiserror::Error, uniffi::Error)]
pub enum PirateFaceError {
    #[error("{message}")]
    Invalid { message: String },
    #[error("cancelled")]
    Cancelled { message: String },
    #[error("{message}")]
    Unreachable { message: String },
    #[error("{message}")]
    LicenseRequired { message: String },
    #[error("{message}")]
    NotFound { message: String },
    #[error("{message}")]
    Verify { message: String },
    #[error("{message}")]
    Timeout { message: String },
    #[error("{message}")]
    Io { message: String },
    #[error("{code}: {message}")]
    Other { code: String, message: String },
}

impl From<BindError> for PirateFaceError {
    fn from(e: BindError) -> Self {
        let message = e.message;
        match e.code {
            "invalid" => Self::Invalid { message },
            "cancelled" => Self::Cancelled { message },
            "unreachable" => Self::Unreachable { message },
            "license_required" => Self::LicenseRequired { message },
            "not_found" => Self::NotFound { message },
            "verify" => Self::Verify { message },
            "timeout" => Self::Timeout { message },
            "io" => Self::Io { message },
            code => Self::Other {
                code: code.into(),
                message,
            },
        }
    }
}
