//! `pf origin` on real files: collection and the offline index, pinned to what the Python client prints.
//! Unix only: the expected lines spell paths with "/" and errors with POSIX errno text.

#![cfg(unix)]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use pirateface::origin;
use sha2::{Digest, Sha256};

const MIB: usize = 1 << 20;

fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn gz(path: &Path, lines: &[String]) {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(lines.join("\n").as_bytes()).unwrap();
    fs::write(path, enc.finish().unwrap()).unwrap();
}

fn collect(paths: &[PathBuf], all: bool) -> (origin::Collected, Vec<String>) {
    let mut notes = Vec::new();
    let c = origin::collect(paths, all, &mut |m| notes.push(m));
    (c, notes)
}

/// m/big.bin and m/a-b.bin (1.5 MiB, same content), m/sub/b.bin (1 MiB), m/small.json, notes.txt.
fn fixture(dir: &Path) -> (String, String) {
    let a = vec![b'A'; 3 * MIB / 2];
    let b = vec![b'B'; MIB];
    write(&dir.join("m/big.bin"), &a);
    write(&dir.join("m/a-b.bin"), &a);
    write(&dir.join("m/sub/b.bin"), &b);
    write(&dir.join("m/small.json"), b"{}");
    write(&dir.join("notes.txt"), b"notes");
    (sha(&a), sha(&b))
}

#[test]
fn collect_sorts_skips_small_and_keeps_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = fixture(dir.path());
    let m = dir.path().join("m");
    let paths = vec![
        PathBuf::from(format!("{}/", m.display())),
        dir.path().join("notes.txt"),
        dir.path().join("missing"),
    ];
    let (c, notes) = collect(&paths, false);
    let names: Vec<String> = c
        .hashed
        .iter()
        .map(|h| {
            h.path
                .strip_prefix(dir.path())
                .unwrap()
                .display()
                .to_string()
        })
        .collect();
    // str order, as Python sorts: "m/a-b.bin" before "m/big.bin" before "m/sub/...".
    assert_eq!(
        names,
        ["m/a-b.bin", "m/big.bin", "m/sub/b.bin", "notes.txt"]
    );
    assert_eq!(c.hashed[0].sha256, a);
    assert_eq!(c.hashed[2].sha256, b);
    assert_eq!(c.hashed[3].size, 5);
    assert_eq!(c.errors, 1);
    assert_eq!(
        notes,
        [
            format!(
                "error: {} is not a file or directory",
                dir.path().join("missing").display()
            ),
            "skipped 1 file(s) under 1 MiB (--all to include)".to_string(),
        ]
    );
    assert_eq!(c.digests().len(), 3);

    let (all, notes) = collect(&[m], true);
    assert_eq!(all.hashed.len(), 4);
    assert!(notes.is_empty());
}

#[test]
fn index_rows_warnings_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let a = "ab".repeat(32);
    let b = "cd".repeat(32);
    let idx = dir.path().join("idx.jsonl.gz");
    gz(
        &idx,
        &[
            format!(r#"{{"sha256":"{a}","source":"hf","repo_or_tag":"o/m"}}"#),
            "not json".into(),
            "[1,2]".into(),
            String::new(),
            format!(
                r#"{{"sha256":"{}","source":"ollama","repo_or_tag":"m:8b"}}"#,
                b.to_uppercase()
            ),
            r#"{"sha256":"short","source":"hf","repo_or_tag":"x/y"}"#.into(),
            format!(
                r#"{{"sha256":"{}","source":"lab","repo_or_tag":"z"}}"#,
                "ef".repeat(32)
            ),
        ],
    );
    let wanted: HashSet<String> = [a.clone(), b.clone()].into();
    let mut notes = Vec::new();
    let rows = origin::load_index(&idx, &wanted, &mut |m| notes.push(m)).unwrap();
    assert_eq!(rows.len(), 2, "unwanted digests are not kept");
    assert_eq!(origin::origin_label(&rows[&a]), "HF o/m");
    assert_eq!(origin::origin_label(&rows[&b]), "Ollama m:8b");
    assert_eq!(notes.len(), 1);
    assert!(notes[0].starts_with(&format!("warning: {} line 2: ", idx.display())));

    let empty = dir.path().join("empty.gz");
    fs::write(&empty, b"").unwrap();
    assert!(
        origin::load_index(&empty, &wanted, &mut |_| {})
            .unwrap()
            .is_empty()
    );

    let plain = dir.path().join("plain.txt");
    fs::write(&plain, b"notes").unwrap();
    let e = origin::load_index(&plain, &wanted, &mut |_| {}).unwrap_err();
    assert_eq!(e.to_string(), "Not a gzipped file (b'no')");

    let missing = dir.path().join("nope.gz");
    let e = origin::load_index(&missing, &wanted, &mut |_| {}).unwrap_err();
    assert!(e.to_string().starts_with("[Errno 2] "), "{e}");
    assert!(
        e.to_string()
            .ends_with(&format!(": '{}'", missing.display()))
    );
}

#[test]
fn over_long_index_lines_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let digest = "ab".repeat(32);
    let row = format!(r#"{{"sha256":"{digest}","source":"hf","repo_or_tag":"o/m"}}"#);
    let idx = dir.path().join("idx.gz");
    gz(&idx, &["x".repeat(5 * MIB), row]);
    let wanted: HashSet<String> = [digest.clone()].into();
    let mut notes = Vec::new();
    let rows = origin::load_index(&idx, &wanted, &mut |m| notes.push(m)).unwrap();
    assert_eq!(rows.len(), 1, "the line after the long one still reads");
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].contains("line 1: longer than 4 MiB"),
        "{}",
        notes[0]
    );
}
