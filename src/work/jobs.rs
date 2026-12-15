//! One queued job: take it (or resume the saved one), build it, prove it, submit it, and report.

use std::sync::Arc;

use super::blocks::BlockSidecar;
use super::build::{BuildArgs, build};
use super::checkpoint::{Progress, load_progress};
use super::errors::{WorkError, WorkResult};
use super::job::{Job, aligned, gb, py_repr, py_repr_json, said};
use super::renewal::Lease;
use super::source::{RateLimiter, ensure_public_repo};
use super::state::{self, clear_files};
use super::{Ctx, Opts, site};
use crate::origin::Json;
use crate::seed::checks::torrent_size_or_fail;
use crate::seed::proofs;
use crate::torrent::hybrid::piece_length;
use crate::util::paths::listing_problems;

/// What one poll came to: a listed job, a job the site did not list, or nothing queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Polled {
    Listed,
    NotListed,
    Nothing,
}

/// The job's total size, refused when the lease does not say or it is over --max-size. The site can
/// lease past the cap it was asked for, so the client refuses rather than stream gigabytes nobody
/// asked for; the lease is kept to lapse on its own (given back, the same row comes straight back).
pub fn job_size(job: &Job, max_bytes: Option<u64>) -> WorkResult<u64> {
    let mut total = 0u64;
    for f in &job.files {
        let Some(size) = f.size else {
            return Err(WorkError::Oversize(format!(
                "{}: the lease does not say how big its files are",
                job.repo_id
            )));
        };
        total = total.checked_add(size).ok_or_else(|| {
            WorkError::Oversize(format!(
                "{}: the lease file sizes overflow 64 bits",
                job.repo_id
            ))
        })?;
    }
    if let Some(cap) = max_bytes.filter(|c| *c > 0 && total > *c) {
        return Err(WorkError::Oversize(format!(
            "{} is {}, over the {:.0} GiB cap this run asked for: not downloaded. Raise --max-size, or leave it off, to take jobs this size",
            job.repo_id,
            gb(total),
            cap as f64 / (1u64 << 30) as f64
        )));
    }
    Ok(total)
}

/// Give the lease back, best effort: unanswered, it lapses on its own.
async fn release(ctx: &Ctx, job: &Job) {
    let _ = site::release(&ctx.site, &ctx.key, &job.lease_id).await;
}

type Submission = (Vec<u8>, serde_json::Value, String, serde_json::Value);

/// Build, size-check and prove the job with one lease heartbeat, stopped once the proofs are in.
async fn attempt(ctx: &Ctx, opts: &Opts, job: &Job, saved: Progress) -> WorkResult<Submission> {
    let blocks =
        match proofs::enabled() {
            true => Some(BlockSidecar::open(&ctx.lane.blocks_path()).map_err(|e| {
                WorkError::Local(format!("{}: {e}", ctx.lane.blocks_path().display()))
            })?),
            false => None,
        };
    let total = job
        .files
        .iter()
        .filter_map(|f| f.size)
        .fold(0u64, u64::saturating_add);
    let lease = Arc::new(Lease::new(
        ctx.site.clone(),
        &ctx.key,
        &job.lease_id,
        total,
        ctx.lane.name.as_deref(),
    ));
    let rate = opts.rate.map(|r| Arc::new(RateLimiter::new(r)));
    let args = BuildArgs {
        saved,
        blocks,
        lease: lease.clone(),
        threads: opts.threads,
        connections: opts.connections,
        rate,
    };
    let result = async {
        let mut built = build(ctx, job, args).await?;
        torrent_size_or_fail(&built.data)?;
        let mut proof_blocks = match built.blocks.as_mut() {
            Some(b) => Some(b.to_blocks().map_err(|e| WorkError::Local(e.to_string()))?),
            None => None,
        };
        let answer = proofs::answer(&ctx.site, &ctx.key, &built.data, proof_blocks.as_mut()).await;
        Ok((built.data, built.manifest, built.v1, answer))
    }
    .await;
    // The heartbeat stays alive through the proofs, then stops.
    lease.stop();
    result
}

