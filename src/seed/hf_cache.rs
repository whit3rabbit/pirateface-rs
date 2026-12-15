//! `pf seed --hf-cache`: class every model in the Hugging Face cache as seed, submit or skip, then do
//! it, asking per model. The cache names blobs by their fingerprint, so matching against Hugging Face
//! needs no hashing.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{Seeder, SubmitArgs, hub};
use crate::api::SiteAnswer;
use crate::error::{Error, Result};
use crate::util::paths::folder_repo;
use crate::util::patterns::{EXTRA, SHARD, WEIGHT};

/// Submissions per account per hour, enforced by the site.
pub const HOURLY_LIMIT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Skip,
    Seed,
    Submit,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub status: Status,
    pub repo: String,
    pub rev: String,
    pub snap: PathBuf,
    pub size: String,
    pub why: String,
}

fn snapshots(cache: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for repo in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        if !repo.file_name().to_string_lossy().starts_with("models--") {
            continue;
        }
        for snap in std::fs::read_dir(repo.path().join("snapshots"))
            .into_iter()
            .flatten()
            .flatten()
        {
            out.push(snap.path());
        }
    }
    out.sort();
    out
}

fn human(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.1} GB", n as f64 / 1e9)
    } else {
        format!("{:.0} MB", n as f64 / 1e6)
    }
}

/// The blob a snapshot entry names: one link level only (newer huggingface_hub links the blob on to a
/// shared store under another name).
fn blob_name(local: &Path) -> Option<String> {
    let target = match std::fs::read_link(local) {
        Ok(t) => t,
        Err(_) => std::fs::canonicalize(local).ok()?,
    };
    target.file_name().map(|n| n.to_string_lossy().into_owned())
}

