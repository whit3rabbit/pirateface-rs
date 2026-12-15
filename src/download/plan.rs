//! Which commit and files a download covers, and what each file must hash to.
//! Hugging Face answers first; a repo only Pirate Face has is planned from its listing; when Hugging Face
//! cannot be reached, the site's listing (then the cached index) stands in.

use std::collections::BTreeMap;

use crate::api::{Listing, SiteClient};
use crate::error::{Error, Result};
use crate::hf::{HfClient, InfoAnswer};
use crate::util::hash::Fingerprint;
use crate::util::paths::listing_problems;
use crate::util::patterns::{WEIGHT, is_hex};

#[derive(Debug, Clone)]
pub struct PlannedFile {
    pub path: String,
    pub size: Option<u64>,
    /// What the bytes must hash to; None only for cached-index plans (piece hashes are the check).
    pub fingerprint: Option<Fingerprint>,
}

impl PlannedFile {
    /// The blob name in the hub cache: the etag huggingface_hub would use, or a stand-in cache key.
    pub fn etag(&self, commit: &str) -> String {
        match &self.fingerprint {
            Some(f) => f.hex().to_owned(),
            None => {
                use sha2::Digest;
                hex::encode(sha2::Sha256::digest(format!("{commit}/{}", self.path)))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanSource {
    HuggingFace,
    /// Only Pirate Face has the repo: no Hugging Face fallback for any file.
    PirateFaceOnly,
    /// Hugging Face did not answer; the site's listing stood in.
    ListingStandIn,
    /// Neither answered; the cached index stood in (the torrent's piece hashes are the only check).
    IndexStandIn,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub repo: String,
    pub revision: String,
    pub commit: String,
    pub files: Vec<PlannedFile>,
    pub source: PlanSource,
    /// True when Hugging Face marked this repo private (must never be queried or rescued on Pirate Face).
    pub private: bool,
    /// Kept when the plan came from the listing, so the swarm need not ask again.
    pub listing: Option<Listing>,
}

impl Plan {
    pub fn hf_can_serve(&self) -> bool {
        self.source == PlanSource::HuggingFace
    }
}

pub(crate) fn from_listing(
    repo: &str,
    revision: &str,
    listing: Listing,
    source: PlanSource,
) -> Result<Plan> {
    if !(revision == "main" || revision.eq_ignore_ascii_case(&listing.commit)) {
        return Err(Error::NotFound(format!(
            "{repo}: revision {revision} is not the one Pirate Face lists ({})",
            listing.commit
        )));
    }
    let mut files = Vec::with_capacity(listing.files.len());
    for (path, f) in &listing.files {
        let fingerprint = match &f.sha256 {
            Some(s) if is_hex(s, 64) => Some(Fingerprint::Sha256(s.to_ascii_lowercase())),
            Some(_) => {
                return Err(Error::Unreadable(format!(
                    "{repo}: invalid sha256 in listing for {path}"
                )));
            }
            None if source == PlanSource::IndexStandIn => None,
            None => {
                return Err(Error::Unreadable(format!(
                    "{repo}: missing sha256 in listing for {path}"
                )));
            }
        };
        files.push(PlannedFile {
            path: path.clone(),
            size: Some(f.size),
            fingerprint,
        });
    }
    Ok(Plan {
        repo: repo.into(),
        revision: revision.into(),
        commit: listing.commit.clone(),
        files,
        source,
        private: false,
        listing: Some(listing),
    })
}

/// The namespace whose repos are asked of Pirate Face before Hugging Face.
pub const PF_NAMESPACE: &str = "pirateface";

/// Resolve the plan for `repo` at `revision` ("main" when None).
pub async fn resolve(
    hf: &HfClient,
    site: &SiteClient,
    repo: &str,
    revision: Option<&str>,
) -> Result<Plan> {
    resolve_with(hf, site, repo, revision, true).await
}

/// `resolve`; `pf_first` false (PF_DISABLE) skips asking Pirate Face before Hugging Face.
pub(crate) async fn resolve_with(
    hf: &HfClient,
    site: &SiteClient,
    repo: &str,
    revision: Option<&str>,
    pf_first: bool,
) -> Result<Plan> {
    let rev = revision.unwrap_or("main");
    // pirateface/ repos are Pirate Face's own: ask it first, so Hugging Face never hears of one it has.
    // Any other answer (not listed, an outage, an unreadable listing) goes on to Hugging Face, as Python.
    let owner = repo.split('/').next().unwrap_or_default();
    if pf_first
        && owner.eq_ignore_ascii_case(PF_NAMESPACE)
        && let Ok(Some(l)) = site.pf_only(repo).await
    {
        return from_listing(repo, rev, l, PlanSource::PirateFaceOnly);
    }
    match hf.model_info(repo, Some(rev), true).await {
        Ok(InfoAnswer::Found(info)) => {
            if let Some(why) = listing_problems(info.siblings.iter().map(|s| s.rfilename.as_str()))
                .into_iter()
                .next()
            {
                return Err(Error::Unsafe(format!("{repo}: refusing {why}")));
            }
            if info.is_gated() && !info.siblings.is_empty() {
                // Gated repos need accepted terms on Hugging Face; the swarm is never a way around them.
                // Probe a weight or non-card file because README.md / LICENSE are often public.
                let probe = info
                    .siblings
                    .iter()
                    .find(|s| WEIGHT.is_match(&s.rfilename))
                    .or_else(|| {
                        info.siblings.iter().find(|s| {
                            let name = s.rfilename.rsplit('/').next().unwrap_or(&s.rfilename);
                            !matches!(
                                name.to_ascii_lowercase().as_str(),
                                "readme.md"
                                    | "license"
                                    | "license.md"
                                    | "license.txt"
                                    | ".gitattributes"
                                    | ".gitignore"
                            )
                        })
                    })
                    .unwrap_or(&info.siblings[0]);
                if !hf
                    .can_read(repo, &info.sha, &probe.rfilename)
                    .await
                    .unwrap_or(false)
                {
                    return Err(Error::LicenseRequired(format!(
                        "{}/{repo} (then set HF_TOKEN)",
                        hf.endpoint()
                    )));
                }
            }
            let files = info
                .siblings
                .iter()
                .map(|s| PlannedFile {
                    path: s.rfilename.clone(),
                    size: s.file_size(),
                    fingerprint: s.fingerprint(),
                })
                .collect();
            Ok(Plan {
                repo: repo.into(),
                revision: rev.into(),
                commit: info.sha.clone(),
                files,
                source: PlanSource::HuggingFace,
                private: info.private,
                listing: None,
            })
        }
        Ok(InfoAnswer::AuthFailed(msg)) => Err(Error::Invalid(msg)),
        Ok(InfoAnswer::RevisionMissing(r)) => {
            Err(Error::NotFound(format!("{repo} has no revision {r}")))
        }
        // After the pirateface/ pre-check this reaches the site again only if that ask failed: the
        // site client keeps lookup answers.
        Ok(InfoAnswer::RepoMissing) => match site.pf_only(repo).await {
            Ok(Some(l)) => from_listing(repo, rev, l, PlanSource::PirateFaceOnly),
            Ok(None) | Err(Error::Unreachable(_)) => Err(Error::NotFound(format!(
                "{repo}: repository not found on Hugging Face (private or gated repos need HF_TOKEN)"
            ))),
            Err(e) => Err(e),
        },
        // Unreachable is kept only when the site is down too: the caller may then try the cached index.
        Err(Error::Unreachable(why)) => match site.listed(repo).await {
            Ok(Some(l)) => from_listing(repo, rev, l, PlanSource::ListingStandIn),
            Ok(None) => Err(Error::Unavailable(format!(
                "Hugging Face did not answer ({why}) and Pirate Face does not list {repo}"
            ))),
            Err(_) => Err(Error::Unreachable(why)),
        },
        Err(e) => Err(e),
    }
}

/// Keep only the requested files, in request order, refusing names the repo does not have.
pub fn select(plan: &mut Plan, wanted: &[String]) -> Result<()> {
    if wanted.is_empty() {
        return Ok(());
    }
    let mut by_path: BTreeMap<String, PlannedFile> =
        plan.files.drain(..).map(|f| (f.path.clone(), f)).collect();
    let mut seen = std::collections::HashSet::new();
    for w in wanted {
        if !seen.insert(w.clone()) {
            continue;
        }
        let f = by_path
            .remove(w)
            .ok_or_else(|| Error::NotFound(format!("{} has no file {w}", plan.repo)))?;
        plan.files.push(f);
    }
    Ok(())
}