async fn build_and_prove(ctx: &Ctx, opts: &Opts, job: &Job, total: u64) -> WorkResult<Submission> {
    if job.files.is_empty() {
        return Err(WorkError::Failed(format!(
            "{}: every leased file is excluded from the torrent; nothing to build",
            job.repo_id
        )));
    }
    let paths: Vec<&str> = job.files.iter().map(|f| f.path.as_str()).collect();
    if let Some(why) = listing_problems(paths.iter().copied()).into_iter().next() {
        return Err(WorkError::Failed(format!("refusing to pack {why}")));
    }
    ensure_public_repo(&ctx.hf, &job.repo_id, &job.revision).await?;
    state::save(&ctx.lane, job)?;
    let plen = piece_length(total);
    let saved = load_progress(&ctx.lane, job, plen, proofs::enabled());
    let had = !saved.is_empty();
    match attempt(ctx, opts, job, saved).await {
        // A checkpoint that does not check out is discarded rather than ending the run.
        Err(WorkError::Checkpoint(e)) if had => {
            println!("    Discarded unusable checkpoint ({e}); rebuilding from scratch.");
            clear_files(&ctx.lane)?;
            attempt(ctx, opts, job, Progress::default()).await
        }
        other => other,
    }
}

pub async fn process_job(ctx: &Ctx, opts: &Opts, job: Job) -> WorkResult<Polled> {
    let (job, skipped) = job.without_skipped();
    let total = job_size(&job, opts.max_bytes)?;
    let rev: String = job.revision.chars().take(12).collect();
    let mut files = job.files.len().to_string();
    if skipped > 0 {
        files.push_str(&format!(" (skipped {skipped})"));
    }
    aligned(&[
        ("revision", rev),
        ("files", files),
        ("size", gb(total)),
        ("leased", job.repo_id.clone()),
    ]);
    let (data, manifest, infohash, block_proofs) =
        match build_and_prove(ctx, opts, &job, total).await {
            Ok(s) => s,
            Err(e @ (WorkError::Unreachable(_) | WorkError::Stopped)) => return Err(e),
            Err(e @ (WorkError::Local(_) | WorkError::Checkpoint(_))) => {
                // A local failure is not a lease failure: give the lease back so the row can be offered
                // again, and keep the checkpoint for the next run.
                release(ctx, &job).await;
                return Err(e);
            }
            Err(e) => {
                state::clear(&ctx.lane, !matches!(e, WorkError::LeaseLost(_)))?;
                release(ctx, &job).await;
                return Err(e);
            }
        };
    let (status, answer, raw) = site::complete(
        &ctx.site,
        &ctx.key,
        &job.lease_id,
        &data,
        &manifest,
        &block_proofs,
    )
    .await;
    if site::transient(status) {
        // An answer with no error text still names its status, not "could not be reached".
        let fallback = match status {
            0 => "the site could not be reached".to_owned(),
            s => format!("HTTP {s}"),
        };
        return Err(WorkError::Unreachable(format!(
            "could not submit the torrent for {}: {}",
            crate::util::text::printable(&job.repo_id),
            said(answer.as_ref(), &fallback)
        )));
    }
    let a = answer.as_ref().and_then(|a| a.as_object());
    let listed = status == 200
        && a.is_some_and(|a| {
            a.get("ok") == Some(&serde_json::Value::Bool(true))
                && !a.get("error").is_some_and(super::job::truthy)
                && matches!(
                    a.get("status").and_then(|s| s.as_str()),
                    Some("approved" | "already_listed" | "pending")
                )
        });
    if listed {
        state::clear(&ctx.lane, true)?;
        let a = a.cloned().unwrap_or_default();
        if a.get("status").and_then(|s| s.as_str()) == Some("already_listed") {
            let other = a
                .get("infohash")
                .and_then(|h| h.as_str())
                .unwrap_or_default();
            println!(
                "    Already listed: {}/{} ({})",
                ctx.api,
                job.repo_id,
                crate::util::text::printable(other)
            );
        } else {
            aligned(&[
                ("listed", format!("{}/{}", ctx.api, job.repo_id)),
                ("infohash", infohash),
            ]);
        }
        return Ok(Polled::Listed);
    }
    // A refused job: give the lease back and clear the checkpoint, so the next poll takes the next job
    // instead of re-submitting a refused one or holding it for the 10-minute lapse.
    release(ctx, &job).await;
    state::clear(&ctx.lane, true)?;
    if status == 200 {
        // Parsed again with the key order kept: serde_json's map is sorted, Python's dict is not.
        let ordered = serde_json::from_slice::<Json>(&raw).ok();
        let shown = match (ordered, answer.as_ref()) {
            (Some(j), _) => py_repr_json(&j),
            (None, Some(a)) => py_repr(a),
            (None, None) => "None".to_owned(),
        };
        println!("    Not listed (unexpected 200 body): {shown}");
    } else {
        println!(
            "    Not listed ({status}): {}",
            said(answer.as_ref(), "request failed")
        );
    }
    Ok(Polled::NotListed)
}

