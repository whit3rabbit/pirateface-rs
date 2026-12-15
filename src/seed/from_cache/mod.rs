//! `pf seed --from-cache [--comfyui DIR]`: seed listed torrents from model files already on this
//! machine. Only content hashes are sent to the site, never file contents; every match is rechecked by
//! the client against the torrent's own hashes before anything seeds.

pub mod sources;

use std::collections::BTreeMap;
use std::path::PathBuf;

use sources::{Blobs, Hasher, Snapshots, is_sha256, source_for};

use super::{Seeder, hub, package};
use crate::api::{Entry, SiteAnswer};
use crate::clients::{self, Client, Recheck};
use crate::error::{Error, Result};
use crate::torrent::TorrentMeta;
use crate::util::atomic::write_bytes;
use crate::util::patterns::WEIGHT;

pub struct Candidate {
    pub repo: String,
    pub quant: Option<String>,
    pub meta: TorrentMeta,
    pub data: Vec<u8>,
    /// torrent path -> local file with the same content.
    pub files: BTreeMap<String, PathBuf>,
    pub seeders: i64,
    pub leechers: i64,
    pub matched: usize,
    pub total: usize,
}

/// (matched, total) weight files of a listing whose content is one of the local files.
pub fn coverage(entry: &Entry, blobs: &Blobs) -> (usize, usize) {
    let weights = entry.files.iter().filter(|f| {
        is_sha256(&f.sha256) && WEIGHT.is_match(f.path.rsplit('/').next().unwrap_or(""))
    });
    weights.fold((0, 0), |(m, t), f| {
        (
            m + usize::from(blobs.contains_key(&f.sha256.to_lowercase())),
            t + 1,
        )
    })
}

/// A listing every file of which is here, or None.
pub fn candidate(
    repo: &str,
    quant: Option<String>,
    entry: &Entry,
    data: Vec<u8>,
    blobs: &Blobs,
    snaps: &Snapshots,
    hasher: &mut Hasher,
) -> Option<Candidate> {
    let meta = TorrentMeta::parse(&data).ok()?; // unsafe paths: no candidate
    if meta.files.is_empty()
        || entry
            .infohash
            .as_deref()
            .is_some_and(|h| !h.eq_ignore_ascii_case(&meta.info_hash_v1))
    {
        return None;
    }
    let manifest: BTreeMap<&str, &str> = entry
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.sha256.as_str()))
        .collect();
    let revisions = snaps.get(repo);
    let listed_rev = entry.revision.as_deref();
    let mut order: Vec<PathBuf> = revisions
        .and_then(|r| r.get(listed_rev?))
        .cloned()
        .into_iter()
        .collect();
    order.extend(
        revisions
            .into_iter()
            .flatten()
            .filter(|(c, _)| Some(c.as_str()) != listed_rev)
            .map(|(_, p)| p.clone()),
    );
    let mut files = BTreeMap::new();
    for f in &meta.files {
        let src = source_for(
            &f.path,
            manifest.get(f.path.as_str()).copied(),
            f.size,
            blobs,
            &order,
            hasher,
        )?;
        files.insert(f.path.clone(), src);
    }
    let (matched, total) = coverage(entry, blobs);
    Some(Candidate {
        repo: if entry.repo_id.is_empty() {
            repo.into()
        } else {
            entry.repo_id.clone()
        },
        quant,
        meta,
        data,
        files,
        seeders: entry.seeders.unwrap_or(0),
        leechers: entry.leechers.unwrap_or(0),
        matched,
        total,
    })
}

