//! Plain data the bindings hand out: strings, numbers, lists. Serializable for the C binding's JSON.

use std::path::Path;

use pirateface::api::SiteAnswer;
use pirateface::download::{Event, FileOutcome, Outcome, Plan, PlanSource, Request, Source};
use pirateface::util::text::printable;
use serde::{Deserialize, Serialize};

use crate::error::{BindError, BindResult};
use crate::limits::{
    MAX_CONCURRENCY, MAX_FIELD_BYTES, MAX_FILES, MAX_PATH_BYTES, MAX_REQUEST_JSON, check_len,
};

/// One download request.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct RequestData {
    pub repo: String,
    /// Branch, tag or commit; "main" when unset.
    pub revision: Option<String>,
    /// Only these files (exact paths). Empty means the whole repo.
    pub files: Vec<String>,
    /// Put files here instead of the hub cache.
    pub local_dir: Option<String>,
    /// Files downloaded at once; 0 means the default (`PF_MAX_WORKERS`, else 8), at most `MAX_CONCURRENCY`.
    pub concurrency: u32,
}

impl RequestData {
    pub fn from_json(text: &str) -> BindResult<Self> {
        check_len("request", text, MAX_REQUEST_JSON)?;
        serde_json::from_str(text).map_err(|e| BindError::invalid(format!("request: {e}")))
    }

    /// Bounds every field before any request goes out. The repo id, revision and file paths get
    /// their full checks in the library; this only caps their size.
    pub fn validate(&self) -> BindResult<()> {
        check_len("repo", &self.repo, MAX_FIELD_BYTES)?;
        if let Some(r) = &self.revision {
            check_len("revision", r, MAX_FIELD_BYTES)?;
        }
        if self.files.len() > MAX_FILES {
            return Err(BindError::invalid(format!(
                "files: at most {MAX_FILES} paths per request; split it"
            )));
        }
        for f in &self.files {
            check_len("files", f, MAX_PATH_BYTES)?;
        }
        if let Some(d) = &self.local_dir {
            check_len("localDir", d, MAX_PATH_BYTES)?;
        }
        if self.concurrency > MAX_CONCURRENCY {
            return Err(BindError::invalid(format!(
                "concurrency: use 0 (default) to {MAX_CONCURRENCY}"
            )));
        }
        if self
            .local_dir
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            return Err(BindError::invalid("localDir: give a folder path"));
        }
        Ok(())
    }

    pub fn to_request(&self) -> Request {
        Request {
            repo: self.repo.clone(),
            revision: self.revision.clone().filter(|r| !r.is_empty()),
            files: self.files.clone(),
            local_dir: self.local_dir.as_ref().map(Into::into),
            concurrency: self.concurrency as usize,
        }
    }
}

/// Where a file's bytes came from: `cache`, `swarm`, `web_seed` or `hugging_face`.
pub fn source_code(s: Source) -> &'static str {
    match s {
        Source::Cached => "cache",
        Source::Swarm => "swarm",
        Source::WebSeed => "web_seed",
        Source::HuggingFace => "hugging_face",
    }
}

/// Where a plan's file list came from.
pub fn plan_source_code(s: PlanSource) -> &'static str {
    match s {
        PlanSource::HuggingFace => "hugging_face",
        PlanSource::PirateFaceOnly => "pirate_face_only",
        PlanSource::ListingStandIn => "listing_stand_in",
        PlanSource::IndexStandIn => "index_stand_in",
    }
}