impl Seeder<'_> {
    async fn plan_one(&self, snap: &Path, licenses: &serde_json::Value, ids: &[String]) -> Plan {
        let repo = folder_repo(
            &snap
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .unwrap_or_default()
                .to_string_lossy(),
        );
        let rev = snap
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let row = |status, why: String, size: &str| Plan {
            status,
            repo: repo.clone(),
            rev: rev.clone(),
            snap: snap.into(),
            size: size.into(),
            why,
        };
        let Ok(m) = hub::model(self.dl.hf(), &repo, Some(&rev)).await else {
            return row(
                Status::Skip,
                "not readable on Hugging Face (gated? set HF_TOKEN)".into(),
                "-",
            );
        };
        let here = |p: &str| snap.join(p).exists();
        let total: u64 = m
            .files
            .keys()
            .filter_map(|p| std::fs::metadata(snap.join(p)).ok())
            .map(|md| md.len())
            .sum();
        let size = human(total);
        if m.private || m.gated {
            return row(
                Status::Skip,
                format!(
                    "{} on Hugging Face",
                    if m.private { "private" } else { "gated" }
                ),
                &size,
            );
        }
        let lic = hub::license_id(&m.card, licenses);
        if !ids.contains(&lic) && hub::approved_license(&repo, licenses).is_empty() {
            return row(Status::Skip, format!("license {lic}"), &size);
        }
        // A GGUF repo holds many quants: one quant here is complete when every shard of it is.
        let gguf: Vec<&String> = m
            .files
            .keys()
            .filter(|p| p.ends_with(".gguf") && here(p))
            .collect();
        let mut shards = BTreeSet::new();
        for p in &gguf {
            if let Some(c) = SHARD.captures(p) {
                let of = &c[1];
                for i in 1..=of.parse::<usize>().unwrap_or(0) {
                    shards.insert(
                        SHARD
                            .replace(p, format!("-{i:05}-of-{of}.gguf").as_str())
                            .into_owned(),
                    );
                }
            }
        }
        let mut missing = shards.iter().filter(|s| !here(s)).count();
        let mut bad = 0;
        for (p, (want, lfs)) in &m.files {
            if !here(p) {
                // Weights must be here (other GGUF quants need not be); a skipped README is fine.
                missing += usize::from(*lfs && !(!gguf.is_empty() && p.ends_with(".gguf")));
                continue;
            }
            bad += usize::from(blob_name(&snap.join(p)).as_deref() != Some(want.as_str()));
        }
        if bad > 0 {
            return row(
                Status::Skip,
                format!("{bad} files differ from Hugging Face"),
                &size,
            );
        }
        if missing > 0 {
            return row(
                Status::Skip,
                format!("partial download: {missing} weight files missing"),
                &size,
            );
        }
        if let Some(need) = hub::required_file(&lic, licenses).filter(|n| !here(n)) {
            return row(
                Status::Skip,
                format!("{lic} copies must include {need}; download it too"),
                &size,
            );
        }
        let api = &self.dl.config().api;
        match self.dl.site().lookup(&repo, None).await {
            Err(_) | Ok(SiteAnswer::Unusable) => {
                row(Status::Skip, "could not reach Pirate Face".into(), &size)
            }
            Ok(SiteAnswer::LicenseRequired) => row(
                Status::Skip,
                format!("on Pirate Face; accept the license terms at {api}/{repo}"),
                &size,
            ),
            Ok(SiteAnswer::NotListed) => row(
                Status::Submit,
                "complete, not on Pirate Face yet".into(),
                &size,
            ),
            Ok(SiteAnswer::Found(e)) => {
                let listed: BTreeSet<String> = if e.quants.is_empty() {
                    e.files.iter().map(|f| f.sha256.to_lowercase()).collect()
                } else {
                    e.quants
                        .iter()
                        .flat_map(|q| &q.files)
                        .map(|f| f.sha256.to_lowercase())
                        .collect()
                };
                let new_quant = m.files.iter().any(|(p, (h, _))| {
                    WEIGHT.is_match(p) && !EXTRA.is_match(p) && here(p) && !listed.contains(h)
                });
                if new_quant {
                    row(
                        Status::Submit,
                        "a quant Pirate Face doesn't list yet".into(),
                        &size,
                    )
                } else if e.revision.as_deref() != Some(rev.as_str()) {
                    row(
                        Status::Skip,
                        "on Pirate Face at another revision".into(),
                        &size,
                    )
                } else if e.torrent.is_none() {
                    row(
                        Status::Skip,
                        format!("on Pirate Face; accept the license terms at {api}/{repo}"),
                        &size,
                    )
                } else {
                    row(Status::Seed, "on Pirate Face; seed it".into(), &size)
                }
            }
        }
    }

    /// One plan per snapshot in the Hugging Face cache, printed as it is decided.
    pub async fn plan_cache(&self) -> Result<Vec<Plan>> {
        let cache = &self.dl.config().hf_cache;
        if !cache.is_dir() {
            return Err(Error::Refused(format!(
                "no Hugging Face cache at {} (set HF_HUB_CACHE)",
                cache.display()
            )));
        }
        println!("==> Checking models in {}", cache.display());
        let licenses = hub::licenses_or_fail(self.dl.site()).await?;
        let ids = hub::license_ids(&licenses);
        let mut plans = Vec::new();
        for snap in snapshots(cache) {
            let r = self.plan_one(&snap, &licenses, &ids).await;
            let verb = match r.status {
                Status::Skip => "skip",
                Status::Seed => "seed",
                Status::Submit => "submit",
            };
            println!(
                "    {verb:<7} {:<48} {:>9}  {}",
                crate::util::text::printable(&r.repo),
                r.size,
                crate::util::text::printable(&r.why)
            );
            plans.push(r);
        }
        Ok(plans)
    }

    /// `pf seed --hf-cache`: seed or submit every complete model in the cache, asking per model.
    pub async fn seed_cache(&self, threads: usize) -> Result<()> {
        let todo: Vec<Plan> = self
            .plan_cache()
            .await?
            .into_iter()
            .filter(|p| p.status != Status::Skip)
            .collect();
        if todo.is_empty() {
            println!("\n    Nothing to seed or submit.");
            return Ok(());
        }
        let key = crate::account::load_key(self.dl.config(), self.ask)?;
        let (mut needs, mut failed, mut later, mut tries) = (Vec::new(), Vec::new(), Vec::new(), 0);
        for r in todo {
            if r.status == Status::Submit && tries >= HOURLY_LIMIT {
                later.push(r.repo);
                continue;
            }
            println!();
            let verb = if r.status == Status::Seed {
                "Seed"
            } else {
                "Share"
            };
            if !self.ask.yes()
                && !self
                    .ask
                    .line(
                        &format!("==> {verb} {} ({})? [y/N] ", r.repo, r.size),
                        false,
                    )?
                    .to_lowercase()
                    .starts_with('y')
            {
                continue;
            }
            let done = if r.status == Status::Seed {
                self.seed_listed(&r.repo, Some(&r.snap), &key).await
            } else {
                tries += 1;
                let args = SubmitArgs {
                    repo: r.repo.clone(),
                    src: r.snap.clone(),
                    revision: Some(r.rev.clone()),
                    key: Some(key.clone()),
                    name: None,
                    out: None,
                    direct: false,
                    license: None,
                    web_seed: None,
                    dry_run: false,
                    command: "pf seed --hf-cache",
                    threads,
                };
                self.submit_new(args).await
            };
            match done {
                Ok(()) => {}
                Err(Error::RateLimited(_)) => {
                    later.push(r.repo);
                    tries = HOURLY_LIMIT;
                }
                Err(e @ Error::NeedsYou { .. }) => needs.push(e),
                Err(e) => {
                    eprintln!(
                        "error: {}\n    {} skipped; continuing",
                        crate::util::text::printable(&e.to_string()),
                        crate::util::text::printable(&r.repo)
                    );
                    failed.push(r.repo);
                }
            }
        }
        if !needs.is_empty() {
            println!(
                "\n==> Needs you: no torrent client could be reached for these. Nothing was submitted."
            );
            println!(
                "    Open each .torrent in your torrent client and save to the folder shown. Then run"
            );
            println!("    this again without -y and press Enter when each one says Seeding.");
            for e in &needs {
                if let Error::NeedsYou {
                    repo,
                    torrent,
                    save_dir,
                } = e
                {
                    println!(
                        "    {repo}\n        open:    {}\n        save to: {}",
                        torrent.display(),
                        save_dir.display()
                    );
                }
            }
        }
        if !failed.is_empty() {
            println!(
                "\n==> Not done (see the error above each one): {}",
                failed.join(" ")
            );
        }
        if !later.is_empty() {
            println!(
                "\n==> Next hour: Pirate Face takes {HOURLY_LIMIT} submissions an hour. Run this again then for: {}",
                later.join(" ")
            );
        }
        Ok(())
    }
}