/// Take one new job.
pub async fn work_once(ctx: &Ctx, opts: &Opts) -> WorkResult<Polled> {
    let (status, answer) = site::lease(
        &ctx.site,
        &ctx.key,
        ctx.lane.name.as_deref(),
        opts.max_bytes,
    )
    .await;
    if status == 204 {
        return Ok(Polled::Nothing);
    }
    if status == 409 {
        let lease_id = site::held_lease_id(answer.as_ref());
        let saved = match &lease_id {
            Some(_) => state::load(&ctx.lane).map_err(WorkError::Refused)?,
            None => None,
        };
        if let Some(saved) = saved.filter(|s| Some(&s.lease_id) == lease_id.as_ref()) {
            println!("Resuming saved lease for {}.", saved.repo_id);
            // An expired saved lease: let the loop pause before the next job; retrying at once spins.
            return Ok(match resume_once(ctx, opts, saved).await? {
                Polled::Nothing => Polled::NotListed,
                other => other,
            });
        }
        let why = said(answer.as_ref(), "lease already held");
        return Err(match lease_id {
            None => WorkError::Unreachable(format!("lease refused (409): {why}")),
            Some(_) => WorkError::LeaseHeld(format!(
                "lease refused (409): {why}; no checkpoint here names it"
            )),
        });
    }
    if site::transient(status) {
        return Err(WorkError::Unreachable(format!(
            "lease refused ({status}): {}",
            said(answer.as_ref(), "request failed")
        )));
    }
    if status != 200 {
        return Err(WorkError::Refused(format!(
            "lease refused ({status}): {}",
            said(answer.as_ref(), "request failed")
        )));
    }
    let raw = answer.unwrap_or_default();
    let job = Job::parse(&raw)
        .map_err(|p| WorkError::Local(format!("the site's job could not be read ({p})")))?;
    process_job(ctx, opts, job).await
}

/// Renew and process the saved job. `Nothing` when the saved lease can no longer be kept.
pub async fn resume_once(ctx: &Ctx, opts: &Opts, saved: Job) -> WorkResult<Polled> {
    // Size the saved lease by the files it will build, as a new lease is.
    let (saved, _) = saved.without_skipped();
    if let Err(e) = job_size(&saved, opts.max_bytes) {
        state::clear(&ctx.lane, false)?;
        return Err(e);
    }
    let (status, answer) = site::renew(
        &ctx.site,
        &ctx.key,
        &saved.lease_id,
        None,
        ctx.lane.name.as_deref(),
    )
    .await;
    if matches!(status, 401 | 403 | 404 | 410) {
        // Keep the finished-file and piece checkpoints: a later lease of the same job uses them.
        state::clear(&ctx.lane, false)?;
        let reason = match status {
            410 => "expired".to_owned(),
            s => format!("could not be renewed ({s})"),
        };
        eprintln!(
            "Saved lease checkpoint {} {reason}; taking a new job.",
            ctx.lane.lease_path().display()
        );
        return Ok(Polled::Nothing);
    }
    if site::transient(status) {
        return Err(WorkError::Unreachable(said(
            answer.as_ref(),
            &format!("lease renewal failed ({status})"),
        )));
    }
    if status != 200 {
        return Err(WorkError::Refused(format!(
            "could not resume lease ({status}): {}",
            said(answer.as_ref(), "request failed")
        )));
    }
    println!("Resuming {}.", saved.repo_id);
    process_job(ctx, opts, saved).await
}
