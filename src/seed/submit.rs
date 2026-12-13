//! `pf submit`, and the half of `pf seed` that shares a model Pirate Face does not list: stage, hash,
//! check against Hugging Face, accept the terms, start seeding, then POST.

use std::path::{Path, PathBuf};

use super::checks::{self, Answers, BodyParts, HfCheck};
use super::{Seeder, hub, package, proofs};
use crate::error::{Error, Result};
use crate::torrent::hybrid::{self, Built};
use crate::util::atomic::write_bytes;
use crate::util::paths::repo_folder;

pub const MAX_HASHING_THREADS: usize = 256;

/// --hashing-threads, else PF_HASHING_THREADS, else 1 (sequential reads are gentle on HDDs).
pub fn hashing_threads(flag: Option<usize>) -> Result<usize> {
    let n = match flag {
        Some(n) => n,
        None => match std::env::var("PF_HASHING_THREADS").map(|s| s.trim().to_owned()) {
            Ok(raw) if !raw.is_empty() => raw.parse().map_err(|_| {
                Error::Refused(format!("PF_HASHING_THREADS must be a whole number from 1 to {MAX_HASHING_THREADS}, not {raw:?}"))
            })?,
            _ => 1,
        },
    };
    if !(1..=MAX_HASHING_THREADS).contains(&n) {
        return Err(Error::Refused(format!(
            "--hashing-threads (or PF_HASHING_THREADS) must be from 1 to {MAX_HASHING_THREADS}"
        )));
    }
    Ok(n)
}

/// Stage `src` under save_dir/name, then hash it into a hybrid torrent (with sha256s, and block hashes
/// when proofs are on).
pub fn build_torrent(
    src: &Path,
    save_dir: &Path,
    name: &str,
    trackers: &[String],
    threads: usize,
) -> Result<(Vec<String>, Built)> {
    println!("==> Selecting files in {}", src.display());
    let root = save_dir.join(name);
    let (paths, skipped) = package::stage(src, &root)?;
    skipped.iter().for_each(|p| println!("    skip  {p}"));
    if paths.is_empty() {
        return Err(Error::Refused("no files left to package".into()));
    }
    println!(
        "    {} files included, {} skipped",
        paths.len(),
        skipped.len()
    );
    println!("==> Hashing and creating the torrent");
    // A staged copy may be the source itself (src == dest): build from wherever the files are.
    let from = if root.exists() {
        root
    } else {
        src.to_path_buf()
    };
    let opts = hybrid::Options {
        threads,
        keep_sums: true,
        keep_blocks: proofs::enabled(),
        ..Default::default()
    };
    let built = hybrid::build(&from, Some(paths.clone()), trackers, None, opts)?;
    Ok((paths, built))
}

pub struct SubmitArgs {
    pub repo: String,
    pub src: PathBuf,
    pub revision: Option<String>,
    pub key: Option<String>,
    pub name: Option<String>,
    pub out: Option<PathBuf>,
    pub direct: bool,
    pub license: Option<String>,
    pub web_seed: Option<String>,
    pub dry_run: bool,
    pub command: &'static str,
    pub threads: usize,
}