/// A local path as text. A path that is not UTF-8 is an error, never a lossy look-alike.
pub fn path_text(p: &Path) -> BindResult<String> {
    p.to_str()
        .map(str::to_owned)
        .ok_or_else(|| BindError::new("io", format!("{} is not UTF-8", p.display())))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileData {
    pub path: String,
    pub local: String,
    pub source: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeData {
    pub repo: String,
    pub commit: String,
    /// The snapshot folder (hub cache) or the local dir.
    pub root: String,
    pub files: Vec<FileData>,
}

fn file_data(f: FileOutcome) -> BindResult<FileData> {
    Ok(FileData {
        local: path_text(&f.local)?,
        path: f.path,
        source: source_code(f.source).into(),
        size: f.size,
    })
}

impl TryFrom<Outcome> for OutcomeData {
    type Error = BindError;
    fn try_from(o: Outcome) -> BindResult<Self> {
        Ok(OutcomeData {
            root: path_text(&o.root)?,
            files: o
                .files
                .into_iter()
                .map(file_data)
                .collect::<BindResult<_>>()?,
            repo: o.repo,
            commit: o.commit,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedFileData {
    pub path: String,
    pub size: Option<u64>,
    /// sha256 or git sha1 hex the bytes must match; unset only for cached-index plans.
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanData {
    pub repo: String,
    pub revision: String,
    pub commit: String,
    pub source: String,
    /// Sum of the known file sizes.
    pub bytes: u64,
    pub files: Vec<PlannedFileData>,
}

impl From<Plan> for PlanData {
    fn from(p: Plan) -> Self {
        PlanData {
            bytes: p
                .files
                .iter()
                .filter_map(|f| f.size)
                .fold(0u64, u64::saturating_add),
            files: p
                .files
                .into_iter()
                .map(|f| PlannedFileData {
                    fingerprint: f.fingerprint.as_ref().map(|x| x.hex().to_owned()),
                    path: f.path,
                    size: f.size,
                })
                .collect(),
            source: plan_source_code(p.source).into(),
            repo: p.repo,
            revision: p.revision,
            commit: p.commit,
        }
    }
}

/// What a download reports while it runs. `kind` is one of `plan`, `file_start`, `progress`,
/// `fallback`, `file_done`, `note`; fields a kind does not use are unset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventData {
    pub kind: String,
    pub path: Option<String>,
    pub source: Option<String>,
    pub done: Option<u64>,
    pub size: Option<u64>,
    /// `note`, `fallback` reason, or the plan's "from".
    pub message: Option<String>,
    pub repo: Option<String>,
    pub commit: Option<String>,
    pub files: Option<u64>,
}

impl From<Event> for EventData {
    fn from(e: Event) -> Self {
        let text = |s: &str| Some(printable(s).into_owned());
        let kind = |k: &str| k.to_owned();
        match e {
            Event::Plan {
                repo,
                commit,
                files,
                bytes,
                from,
            } => EventData {
                kind: kind("plan"),
                repo: Some(repo),
                commit: Some(commit),
                files: Some(files as u64),
                size: Some(bytes),
                message: text(&from),
                ..Default::default()
            },
            Event::FileStart { path, size, source } => EventData {
                kind: kind("file_start"),
                path: Some(path),
                size,
                source: Some(source_code(source).into()),
                ..Default::default()
            },
            Event::Progress { path, done, size } => EventData {
                kind: kind("progress"),
                path: Some(path),
                done: Some(done),
                size,
                ..Default::default()
            },
            Event::Fallback { path, from, reason } => EventData {
                kind: kind("fallback"),
                path: Some(path),
                source: Some(source_code(from).into()),
                message: text(&reason),
                ..Default::default()
            },
            Event::FileDone { path, source, size } => EventData {
                kind: kind("file_done"),
                path: Some(path),
                source: Some(source_code(source).into()),
                size: Some(size),
                ..Default::default()
            },
            Event::Note(n) => EventData {
                kind: kind("note"),
                message: text(&n),
                ..Default::default()
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedFileData {
    pub path: String,
    pub sha256: String,
}

/// The site's answer for a repo. `status` is `found`, `not_listed`, `license_required` or `unusable`;
/// the other fields are set only when found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupData {
    pub status: String,
    pub repo_id: Option<String>,
    pub revision: Option<String>,
    /// The site's moderation status for the torrent (e.g. `approved`).
    pub listing_status: Option<String>,
    pub seeders: Option<i64>,
    pub leechers: Option<i64>,
    /// True when only Pirate Face has the repo.
    pub pf_only: bool,
    pub infohash: Option<String>,
    pub files: Vec<ListedFileData>,
}

impl From<SiteAnswer> for LookupData {
    fn from(a: SiteAnswer) -> Self {
        let status = |s: &str| LookupData {
            status: s.into(),
            ..Default::default()
        };
        match a {
            SiteAnswer::Found(e) => LookupData {
                status: "found".into(),
                pf_only: e.pf_only(),
                repo_id: Some(e.repo_id),
                revision: e.revision,
                listing_status: e.status,
                seeders: e.seeders,
                leechers: e.leechers,
                infohash: e.infohash,
                files: e
                    .files
                    .into_iter()
                    .map(|f| ListedFileData {
                        path: f.path,
                        sha256: f.sha256,
                    })
                    .collect(),
            },
            SiteAnswer::NotListed => status("not_listed"),
            SiteAnswer::LicenseRequired => status("license_required"),
            SiteAnswer::Unusable => status("unusable"),
        }
    }
}
