//! Stream tests: no network, fetches are cancelled or never made.

#![allow(clippy::unwrap_used)]

use super::*;

/// A stream over bytes already in hand: no fetches, no network.
fn stream(rt: &tokio::runtime::Runtime, chunk: &[u8]) -> Stream {
    let config = crate::config::Config::from_env().unwrap();
    let hf = Arc::new(HfClient::new(&config).unwrap());
    let fetcher = Fetcher::new(
        hf,
        "http://127.0.0.1:9/x".into(),
        "x",
        None,
        Default::default(),
    );
    Stream {
        fetcher: Arc::new(fetcher),
        handle: rt.handle().clone(),
        next: chunk.len() as u64,
        length: chunk.len() as u64,
        ahead: VecDeque::new(),
        connections: 4,
        spans: StreamCtx::lookahead(4),
        chunk: chunk.to_vec(),
        held: None,
        at: 0,
        sha: Arc::new(Mutex::new(ResumableSha256::new())),
        size: 0,
        expected: None,
        finished: None,
        error: None,
        on_read: Arc::new(|_| Ok(())),
    }
}

/// A stream of `spans` spans whose fetches stop at once (cancelled), sharing `lookahead`.
fn spanning(rt: &tokio::runtime::Runtime, lookahead: &Arc<Semaphore>, spans: u64) -> Stream {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut s = stream(rt, b"");
    s.fetcher = Arc::new(Fetcher::new(
        s.fetcher.hf.clone(),
        "http://127.0.0.1:9/x".into(),
        "x",
        None,
        cancel,
    ));
    (s.next, s.length, s.spans) = (0, spans * SPAN, lookahead.clone());
    s.top_up();
    s
}

#[test]
fn lookahead_is_shared_and_each_stream_keeps_one_span() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let alone = StreamCtx::lookahead(4);
    assert_eq!(
        spanning(&rt, &alone, 10).ahead.len(),
        4,
        "one stream: as before"
    );
    let shared = StreamCtx::lookahead(4);
    let streams: Vec<Stream> = (0..4).map(|_| spanning(&rt, &shared, 10)).collect();
    let lens: Vec<usize> = streams.iter().map(|s| s.ahead.len()).collect();
    assert_eq!(
        lens,
        [4, 1, 1, 1],
        "3 shared permits, then one own span each"
    );
    assert_eq!(shared.available_permits(), 0);
    drop(streams);
    rt.block_on(async { tokio::time::sleep(Duration::from_millis(100)).await });
    assert_eq!(
        shared.available_permits(),
        3,
        "permits come back with their spans"
    );
}

fn poison(sha: &Arc<Mutex<ResumableSha256>>) {
    let s = sha.clone();
    let _ = std::thread::spawn(move || {
        let _g = s.lock().unwrap();
        panic!("poison the hash state");
    })
    .join();
    assert!(sha.is_poisoned());
}

#[test]
fn poisoned_hash_fails_the_read_instead_of_skipping_bytes() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut s = stream(&rt, b"some bytes");
    poison(&s.sha());
    let mut buf = [0u8; 64];
    assert!(s.read(&mut buf).is_err());
    assert!(s.finished().is_none());
}

#[test]
fn poisoned_hash_gives_no_digest() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut s = stream(&rt, b"");
    poison(&s.sha());
    assert!(s.read(&mut [0u8; 8]).is_err());
    assert!(s.finished().is_none());
}
