//! Hugging Face metadata. The token goes only to the configured endpoint's host (reqwest also drops
//! `Authorization` when a redirect leaves that host).

use std::time::Duration;

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, RequestBuilder};
use serde::Deserialize;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::net::{hf_client, read_limited, same_origin};
use crate::torrent::meta::quote_path;
use crate::util::hash::Fingerprint;
use crate::util::patterns::{commit_id, is_repo};

#[derive(Debug, Clone, Deserialize)]
pub struct Lfs {
    pub sha256: String,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sibling {
    pub rfilename: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub blob_id: Option<String>,
    #[serde(default)]
    pub lfs: Option<Lfs>,
}

impl Sibling {
    /// The fingerprint huggingface_hub uses as the file's etag: sha256 for LFS files, git blob sha1 otherwise.
    pub fn fingerprint(&self) -> Option<Fingerprint> {
        match (&self.lfs, &self.blob_id) {
            (Some(lfs), _) => Fingerprint::from_etag(&lfs.sha256),
            (None, Some(blob)) => Fingerprint::from_etag(blob),
            _ => None,
        }
    }

    pub fn file_size(&self) -> Option<u64> {
        self.lfs.as_ref().and_then(|l| l.size).or(self.size)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub sha: String,
    #[serde(default)]
    pub siblings: Vec<Sibling>,
    #[serde(default)]
    pub gated: serde_json::Value,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub card_data: Option<serde_json::Value>,
}

impl ModelInfo {
    pub fn is_gated(&self) -> bool {
        !matches!(
            self.gated,
            serde_json::Value::Null | serde_json::Value::Bool(false)
        )
    }
}

/// Hugging Face's answer about a repo. An outage is `Err(Unreachable)`, never one of these.
#[derive(Debug)]
pub enum InfoAnswer {
    Found(Box<ModelInfo>),
    /// 404 RepositoryNotFound, or a tokenless 401 (how HF hides private repos).
    RepoMissing,
    RevisionMissing(String),
    /// A 401 on a request that carried a token: a bad or expired token, never sent to the swarm.
    AuthFailed(String),
}

pub struct HfClient {
    http: Client,
    endpoint: String,
    base_url: Option<url::Url>,
    token: Option<String>,
}

pub fn quote_segment(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

impl HfClient {
    pub fn new(config: &Config) -> Result<Self> {
        Ok(HfClient {
            http: hf_client()?,
            base_url: url::Url::parse(&config.hf_endpoint).ok(),
            endpoint: config.hf_endpoint.clone(),
            token: config.hf_token.clone(),
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// Attach the token only for the configured endpoint's origin (scheme, host, port, no userinfo).
    pub(crate) fn authed(&self, req: RequestBuilder, url: &str) -> RequestBuilder {
        match (&self.token, &self.base_url, url::Url::parse(url).ok()) {
            (Some(t), Some(base), Some(target)) if same_origin(&target, base) => req.bearer_auth(t),
            _ => req,
        }
    }

    pub fn http(&self) -> &Client {
        &self.http
    }

    pub fn file_url(&self, repo: &str, revision: &str, path: &str) -> String {
        format!(
            "{}/{repo}/resolve/{}/{}",
            self.endpoint,
            quote_segment(revision),
            quote_path(path)
        )
    }

    /// Model info with per-file fingerprints (`?blobs=true`).
    pub async fn model_info(
        &self,
        repo: &str,
        revision: Option<&str>,
        with_token: bool,
    ) -> Result<InfoAnswer> {
        // The repo goes into the URL unencoded and later into hub cache folder names.
        if !is_repo(repo) {
            return Err(Error::Invalid(format!(
                "{repo:?} is not an owner/name repo id"
            )));
        }
        let rev = quote_segment(revision.unwrap_or("main"));
        let url = format!(
            "{}/api/models/{repo}/revision/{rev}?blobs=true",
            self.endpoint
        );
        let mut req = self.http.get(&url).timeout(Duration::from_secs(30));
        if with_token {
            req = self.authed(req, &url);
        }
        let authenticated = with_token && self.token.is_some();
        let resp = req
            .send()
            .await
            .map_err(|e| Error::Unreachable(format!("Hugging Face ({e})")))?;
        let status = resp.status().as_u16();
        let code = resp
            .headers()
            .get("x-error-code")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        if status == 408 || status == 429 || status >= 500 {
            return Err(Error::Unreachable(format!("Hugging Face (HTTP {status})")));
        }
        if status == 401 && authenticated {
            return Ok(InfoAnswer::AuthFailed(
                "Hugging Face refused the token (HF_TOKEN): check it is valid".into(),
            ));
        }
        if code == "RevisionNotFound" {
            return Ok(InfoAnswer::RevisionMissing(
                revision.unwrap_or("main").to_owned(),
            ));
        }
        if status == 401 || status == 404 || code == "RepositoryNotFound" {
            return Ok(InfoAnswer::RepoMissing);
        }
        if status >= 400 {
            return Err(Error::NotFound(format!(
                "Hugging Face answered HTTP {status} for {repo}"
            )));
        }
        let body = read_limited(resp, 64 << 20).await?;
        let mut info: ModelInfo = serde_json::from_slice(&body).map_err(|e| {
            Error::Unreadable(format!("Hugging Face's model info could not be read ({e})"))
        })?;
        info.sha = commit_id(&info.sha).ok_or_else(|| {
            Error::Unsafe(format!(
                "Hugging Face named {repo}'s commit {:?}, not a 40-character hex id",
                info.sha
            ))
        })?;
        Ok(InfoAnswer::Found(Box::new(info)))
    }

    /// True when the file can be fetched with the current credentials (used for gated repos).
    pub async fn can_read(&self, repo: &str, revision: &str, path: &str) -> Result<bool> {
        let url = self.file_url(repo, revision, path);
        let req = self.authed(self.http.head(&url).timeout(Duration::from_secs(30)), &url);
        let resp = req
            .send()
            .await
            .map_err(|e| Error::Unreachable(format!("Hugging Face ({e})")))?;
        Ok(resp.status().is_success())
    }
}
