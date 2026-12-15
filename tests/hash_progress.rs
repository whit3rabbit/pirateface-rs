//! Hashing progress: `hybrid::Options::on_bytes` reports every byte read, once, from any number of
//! hashing threads, and `build_torrent` brackets the hash with start(total) and finish().
#![allow(clippy::unwrap_used)]

use std::io::Cursor;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use pirateface::torrent::hybrid::{Options, Source, build_from};
use pirateface::work::WorkProgress;

fn mem(name: &str, len: usize) -> Source {
    let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    Source {
        path: vec![name.to_owned()],
        open: Box::new(move || Ok(Box::new(Cursor::new(data.clone())))),
    }
}

fn tr() -> Vec<String> {
    vec!["udp://tracker.pirateface.co:1337/announce".into()]
}

const SIZES: [(&str, usize); 4] = [
    ("a.bin", 300_000),
    ("b.bin", 16 * 1024),
    ("c.bin", 0),
    ("d.bin", 1_000_001),
];

fn sources() -> Vec<Source> {
    SIZES.iter().map(|(n, l)| mem(n, *l)).collect()
}

#[test]
fn on_bytes_counts_every_byte_once_and_changes_nothing() {
    let total: u64 = SIZES.iter().map(|(_, l)| *l as u64).sum();
    let plain = build_from("m", sources(), &tr(), 1 << 18, Options::default()).unwrap();
    for threads in [1, 3] {
        let seen = AtomicU64::new(0);
        let count = |n: u64| {
            seen.fetch_add(n, Ordering::Relaxed);
        };
        let opts = Options {
            threads,
            on_bytes: Some(&count),
            ..Default::default()
        };
        let built = build_from("m", sources(), &tr(), 1 << 18, opts).unwrap();
        assert_eq!(seen.load(Ordering::Relaxed), total, "threads={threads}");
        assert_eq!(
            built.torrent, plain.torrent,
            "progress must not change the torrent"
        );
    }
}

#[derive(Default)]
struct Record {
    calls: Mutex<Vec<String>>,
    bytes: AtomicU64,
}

impl WorkProgress for Record {
    fn start(&self, total: u64) {
        self.calls.lock().unwrap().push(format!("start {total}"));
    }
    fn advance(&self, bytes: u64) {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }
    fn finish(&self) {
        self.calls.lock().unwrap().push("finish".into());
    }
}

#[cfg(unix)] // staging links files, which Windows allows only with extra rights
#[test]
fn build_torrent_reports_the_staged_total() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("model");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("config.json"), vec![b'x'; 1234]).unwrap();
    std::fs::write(src.join("sub/model.safetensors"), vec![7u8; 500_000]).unwrap();
    let rec = Record::default();
    let save = dir.path().join("files");
    let (paths, _) =
        pirateface::seed::submit::build_torrent(&src, &save, "model", &tr(), 2, &rec).unwrap();
    assert_eq!(paths.len(), 2);
    assert_eq!(*rec.calls.lock().unwrap(), ["start 501234", "finish"]);
    assert_eq!(rec.bytes.load(Ordering::Relaxed), 501_234);
}

#[test]
fn an_empty_folder_fails_before_a_bar_opens() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("empty");
    std::fs::create_dir_all(&src).unwrap();
    let rec = Record::default();
    let save = dir.path().join("files");
    // Nothing to package fails before hashing starts: no bar is opened, so none is left open.
    assert!(pirateface::seed::submit::build_torrent(&src, &save, "empty", &tr(), 1, &rec).is_err());
    assert!(rec.calls.lock().unwrap().is_empty());
}
