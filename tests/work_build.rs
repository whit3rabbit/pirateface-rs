//! One leased job streamed from a mock Hugging Face: the streamed build equals the folder builder's
//! torrent and block hashes, parallel equals sequential, interrupted builds resume from their
//! checkpoints, and the source checks hold (sha256, token scope, Range spans, shared rate limit).
#![allow(clippy::unwrap_used)]

mod work_support;

use std::sync::Arc;

use pirateface::torrent::hybrid::{self, Options, piece_length};
use pirateface::work::renewal::Lease;
use pirateface::work::source::{RateLimiter, SPAN};
use pirateface::work::{BlockSidecar, BuildArgs, Ctx, Progress, WorkError, build, load_progress};
use wiremock::MockServer;
use work_support::*;

fn data() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a", vec![b'a'; 600_001]),
        ("b", vec![b'b'; 32_768]),
        ("sub/c", vec![b'c'; 17]),
    ]
}

struct Setup {
    files: HfFiles,
    _hf: MockServer,
    site: MockServer,
    dir: tempfile::TempDir,
    hf_uri: String,
}

async fn setup(files: &[(&str, Vec<u8>)]) -> Setup {
    let files = HfFiles::new(files);
    let hf = hf_server(&files, false).await;
    let site = MockServer::start().await;
    WorkSite::default()
        .mount(&site, serde_json::json!([]))
        .await;
    Setup {
        hf_uri: hf.uri(),
        files,
        _hf: hf,
        site,
        dir: tempfile::tempdir().unwrap(),
    }
}

impl Setup {
    fn ctx(&self, lane: &str, token: Option<&str>) -> Ctx {
        ctx(&self.site.uri(), &self.hf_uri, self.dir.path(), lane, token)
    }
}

/// Build the job on `lane` with `threads`; returns (torrent, manifest, sidecar bytes) or the error.
async fn run(
    s: &Setup,
    lane: &str,
    files: &[(&str, Vec<u8>)],
    threads: usize,
    rate: Option<Arc<RateLimiter>>,
) -> Result<(Vec<u8>, serde_json::Value, Vec<u8>), WorkError> {
    let ctx = s.ctx(lane, Some("test-token"));
    let job = parse(&job("job", files));
    let total = files.iter().map(|(_, d)| d.len() as u64).sum();
    let plen = piece_length(total);
    std::fs::create_dir_all(&ctx.lane.dir).unwrap();
    let saved: Progress = load_progress(&ctx.lane, &job, plen, true);
    let blocks = BlockSidecar::open(&ctx.lane.blocks_path()).unwrap();
    let lease = Arc::new(Lease::new(ctx.site.clone(), KEY, "job", total, None));
    let args = BuildArgs {
        saved,
        blocks: Some(blocks),
        lease: lease.clone(),
        threads,
        connections: 2,
        rate,
    };
    let built = build(&ctx, &job, args).await;
    lease.stop();
    let built = built?;
    assert_eq!(lease.done(), total);
    drop(built.blocks);
    let sidecar = std::fs::read(ctx.lane.blocks_path()).unwrap();
    Ok((built.data, built.manifest, sidecar))
}

/// The torrent and block hashes the folder builder makes from the same files.
fn reference(files: &[(&str, Vec<u8>)]) -> (Vec<u8>, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    // The folder builder names the torrent after its root: the v1.1 name pf work gives `org/model`.
    let root = dir.path().join(format!("org--model@{}", &REV[..12]));
    for (p, d) in files {
        let f = root.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, d).unwrap();
    }
    let opts = Options {
        keep_blocks: true,
        ..Default::default()
    };
    let mut built = hybrid::build(&root, None, &trackers(), None, opts).unwrap();
    let mut blocks = Vec::new();
    use std::io::{Read, Seek, SeekFrom};
    let b = built.blocks.as_mut().unwrap();
    b.file.seek(SeekFrom::Start(0)).unwrap();
    b.file.read_to_end(&mut blocks).unwrap();
    (built.torrent, blocks)
}

