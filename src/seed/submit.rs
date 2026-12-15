//! `pf submit`, and the half of `pf seed` that shares a model Pirate Face does not list: stage, hash,
//! check against Hugging Face, accept the terms, start seeding, then POST.

use std::path::{Path, PathBuf};

use super::checks::{self, Answers, BodyParts, HfCheck};
use super::{Seeder, hub, package, proofs};
use crate::config::{Env, env_text, process_env};
use crate::error::{Error, Result};
use crate::torrent::hybrid::{self, Built};
use crate::util::atomic::write_bytes;
use crate::util::paths::{packing_name, repo_folder, unsafe_here};
use crate::util::patterns::{commit_id, is_repo};
use crate::work::WorkProgress;

pub const MAX_HASHING_THREADS: usize = 256;

/// --hashing-threads, else PF_HASHING_THREADS, else 1 (sequential reads are gentle on HDDs).
pub fn hashing_threads(flag: Option<usize>) -> Result<usize> {
    hashing_threads_in(&process_env, flag)
}

pub(super) fn hashing_threads_in(env: Env, flag: Option<usize>) -> Result<usize> {
    let n = match flag {
        Some(n) => n,
        None => match env_text(env, "PF_HASHING_THREADS").map(|s| s.trim().to_owned()) {
            Some(raw) if !raw.is_empty() => raw.parse().map_err(|_| {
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
/// when proofs are on). `progress` hears the bytes hashed.
pub fn build_torrent(
    src: &Path,
    save_dir: &Path,
    name: &str,
    trackers: &[String],
    threads: usize,
    progress: &dyn WorkProgress,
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
    let advance = |n: u64| progress.advance(n);
    let opts = hybrid::Options {
        threads,
        keep_sums: true,
        keep_blocks: proofs::enabled(),
        on_bytes: Some(&advance),
        ..Default::default()
    };
    progress.start(total_size(&from, &paths));
    let built = hybrid::build(&from, Some(paths.clone()), trackers, None, opts);
    progress.finish();
    Ok((paths, built?))
}

/// Sum of the files' sizes, for the progress total only: a file that cannot be read counts as 0 here
/// and fails the build itself with its real error.
pub(super) fn total_size(root: &Path, paths: &[String]) -> u64 {
    paths
        .iter()
        .filter_map(|p| {
            std::fs::metadata(p.split('/').fold(root.to_path_buf(), |a, c| a.join(c))).ok()
        })
        .fold(0, |sum, m| sum.saturating_add(m.len()))
}

/// A torrent about to be seeded, and where its files and .torrent are.
pub struct Share<'a> {
    pub repo: &'a str,
    pub data: &'a [u8],
    pub save_dir: &'a Path,
    pub v1: &'a str,
    pub v2: Option<&'a str>,
    pub name: &'a str,
    pub trackers: &'a [String],
    pub torrent_path: &'a Path,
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
        if !is_repo(&a.repo) {
            return Err(Error::Refused(
                "the repo must look like author/model".into(),
            ));
        }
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
        // A repo@revision pack is named <org>--<repo>@<commit_12> (Packing Standard v1.1, upstream
        // #417); a pack with no commit keeps the bare repo name.
        let name =
            a.name
                .clone()
                .unwrap_or_else(|| match a.revision.as_deref().and_then(commit_id) {
                    Some(rev) => packing_name(&a.repo, &rev),
                    None => a.repo.split('/').nth(1).unwrap_or(&a.repo).to_owned(),
                });
        if name.contains('/') || unsafe_here(&name).is_some() {
            return Err(Error::Refused(
                "the torrent name cannot leave its folder".into(),
            ));
        }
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
        let (src, sd, nm, tr, threads, progress) = (
            a.src.clone(),
            save_dir.clone(),
            name.clone(),
            trackers.clone(),
            a.threads,
            self.progress.clone(),
        );
        let (paths, mut built) = tokio::task::spawn_blocking(move || {
            build_torrent(&src, &sd, &nm, &tr, threads, progress.as_ref())
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))??;
        let torrent_path = out.join(format!("{name}.torrent"));
        let mode = a.key.as_ref().map(|_| 0o600);
        write_bytes(&torrent_path, &built.torrent, mode)?;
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
        let share = Share {
            repo: &a.repo,
            data: &built.torrent,
            save_dir: &save_dir,
            v1: &built.v1,
            v2: Some(&v2),
            name: &name,
            trackers: &trackers,
            torrent_path: &torrent_path,
        };
        self.start_seeding(&share, true).await?;
        let proof = proofs::answer(site, key, &built.torrent, built.blocks.as_mut()).await;
        if let (Some(b), Some(p)) = (body.as_object_mut(), proof.as_object()) {
            b.extend(p.clone());
        }
        let (code, answer) = site.submit(key, &body).await?;
        super::post::report_post(code, &answer, &a.repo, &a.src, &out, &torrent_path, &api)?;
        if self.per_file {
            // build_torrent just hashed every file: the per-file torrents need no recheck.
            self.seed_model(
                &built.torrent,
                &save_dir,
                &built.v1,
                true,
                Some(&a.repo),
                true,
            )
            .await;
        }
        Ok(())
    }

    /// Hand the torrent to the user's client, or show the magnet to open by hand. Under `-y` with no
    /// client nothing can wait for the user, so it stops with NeedsYou (before any POST).
    pub async fn start_seeding(&self, s: &Share<'_>, wait: bool) -> Result<()> {
        println!("\n==> Start seeding");
        let dir = s.save_dir.to_string_lossy();
        // Per-file swarms need a v2 client (qBittorrent or spill), which should hold the model too.
        match crate::clients::add(s.data, &dir, s.v1, self.per_file).await? {
            Some(done) => println!("    {done}"),
            None if self.ask.yes() => {
                return Err(Error::NeedsYou {
                    repo: s.repo.to_owned(),
                    torrent: s.torrent_path.to_path_buf(),
                    save_dir: s.save_dir.to_path_buf(),
                });
            }
            None => {
                let link = package::magnet(s.v1, s.v2, Some(s.name), s.trackers);
                println!(
                    "    Open this magnet in your torrent client, and save the files to {}",
                    s.save_dir.display()
                );
                println!("    so it finds them and starts seeding.\n{link}");
                println!("    Or open the file: {}", s.torrent_path.display());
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

#[cfg(test)]
mod tests {
    use super::hashing_threads_in;
    use crate::config::test_env;

    #[test]
    fn hashing_threads_flag_then_env_then_one() {
        let threads = |env: &[(&str, &str)], flag| hashing_threads_in(&test_env(env), flag);
        assert_eq!(threads(&[], None).ok(), Some(1));
        assert_eq!(
            threads(&[("PF_HASHING_THREADS", " 8 ")], None).ok(),
            Some(8)
        );
        assert_eq!(
            threads(&[("PF_HASHING_THREADS", "8")], Some(2)).ok(),
            Some(2)
        );
        assert_eq!(threads(&[("PF_HASHING_THREADS", "")], None).ok(), Some(1));
        for bad in ["0", "257", "four"] {
            let e = threads(&[("PF_HASHING_THREADS", bad)], None).expect_err(bad);
            assert!(e.to_string().contains("PF_HASHING_THREADS"), "{bad}: {e}");
        }
    }
}
