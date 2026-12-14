//! Objects JavaScript sees (TypeScript types are generated from these). Each mirrors a
//! `pirateface_bindings_shared` type. Sizes are numbers: exact up to 2^53 bytes (8 PiB).

use napi_derive::napi;
use pirateface_bindings_shared as shared;

/// Settings on top of the environment (`PF_*`, `HF_TOKEN`, `HF_HUB_CACHE`, ...).
#[napi(object)]
#[derive(Default)]
pub struct ClientOptions {
    pub hf_token: Option<String>,
    pub hf_cache: Option<String>,
    pub cache_dir: Option<String>,
    pub hf_first: Option<bool>,
    pub use_swarm: Option<bool>,
    pub disabled: Option<bool>,
    pub no_upload: Option<bool>,
    /// Bytes per second, 0 = unlimited.
    pub upload_rate: Option<u32>,
    /// Bytes per second, 0 = unlimited.
    pub download_rate: Option<u32>,
    pub stall_timeout_secs: Option<f64>,
    pub metadata_timeout_secs: Option<f64>,
}

impl From<ClientOptions> for shared::ClientOptions {
    fn from(o: ClientOptions) -> Self {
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

#[napi(object)]
pub struct DownloadRequest {
    /// `owner/name`.
    pub repo: String,
    /// Branch, tag or commit; "main" when unset.
    pub revision: Option<String>,
    /// Only these files (exact paths). Empty or unset means the whole repo.
    pub files: Option<Vec<String>>,
    /// Put files here instead of the hub cache.
    pub local_dir: Option<String>,
    /// Files downloaded at once; 0 or unset means the default (8).
    pub concurrency: Option<u32>,
}

impl From<DownloadRequest> for shared::RequestData {
    fn from(r: DownloadRequest) -> Self {
        shared::RequestData {
            repo: r.repo,
            revision: r.revision,
            files: r.files.unwrap_or_default(),
            local_dir: r.local_dir,
            concurrency: r.concurrency.unwrap_or(0),
        }
    }
}

fn num(n: u64) -> f64 {
    n as f64
}

#[napi(object)]
pub struct DownloadedFile {
    pub path: String,
    pub local: String,
    /// `cache`, `swarm`, `web_seed` or `hugging_face`.
    pub source: String,
    pub size: f64,
}

#[napi(object)]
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
                    size: num(f.size),
                })
                .collect(),
        }
    }
}

#[napi(object)]
pub struct PlannedFile {
    pub path: String,
    pub size: Option<f64>,
    pub fingerprint: Option<String>,
}

#[napi(object)]
pub struct Plan {
    pub repo: String,
    pub revision: String,
    pub commit: String,
    /// `hugging_face`, `pirate_face_only`, `listing_stand_in` or `index_stand_in`.
    pub source: String,
    pub bytes: f64,
    pub files: Vec<PlannedFile>,
}

impl From<shared::PlanData> for Plan {
    fn from(p: shared::PlanData) -> Self {
        Plan {
            repo: p.repo,
            revision: p.revision,
            commit: p.commit,
            source: p.source,
            bytes: num(p.bytes),
            files: p
                .files
                .into_iter()
                .map(|f| PlannedFile {
                    path: f.path,
                    size: f.size.map(num),
                    fingerprint: f.fingerprint,
                })
                .collect(),
        }
    }
}

/// A download event. `kind`: `plan`, `file_start`, `progress`, `fallback`, `file_done`, `note`.
#[napi(object)]
pub struct Event {
    pub kind: String,
    pub path: Option<String>,
    pub source: Option<String>,
    pub done: Option<f64>,
    pub size: Option<f64>,
    pub message: Option<String>,
    pub repo: Option<String>,
    pub commit: Option<String>,
    pub files: Option<f64>,
}

impl From<shared::EventData> for Event {
    fn from(e: shared::EventData) -> Self {
        Event {
            kind: e.kind,
            path: e.path,
            source: e.source,
            done: e.done.map(num),
            size: e.size.map(num),
            message: e.message,
            repo: e.repo,
            commit: e.commit,
            files: e.files.map(num),
        }
    }
}

#[napi(object)]
pub struct ListedFile {
    pub path: String,
    pub sha256: String,
}

/// The site's answer. `status`: `found`, `not_listed`, `license_required` or `unusable`.
#[napi(object)]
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