#[tokio::test(flavor = "multi_thread")]
async fn streamed_build_equals_the_folder_builder() {
    let files = data();
    let s = setup(&files).await;
    let (torrent, manifest, blocks) = run(&s, "serial", &files, 1, None).await.unwrap();
    assert_eq!((torrent, blocks), reference(&files));
    assert_eq!(manifest[2]["path"], "sub/c");
    assert_eq!(manifest[2]["sha256"], sha(&files[2].1));
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_streams_match_sequential_bytes_manifest_and_proofs() {
    let files = data();
    let s = setup(&files).await;
    let serial = run(&s, "serial", &files, 1, None).await.unwrap();
    assert_eq!(run(&s, "two", &files, 2, None).await.unwrap(), serial);
    assert_eq!(run(&s, "many", &files, 8, None).await.unwrap(), serial);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_stream_keeps_the_finished_prefix_and_resumes() {
    let files = data();
    let s = setup(&files).await;
    let expected = run(&s, "serial", &files, 1, None).await.unwrap();
    s.files.fail.lock().unwrap().insert(("b".into(), 0));
    let e = run(&s, "resume", &files, 2, None).await.unwrap_err();
    assert!(
        e.to_string()
            .contains("b: Hugging Face refused the request (404)"),
        "{e}"
    );
    let ctx = s.ctx("resume", None);
    let job = parse(&job("job", &files));
    let plen = piece_length(files.iter().map(|(_, d)| d.len() as u64).sum());
    let saved = load_progress(&ctx.lane, &job, plen, true);
    assert_eq!(
        saved
            .done
            .iter()
            .map(|d| d.path.as_str())
            .collect::<Vec<_>>(),
        ["a"]
    );
    assert!(saved.partial.is_none());
    s.files.fail.lock().unwrap().clear();
    let before = s.files.seen().len();
    assert_eq!(run(&s, "resume", &files, 3, None).await.unwrap(), expected);
    let after: Vec<_> = s.files.seen()[before..].to_vec();
    let mut opened: Vec<&str> = after.iter().map(|r| r.0.as_str()).collect();
    opened.sort();
    opened.dedup();
    assert_eq!(opened, ["b", "sub/c"]);
    assert!(after.iter().all(|r| r.2 == 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_file_resumes_at_its_piece_offset() {
    // One file over a span: the second span fails, so only a piece checkpoint survives.
    let big: Vec<u8> = (0..SPAN + 300_000).map(|i| (i % 251) as u8).collect();
    let files = vec![("big.bin", big), ("small", vec![7u8; 5000])];
    let s = setup(&files).await;
    s.files
        .fail
        .lock()
        .unwrap()
        .insert(("big.bin".into(), SPAN));
    assert!(run(&s, "piece", &files, 1, None).await.is_err());
    let ctx = s.ctx("piece", None);
    let job = parse(&job("job", &files));
    let plen = piece_length(files.iter().map(|(_, d)| d.len() as u64).sum());
    let saved = load_progress(&ctx.lane, &job, plen, true);
    let partial = saved.partial.clone().expect("a piece checkpoint");
    assert!(saved.done.is_empty());
    assert!(partial.offset > 0 && partial.offset.is_multiple_of(plen));
    s.files.fail.lock().unwrap().clear();
    let before = s.files.seen().len();
    // More threads than one: a partial file still resumes on one thread.
    let resumed = run(&s, "piece", &files, 3, None).await.unwrap();
    let first = &s.files.seen()[before];
    assert_eq!((first.0.as_str(), first.2), ("big.bin", partial.offset));
    let (torrent, blocks) = reference(&files);
    assert_eq!((resumed.0, resumed.2), (torrent, blocks));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_does_not_match_its_lfs_sha256_is_rejected() {
    let files = data();
    let s = setup(&files).await;
    s.files
        .files
        .lock()
        .unwrap()
        .insert("sub/c".into(), vec![b'x'; 17]);
    let e = run(&s, "bad", &files, 2, None).await.unwrap_err();
    assert!(matches!(e, WorkError::Failed(_)));
    assert_eq!(
        e.to_string(),
        format!("sub/c does not match its LFS SHA-256 at {}.", &REV[..12])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_request_carries_the_hub_token_to_the_hub_host_only() {
    let files = data();
    let s = setup(&files).await;
    run(&s, "auth", &files, 3, None).await.unwrap();
    let seen = s.files.seen();
    // A probe for the first span finds the length, then one fetch per span.
    assert_eq!(seen.len(), 2 * files.len());
    assert!(
        seen.iter()
            .all(|r| r.1.as_deref() == Some("Bearer test-token"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_files_share_one_rate_limiter_in_span_sized_ranges() {
    let files = data();
    let s = setup(&files).await;
    let budget = Arc::new(RateLimiter::new(100_000_000.0));
    run(&s, "ranged", &files, 2, Some(budget.clone()))
        .await
        .unwrap();
    let total: u64 = files.iter().map(|(_, d)| d.len() as u64).sum();
    assert_eq!(budget.bytes_read(), total);
    assert!(s.files.seen().iter().all(|r| r.3 - r.2 < SPAN));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cdn_redirect_is_reused_without_the_token() {
    use wiremock::matchers::path_regex;
    use wiremock::{Mock, ResponseTemplate};
    let files = data();
    let cdn_files = HfFiles::new(&files);
    let cdn = MockServer::start().await;
    cdn_files.mount(&cdn).await;
    let hf = MockServer::start().await;
    let target = cdn.uri();
    Mock::given(path_regex("^/org/model/resolve/"))
        .respond_with(move |req: &wiremock::Request| {
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{target}{}", req.url.path()).as_str())
        })
        .mount(&hf)
        .await;
    let site = MockServer::start().await;
    WorkSite::default()
        .mount(&site, serde_json::json!([]))
        .await;
    let s = Setup {
        hf_uri: hf.uri(),
        files: cdn_files.clone(),
        _hf: hf,
        site,
        dir: tempfile::tempdir().unwrap(),
    };
    let built = run(&s, "cdn", &files, 1, None).await.unwrap();
    assert_eq!((built.0, built.2), reference(&files));
    let seen = cdn_files.seen();
    assert!(
        seen.iter().all(|r| r.1.is_none()),
        "the token reached the CDN: {seen:?}"
    );
}
