//! Typed answers from pirateface.co.

use std::collections::BTreeMap;

use serde::Deserialize;

/// One file the site lists with its sha256.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ListedFile {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Quant {
    pub quant: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub files: Vec<ListedFile>,
}

/// The site's entry for a repo (`GET /api/torrents?repo=`).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub repo_id: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub seeders: Option<i64>,
    #[serde(default)]
    pub leechers: Option<i64>,
    #[serde(default)]
    pub files: Vec<ListedFile>,
    /// false when only Pirate Face has the repo (Hugging Face does not).
    #[serde(default)]
    pub hf: Option<bool>,
    #[serde(default)]
    pub quant: Option<String>,
    #[serde(default)]
    pub quants: Vec<Quant>,
    #[serde(default)]
    pub infohash: Option<String>,
    #[serde(default)]
    pub magnet: Option<String>,
    /// Path of the .torrent on the site, e.g. `/api/torrents/<v1>.torrent`.
    #[serde(default)]
    pub torrent: Option<String>,
}

impl Entry {
    /// sha256 per path, as the listing names them.
    pub fn sha256s(&self) -> BTreeMap<&str, &str> {
        self.files
            .iter()
            .map(|f| (f.path.as_str(), f.sha256.as_str()))
            .collect()
    }

    /// True when only Pirate Face has this repo.
    pub fn pf_only(&self) -> bool {
        self.hf == Some(false)
    }
}

/// What the site said about a repo. "Unreachable" is an error, never one of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteAnswer {
    Found(Box<Entry>),
    /// 404.
    NotListed,
    /// The site's own JSON 401/403: licence terms to accept on the web first.
    LicenseRequired,
    /// Any other 4xx, or JSON that isn't an entry.
    Unusable,
}

impl SiteAnswer {
    pub fn entry(&self) -> Option<&Entry> {
        match self {
            SiteAnswer::Found(e) => Some(e),
            _ => None,
        }
    }
}

/// A row from `/api/files/by-sha256`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileRow {
    pub repo_id: String,
    pub path: String,
    #[serde(default)]
    pub length: Option<i64>,
    #[serde(default)]
    pub infohash: Option<String>,
}

/// `/api/files/<root>`: one file's own swarm.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRoot {
    pub name: String,
    #[serde(default)]
    pub infohash_v2: Option<String>,
    #[serde(default)]
    pub siblings: Vec<serde_json::Value>,
    #[serde(default)]
    pub torrent: Option<String>,
    #[serde(default)]
    pub root: Option<String>,
}

/// `/api/torrents/<infohash>`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentStatus {
    #[serde(default)]
    pub infohash: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub superseded_by: Option<String>,
}