impl Seeder<'_> {
    pub async fn submit_new(&self, a: SubmitArgs) -> Result<()> {
        let (site, api) = (self.dl.site(), self.dl.config().api.clone());
        checks::check_client_version(site).await?;
        if !a.direct {
            // A gate on Hugging Face is a gate here: refuse before any hashing, client add or POST.
            if let Some(why) = hub::gate_problem(self.dl.hf(), &a.repo, a.revision.as_deref()).await
            {
                return Err(Error::Refused(format!(
                    "{why}; refusing to package or submit it"
                )));
            }
        }
        let name = a
            .name
            .clone()
            .unwrap_or_else(|| a.repo.split('/').nth(1).unwrap_or(&a.repo).to_owned());
        let out = a
            .out
            .clone()
            .unwrap_or_else(|| self.dl.config().seeds_dir.join(repo_folder(&a.repo)));
        let save_dir = out.join("files");
        let mut answers = Answers {
            dry_run: a.dry_run,
            skipped: Vec::new(),
            ask: self.ask,
        };
        // Trackers sit outside the info dict: the infohash is the same with or without a key.
        let trackers = site.trackers(a.key.as_deref()).await;
        let (src, sd, nm, tr, threads) = (
            a.src.clone(),
            save_dir.clone(),
            name.clone(),
            trackers.clone(),
            a.threads,
        );
        let (paths, mut built) =
            tokio::task::spawn_blocking(move || build_torrent(&src, &sd, &nm, &tr, threads))
                .await
                .map_err(|e| Error::Other(e.to_string()))??;
        let torrent_path = out.join(format!("{name}.torrent"));
        write_bytes(&torrent_path, &built.torrent, None)?;
        let licenses = hub::licenses_or_fail(site).await?;
        let check = if a.direct {
            println!("==> Direct listing: skipping the Hugging Face check");
            HfCheck {
                matched: None,
                revision: a.revision.clone().or_else(|| Some(built.v1.clone())),
                license: a.license.clone().unwrap_or_else(|| "-".into()),
            }
        } else {
            checks::check_hugging_face(
                self.dl.hf(),
                &a.repo,
                a.revision.clone(),
                a.license.as_deref(),
                &built.sums,
                &licenses,
                &mut answers,
            )
            .await?
        };
        let lic = checks::choose_license(
            &a.repo,
            &check.license,
            &built.sums,
            &licenses,
            &mut answers,
            &api,
        )?;
        let evidence = checks::evidence_for(
            &a.repo,
            check.revision.as_deref(),
            lic.as_deref(),
            check.matched.as_deref(),
            a.direct,
            a.command,
            &mut answers,
        )?;
        let v2 = built.v2.clone();
        let mut body = checks::request_body(BodyParts {
            repo: &a.repo,
            revision: check.revision.as_deref(),
            license: lic.as_deref(),
            evidence: evidence.as_deref(),
            sums: &built.sums,
            data: &built.torrent,
            magnet: package::magnet(&built.v1, Some(&v2), None, &[]), // the site adds the trackers
            readme: &save_dir.join(&name).join("README.md"),
            web_seed: a.web_seed.as_deref(),
        })?;
        if a.dry_run {
            super::post::print_dry_run(
                &body,
                &built.torrent,
                &built.v1,
                Some(&v2),
                &torrent_path,
                &answers.skipped,
                &api,
            );
            return Ok(());
        }
        let key = a
            .key
            .as_deref()
            .ok_or_else(|| Error::Refused("a submission needs your Pirate Face key".into()))?;
        // Terms first: nothing is shared to the swarm before the user accepted them.
        super::post::confirm_terms(
            &api,
            &a.repo,
            lic.as_deref().unwrap_or("-"),
            paths.len(),
            &out,
            self.ask,
        )?;
        self.start_seeding(
            &built.torrent,
            &save_dir,
            &built.v1,
            Some(&v2),
            &name,
            &trackers,
            &torrent_path,
            true,
        )
        .await?;
        let proof = proofs::answer(site, key, &built.torrent, built.blocks.as_mut()).await;
        if let (Some(b), Some(p)) = (body.as_object_mut(), proof.as_object()) {
            b.extend(p.clone());
        }
        let (code, answer) = site.submit(key, &body).await?;
        super::post::report_post(code, &answer, &a.repo, &a.src, &out, &torrent_path, &api)
    }

    /// Hand the torrent to the user's client, or show the magnet to open by hand.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_seeding(
        &self,
        data: &[u8],
        save_dir: &Path,
        v1: &str,
        v2: Option<&str>,
        name: &str,
        trackers: &[String],
        torrent_path: &Path,
        wait: bool,
    ) -> Result<()> {
        println!("\n==> Start seeding");
        let dir = save_dir.to_string_lossy();
        match crate::clients::add(data, &dir, v1, false).await? {
            Some(done) => println!("    {done}"),
            None if self.ask.yes() => {
                return Err(Error::Refused(format!(
                    "no torrent client answered. {} Open {} and save to {}",
                    crate::clients::HELP,
                    torrent_path.display(),
                    save_dir.display()
                )));
            }
            None => {
                let link = package::magnet(v1, v2, Some(name), trackers);
                println!(
                    "    Open this magnet in your torrent client, and save the files to {}",
                    save_dir.display()
                );
                println!("    so it finds them and starts seeding.\n{link}");
                println!("    Or open the file: {}", torrent_path.display());
                if wait {
                    self.ask
                        .line("    Press Enter once it says Seeding. ", false)?;
                }
            }
        }
        println!("    Keep it running. BitTorrent shows your IP address to other peers.");
        Ok(())
    }
}
