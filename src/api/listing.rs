//! A listed repo's files with their sha256s, read from the site's entry plus its .torrent.

use std::collections::BTreeMap;

use super::{SiteAnswer, SiteClient};
use crate::error::{Error, Result};
use crate::torrent::TorrentMeta;
use crate::util::patterns::{commit_id, is_hex};

#[derive(Debug, Clone)]
pub struct ListingFile {
    pub size: u64,
    /// None for the cached index, which has no per-file digests (piece hashes are then the check).
    pub sha256: Option<String>,
}

/// The listed commit and the torrent's files the listing names.
#[derive(Debug, Clone)]
pub struct Listing {
    pub repo_id: String,
    pub commit: String,
    pub files: BTreeMap<String, ListingFile>,
    pub meta: TorrentMeta,
    pub magnet: Option<String>,
    /// Where these answers came from, for messages.
    pub trust: String,
}

impl SiteClient {
    /// The listing for a repo: None if it is not listed, has no .torrent (a licence-gated listing carries
    /// none), the torrent lists paths this client won't write, the revision is not a commit id, or no file
    /// has a sha256.
    /// `Error::Unreadable` when the site answered with something that cannot be read.
    pub async fn listed(&self, repo: &str) -> Result<Option<Listing>> {
        let SiteAnswer::Found(entry) = self.lookup(repo, None).await? else {
            return Ok(None);
        };
        let Some(path) = entry.torrent.as_deref() else {
            return Ok(None);
        };
        let Some(data) = self.torrent_bytes(path).await? else {
            return Ok(None);
        };
        let meta = match TorrentMeta::parse(&data) {
            Ok(m) => m,
            Err(Error::Unsafe(_)) => return Ok(None),
            Err(e) => {
                return Err(Error::Unreadable(format!(
                    "{repo}: the site's listing could not be read ({e})"
                )));
            }
        };
        let shas = entry.sha256s();
        let files: BTreeMap<String, ListingFile> = meta
            .files
            .iter()
            .filter_map(|f| {
                let sha = shas.get(f.path.as_str())?;
                is_hex(sha, 64).then(|| {
                    (
                        f.path.clone(),
                        ListingFile {
                            size: f.size,
                            sha256: Some(sha.to_ascii_lowercase()),
                        },
                    )
                })
            })
            .collect();
        // The commit becomes a hub cache folder name: only a real commit id is usable.
        let Some(commit) = entry.revision.as_deref().and_then(commit_id) else {
            return Ok(None);
        };
        if files.is_empty() {
            return Ok(None);
        }
        Ok(Some(Listing {
            repo_id: entry.repo_id.clone(),
            commit,
            files,
            meta,
            magnet: entry.magnet.clone(),
            trust: "Pirate Face's listing".into(),
        }))
    }

    /// The listing, only when Pirate Face alone has the repo (`hf: false`).
    pub async fn pf_only(&self, repo: &str) -> Result<Option<Listing>> {
        match self.lookup(repo, None).await? {
            SiteAnswer::Found(e) if e.pf_only() => self.listed(repo).await,
            _ => Ok(None),
        }
    }
}
