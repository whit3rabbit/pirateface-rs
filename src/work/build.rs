//! Builds one job's hybrid torrent by streaming its files from Hugging Face, and checks the result
//! against the job: every size, and every LFS sha256 the lease names.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::blocks::BlockSidecar;
use super::checkpoint::{Progress, ceil_blocks};
use super::errors::{WorkError, WorkResult};
use super::hasher::Hashing;
use super::job::Job;
use super::renewal::Lease;
use super::source::{RateLimiter, StreamCtx};
use super::{Ctx, WorkProgress};
use crate::torrent::hybrid::{self, merkle::BLOCK, piece_length};

/// What a build needs beyond the job and the run's context.
pub struct BuildArgs {
    pub saved: Progress,
    pub blocks: Option<BlockSidecar>,
    pub lease: Arc<Lease>,
    pub threads: usize,
    pub connections: usize,
    pub rate: Option<Arc<RateLimiter>>,
}

pub struct Built {
    pub data: Vec<u8>,
    pub manifest: Value,
    pub v1: String,
    pub blocks: Option<BlockSidecar>,
}

/// Keep the finished files' and the partial file's block hashes from the last run, and check the
/// partial file's against its saved piece roots.
fn keep_blocks(
    blocks: &mut BlockSidecar,
    ctx: &Ctx,
    saved: &Progress,
    plen: u64,
) -> WorkResult<()> {
    let path = ctx.lane.blocks_path();
    let leftover = std::fs::metadata(&path).is_ok_and(|m| m.len() > 0);
    if saved.is_empty() && leftover {
        println!("    Discarding incomplete block hashes; no finished file was checkpointed.");
    }
    let mut kept: Vec<(String, u64)> = saved
        .done
        .iter()
        .map(|f| (f.path.clone(), ceil_blocks(f.size)))
        .collect();
    if let Some(p) = &saved.partial {
        kept.push((p.path.clone(), p.offset / BLOCK as u64));
    }
    blocks
        .keep(&kept)
        .map_err(|e| WorkError::Local(format!("{}: {e}", path.display())))?;
    if let Some(p) = &saved.partial {
        blocks
            .verify_partial(&p.path, &p.roots, plen)
            .map_err(WorkError::Checkpoint)?;
    }
    Ok(())
}

/// Renew once before streaming; one bounded retry, so a brief blip does not cost the whole job.
async fn start_lease(lease: &Lease, repo: &str) -> WorkResult<()> {
    if lease.renew().await? == 0 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if lease.renew().await? == 0 {
            return Err(WorkError::Unreachable(format!(
                "could not reach the site to renew the lease for {repo}"
            )));
        }
    }
    lease.start();
    Ok(())
}

fn verify(job: &Job, sums: &std::collections::HashMap<String, (String, u64)>) -> WorkResult<Value> {
    let files = job.sorted_files();
    let rev: String = job.revision.chars().take(12).collect();
    for f in &files {
        let (digest, size) = sums
            .get(&f.path)
            .map_or((None, None), |(d, s)| (Some(d), Some(*s)));
        if size != f.size {
            let shown = size.map_or_else(|| "None".to_owned(), |s| s.to_string());
            let want = f.size.map_or_else(|| "None".to_owned(), |s| s.to_string());
            return Err(WorkError::Failed(format!(
                "{} is {shown} bytes from Hugging Face, not {want}.",
                f.path
            )));
        }
        if let Some(expected) = f.expected_sha()
            && digest.map(|d| Value::String(d.clone())).as_ref() != Some(expected)
        {
            return Err(WorkError::Failed(format!(
                "{} does not match its LFS SHA-256 at {rev}.",
                f.path
            )));
        }
    }
    Ok(Value::Array(
        files
            .iter()
            .map(|f| json!({"path": f.path, "sha256": sums.get(&f.path).map(|s| s.0.clone())}))
            .collect(),
    ))
}

/// Stream and hash the job (piece checkpoints with one thread, file-boundary checkpoints with more),
/// assemble the torrent, renew a last time and check every file. The heartbeat is left running for the
/// caller to stop after the block proofs.
pub async fn build(ctx: &Ctx, job: &Job, args: BuildArgs) -> WorkResult<Built> {
    let BuildArgs {
        saved,
        mut blocks,
        lease,
        mut threads,
        connections,
        rate,
    } = args;
    let files = job.sorted_files();
    let total = files
        .iter()
        .filter_map(|f| f.size)
        .try_fold(0u64, u64::checked_add)
        .ok_or_else(|| WorkError::Oversize("file sizes overflow 64 bits".into()))?;
    let plen = piece_length(total);
    let proofs = blocks.is_some();
    if threads > 1 && saved.partial.is_some() {
        println!("    Resuming a partial file with one thread for this job.");
        threads = 1;
    }
    if threads > 1 {
        println!("    Hashing up to {threads} files at once with file-boundary checkpoints.");
    }
    if let Some(b) = blocks.as_mut() {
        keep_blocks(b, ctx, &saved, plen)?;
    }
    start_lease(&lease, &job.repo_id).await?;
    let progress: Arc<dyn WorkProgress> = ctx.progress.clone();
    progress.start(total);
    let tick = Arc::new(Mutex::new(()));
    let (l, p) = (lease.clone(), progress.clone());
    let on_read = Arc::new(move |n: u64| {
        let _one_at_a_time = tick.lock();
        l.note(n)?;
        p.advance(n);
        Ok(())
    });
    if !saved.is_empty() {
        println!(
            "    resuming: {} of {} files already hashed",
            saved.done.len(),
            files.len()
        );
        let reused = saved
            .done
            .iter()
            .map(|f| f.size)
            .fold(0u64, u64::saturating_add)
            .saturating_add(saved.partial.as_ref().map_or(0, |p| p.offset));
        lease.note(reused)?;
        progress.reuse(reused);
    }
    // Dropping this build (Ctrl-C) stops its streams; the blocking hasher sees it at its next read.
    let cancel = CancellationToken::new();
    let _stop_on_drop = cancel.clone().drop_guard();
    let hashing = Hashing {
        stream: StreamCtx {
            handle: tokio::runtime::Handle::current(),
            hf: ctx.hf.clone(),
            repo: job.repo_id.clone(),
            revision: job.revision.clone(),
            on_read,
            rate,
            connections,
            cancel,
            spans: StreamCtx::lookahead(connections),
        },
        job: job.clone(),
        lane: ctx.lane.clone(),
        files: files.clone(),
        plen,
        proofs,
        done: saved.done,
        partial: saved.partial,
        blocks: blocks.take(),
    };
    let hashed = tokio::task::spawn_blocking(move || hashing.run(threads)).await;
    progress.finish();
    let hashed = hashed.map_err(|e| WorkError::Local(e.to_string()))??;
    let paths: Vec<Vec<String>> = files
        .iter()
        .map(|f| f.path.split('/').map(str::to_owned).collect())
        .collect();
    let built = hybrid::assemble(
        &job.torrent_name(),
        &paths,
        &hashed.hashed,
        &ctx.trackers,
        plen,
    )
    .map_err(|e| WorkError::Failed(e.to_string()))?;
    lease.renew().await?; // the last renewal before the result is submitted
    let manifest = verify(job, &hashed.sums)?;
    Ok(Built {
        data: built.torrent,
        manifest,
        v1: built.v1,
        blocks: hashed.blocks,
    })
}