impl Seeder<'_> {
    /// Every listing (each quant) of these repos, with its .torrent.
    async fn listings(
        &self,
        repos: &[String],
    ) -> Result<Vec<(String, Option<String>, Entry, Vec<u8>)>> {
        let site = self.dl.site();
        let unreachable = |_| Error::Refused(format!("could not reach {}", self.dl.config().api));
        let mut out = Vec::new();
        println!("    Checking {} Pirate Face listing(s)", repos.len());
        for repo in repos {
            let SiteAnswer::Found(base) = site.lookup(repo, None).await.map_err(unreachable)?
            else {
                continue;
            };
            let quants: Vec<Option<String>> = if base.quants.is_empty() {
                vec![None]
            } else {
                base.quants.iter().map(|q| Some(q.quant.clone())).collect()
            };
            for q in quants {
                let entry = match &q {
                    None => (*base).clone(),
                    Some(q) => match site.lookup(repo, Some(q)).await.map_err(unreachable)? {
                        SiteAnswer::Found(e) => *e,
                        _ => continue,
                    },
                };
                if let Some(data) = super::quant::torrent_file(site, repo, q.as_deref())
                    .await
                    .map_err(unreachable)?
                {
                    out.push((repo.clone(), q, entry, data));
                }
            }
        }
        Ok(out)
    }

    /// `pf seed --from-cache`.
    pub async fn seed_from_cache(&self, comfyui: Option<PathBuf>) -> Result<()> {
        let hf_root = self.dl.config().hf_cache.clone();
        let ollama_root = sources::ollama_root();
        let (hf, ol, cf) = (hf_root.clone(), ollama_root.clone(), comfyui.clone());
        let (snaps, blobs, comfy_count, hasher) = tokio::task::spawn_blocking(move || {
            let mut hasher = Hasher::default();
            let (snaps, mut blobs) = sources::huggingface(&hf);
            blobs.extend(sources::ollama(&ol, &mut hasher));
            let comfy = cf
                .map(|d| sources::comfyui(&d, &mut hasher))
                .unwrap_or_default();
            let n = comfy.len();
            blobs.extend(comfy);
            (snaps, blobs, n, hasher)
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))?;
        if let (Some(d), true) = (&comfyui, comfy_count > 0) {
            println!(
                "==> Hashed {comfy_count} ComfyUI weight file(s) under {}",
                d.display()
            );
        }
        if blobs.is_empty() {
            let mut where_ = format!(
                "Hugging Face cache ({}) or Ollama store ({})",
                hf_root.display(),
                ollama_root.display()
            );
            if let Some(d) = &comfyui {
                where_ += &format!(" or ComfyUI folder ({})", d.display());
            }
            return Err(Error::Refused(format!(
                "no content-addressed model files found in {where_}"
            )));
        }
        let api = self.dl.config().api.clone();
        println!(
            "==> Looking up {} file hash(es) on {api} (only hashes are sent, never file contents)",
            blobs.len()
        );
        let digests: Vec<String> = blobs.keys().cloned().collect();
        let rows = self
            .dl
            .site()
            .rows_by_sha256(&digests)
            .await
            .map_err(|e| match e {
                Error::Unreachable(_) => Error::Refused(format!("could not reach {api}")),
                e => e,
            })?;
        let mut repos: Vec<String> = rows.values().flatten().map(|r| r.repo_id.clone()).collect();
        repos.sort_by_key(|r| r.to_lowercase());
        repos.dedup();
        if repos.is_empty() {
            println!("No Pirate Face listings hold any of these cache files.");
            return Ok(());
        }
        let listings = self.listings(&repos).await?;
        let (found, partial) =
            tokio::task::spawn_blocking(move || match_listings(listings, &blobs, &snaps, hasher))
                .await
                .map_err(|e| Error::Other(e.to_string()))?;
        partial.iter().for_each(|l| println!("{l}"));
        let mut kept = Vec::new();
        for c in found {
            // A gated or private repo is never seeded, -y or not.
            match hub::model(self.dl.hf(), &c.repo, None).await {
                Err(_) => println!("    Skipped {}: could not read it on Hugging Face", c.repo),
                Ok(m) if m.private || m.gated => println!(
                    "    Skipped {}: {} on Hugging Face",
                    c.repo,
                    if m.private { "private" } else { "gated" }
                ),
                Ok(_) => kept.push(c),
            }
        }
        if kept.is_empty() {
            println!("No complete listed torrents matched the local cache files.");
            return Ok(());
        }
        let client = clients::v2_client_or_fail().await?;
        println!(
            "==> Candidate listed torrents; {} will verify each before seeding",
            client.name()
        );
        for c in &kept {
            let repo_shown = crate::util::text::printable(&c.repo);
            let q = c
                .quant
                .as_ref()
                .map(|q| format!(" (quant {})", crate::util::text::printable(q)))
                .unwrap_or_default();
            println!(
                "    {repo_shown}{q}: {}/{} weight file(s), {} seeds, {} leechers",
                c.matched, c.total, c.seeders, c.leechers
            );
        }
        let mut trackers: Option<Vec<String>> = None;
        for c in &kept {
            let repo_shown = crate::util::text::printable(&c.repo);
            if !self.ask.yes()
                && !self
                    .ask
                    .line(
                        &format!("==> Seed {repo_shown} ({} seeds)? [y/N] ", c.seeders),
                        false,
                    )?
                    .to_lowercase()
                    .starts_with('y')
            {
                continue;
            }
            let fallback: Vec<String> =
                crate::api::TRACKERS.iter().map(|t| t.to_string()).collect();
            if trackers.as_ref().is_none_or(|t| *t == fallback) {
                // A real answer is shared; after the built-in fallback list, ask the site again.
                let key = crate::account::load_key(self.dl.config(), self.ask)?;
                trackers = Some(self.dl.site().trackers(Some(&key)).await);
            }
            match self
                .seed_match(c, &client, trackers.as_deref().unwrap_or_default())
                .await
            {
                Ok(()) => {}
                // Ctrl-C: this match was cleaned up; the rest are not started.
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => eprintln!("    Could not seed {}: {e}", c.repo),
            }
        }
        Ok(())
    }

    async fn seed_match(&self, c: &Candidate, client: &Client, trackers: &[String]) -> Result<()> {
        let data = package::with_trackers(&c.data, trackers)?;
        let v1 = &c.meta.info_hash_v1;
        let out = self.dl.config().seeds_dir.join("matches").join(v1);
        let save_dir = out.join("files");
        let dest = if c.meta.single {
            save_dir.clone()
        } else {
            save_dir.join(&c.meta.name)
        };
        if client.has(v1).await? {
            println!("    Already in {}: {}", client.name(), c.repo);
            return Ok(());
        }
        let linked = async {
            package::clear_links(&dest);
            for (rel, src) in &c.files {
                package::link_under(&dest, rel, src)?;
            }
            client
                .recheck_until(
                    &data,
                    &save_dir.to_string_lossy(),
                    v1,
                    self.dl.cancel_token(),
                )
                .await
        };
        let status = match linked.await {
            Ok(s) => s,
            Err(e) => {
                package::clear_links(&dest);
                return Err(e);
            }
        };
        if status == Recheck::Incomplete {
            package::clear_links(&dest);
            println!(
                "    {}'s recheck was below 100%; removed the torrent and kept it off the cache files.",
                client.name()
            );
            return Ok(());
        }
        std::fs::create_dir_all(&out).map_err(|e| Error::io(&out, e))?;
        write_bytes(
            &out.join(format!("{}.torrent", c.meta.name)),
            &data,
            Some(0o600),
        )?;
        let total: u64 = c
            .files
            .values()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum();
        println!(
            "    {} verified {:.2} GB and is seeding {}.",
            client.name(),
            total as f64 / 1e9,
            c.repo
        );
        if self.per_file {
            self.seed_model(&data, &save_dir, v1, true, Some(&c.repo), true)
                .await;
        }
        Ok(())
    }
}

type Listing = (String, Option<String>, Entry, Vec<u8>);

/// Complete candidates (one per v1 infohash, by repo then quant) and lines for partial matches.
fn match_listings(
    listings: Vec<Listing>,
    blobs: &Blobs,
    snaps: &Snapshots,
    mut hasher: Hasher,
) -> (Vec<Candidate>, Vec<String>) {
    let (mut found, mut partial) = (BTreeMap::<String, Candidate>::new(), Vec::new());
    for (repo, quant, entry, data) in listings {
        let q = quant.clone();
        match candidate(&repo, quant, &entry, data, blobs, snaps, &mut hasher) {
            Some(c) => {
                found.entry(c.meta.info_hash_v1.clone()).or_insert(c);
            }
            None => {
                let (m, t) = coverage(&entry, blobs);
                if m > 0 {
                    let name = if entry.repo_id.is_empty() {
                        &repo
                    } else {
                        &entry.repo_id
                    };
                    let suffix = q.map(|q| format!(" (quant {q})")).unwrap_or_default();
                    partial.push(format!("    {name}{suffix}: {m}/{t} weight file(s) matched; the rest of the listing is not cached locally, skipped"));
                }
            }
        }
    }
    let mut out: Vec<Candidate> = found.into_values().collect();
    out.sort_by_key(|c| (c.repo.to_lowercase(), c.quant.clone().unwrap_or_default()));
    (out, partial)
}
