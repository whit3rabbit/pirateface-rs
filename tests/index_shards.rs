//! The cached index: what a shard may say, and which build wins. Ported from the Python client's tests.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::collections::BTreeSet;
use std::path::Path;

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use pirateface::index::shards::{
    dates, infohash_from, infohash_of, lookup, magnet_for, parse, summary, web_seed_from,
};
use pirateface::torrent::magnet::query_pairs;

const HASH: &str = "fd55f4db710a8b485d1cbc9fdf251e3e66291c23";
const HASH2: &str = "0123456789abcdef0123456789abcdef01234567";
const HASH3: &str = "89abcdef0123456789abcdef0123456789abcdef";

fn hosts() -> BTreeSet<String> {
    BTreeSet::from(["pirateface.co".to_owned(), "mirror.test".to_owned()])
}

fn q(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn line_with(repo: &str, hash: &str, host: &str, extra: &str, commit: Option<&str>) -> String {
    let ws = format!("{host}/api/ws/{repo}") + &commit.map(|c| format!("/{c}")).unwrap_or_default();
    format!("magnet:?xt=urn:btih:{hash}&ws={}{extra}", q(&ws))
}

fn line(repo: &str) -> String {
    line_with(repo, HASH, "https://pirateface.co", "", None)
}

fn pairs(magnet: &str) -> Vec<(String, String)> {
    query_pairs(magnet.split_once('?').unwrap().1)
}

fn seed(magnet: &str) -> Option<(String, Option<String>, String)> {
    web_seed_from(&pairs(magnet), &hosts())
}

#[test]
fn web_seed_is_validated_not_trusted() {
    assert_eq!(seed(&line("acme/model")).unwrap().0, "acme/model");
    let two = format!(
        "{}&ws={}",
        line("acme/model"),
        q("https://elsewhere.test/api/ws/acme/model")
    );
    assert!(seed(&two).is_none(), "a second ws= is an unchecked server");
    assert!(
        seed(&line_with(
            "acme/model",
            HASH,
            "https://elsewhere.test",
            "",
            None
        ))
        .is_none()
    );
    assert!(
        seed(&line_with(
            "acme/model",
            HASH,
            "ftp://pirateface.co",
            "",
            None
        ))
        .is_none()
    );
    assert!(seed(&line("../model")).is_none());
    assert!(
        seed(&format!(
            "magnet:?xt=urn:btih:{HASH}&ws={}",
            q("https://pirateface.co/api/ws/acme")
        ))
        .is_none()
    );
    assert!(
        seed(&format!(
            "magnet:?xt=urn:btih:{HASH}&ws={}",
            q("https://pirateface.co/api/x/acme/model")
        ))
        .is_none()
    );
    assert!(
        seed(&line_with(
            "acme/model",
            HASH,
            "https://mirror.test",
            "",
            None
        ))
        .is_some()
    );
}

#[test]
fn commit_kept_only_when_full() {
    let full = "c83096543dbc1f5d1a9f0e6b2b8f0f1c2d3e4f5a";
    let l = |c| line_with("acme/model", HASH, "https://pirateface.co", "", Some(c));
    assert_eq!(seed(&l(full)).unwrap().1.as_deref(), Some(full));
    assert_eq!(seed(&l("c830965")).unwrap().1, None);
}

fn rebuilt(magnet: &str) -> String {
    let p = pairs(magnet);
    let (_, _, ws) = web_seed_from(&p, &hosts()).unwrap();
    magnet_for(&infohash_from(&p).unwrap(), &p, &ws)
}

#[test]
fn magnet_is_rebuilt_from_validated_parts() {
    let evil = line_with(
        "acme/model",
        HASH,
        "https://pirateface.co",
        &format!("&tr={}", q("udp://evil.test:1337")),
        None,
    );
    let built = rebuilt(&evil);
    assert!(!built.contains("evil.test"));
    assert!(built.contains("tr=udp%3A%2F%2Ftracker.pirateface.co%3A6969%2Fannounce"));
    assert_eq!(built.matches("tr=").count(), 2);
    assert!(built.starts_with(&format!("magnet:?xt=urn:btih:{HASH}&")));
    let v2 = format!("1220{}", "ab".repeat(32));
    let good = rebuilt(&line_with(
        "acme/model",
        HASH,
        "https://pirateface.co",
        &format!("&xt=urn:btmh:{v2}"),
        None,
    ));
    assert!(good.contains(&format!("xt=urn:btmh:{v2}")));
    let bad = rebuilt(&line_with(
        "acme/model",
        HASH,
        "https://pirateface.co",
        "&xt=urn:btmh:12ab",
        None,
    ));
    assert!(!bad.contains("btmh"));
}

#[test]
fn infohash_forms() {
    assert_eq!(
        infohash_of(&format!("magnet:?xt=urn:btih:{}", HASH.to_uppercase())).as_deref(),
        Some(HASH)
    );
    let b32 = data_encoding::BASE32.encode(&hex::decode(HASH).unwrap());
    assert_eq!(
        infohash_of(&format!("magnet:?xt=urn:btih:{b32}")).as_deref(),
        Some(HASH)
    );
    assert!(infohash_of(&format!("magnet:?xt=urn:btih:{}", "z".repeat(40))).is_none());
    assert!(infohash_of(&format!("magnet:?xt=urn:btmh:1220{}", "ab".repeat(32))).is_none());
    assert!(infohash_of("magnet:?xt=urn:btih:[bad").is_none());
    assert!(infohash_of("").is_none());
}

fn write(dir: &Path, name: &str, lines: &[&str]) {
    std::fs::write(dir.join(name), lines.join("\n") + "\n").unwrap();
}

#[test]
fn build_order_and_removals() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let p = |d: &Path| parse(d, &hosts());
    assert!(dates(d).is_empty());
    assert!(p(d).build.is_none());

    write(
        d,
        "2026-12-01.txt",
        &[&line_with("a/one", HASH, "https://pirateface.co", "", None)],
    );
    write(
        d,
        "2026-12-02.txt",
        &[&line_with(
            "a/one",
            HASH2,
            "https://pirateface.co",
            "",
            None,
        )],
    );
    assert_eq!(
        p(d).resolve("a/one").unwrap().infohash,
        HASH2,
        "a later build wins"
    );

    write(d, "removed-2026-12-03.txt", &[HASH2]);
    assert_eq!(
        dates(d),
        ["2026-12-01", "2026-12-02", "2026-12-03"],
        "removals-only builds count"
    );
    assert!(
        p(d).resolve("a/one").is_none(),
        "a removal retires the model"
    );

    write(
        d,
        "2026-12-04.txt",
        &[&line_with("a/one", HASH, "https://pirateface.co", "", None)],
    );
    assert_eq!(
        p(d).resolve("a/one").unwrap().infohash,
        HASH,
        "a re-add after a removal survives"
    );
    assert_eq!(p(d).build.as_deref(), Some("2026-12-04"));
}

#[test]
fn unreadable_or_malformed_removals_answer_nothing() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(d, "2026-12-01.txt", &[&line("a/one")]);
    assert!(!parse(d, &hosts()).broken);
    assert_eq!(parse(d, &hosts()).entries.len(), 1);
    std::fs::create_dir(d.join("removed-2026-12-02.txt")).unwrap();
    let r = parse(d, &hosts());
    assert!(r.broken && r.entries.is_empty());
    std::fs::remove_dir(d.join("removed-2026-12-02.txt")).unwrap();
    write(d, "removed-2026-12-02.txt", &[&format!("9{HASH}")]);
    let r = parse(d, &hosts());
    assert!(
        r.broken && r.entries.is_empty(),
        "one stray character makes it untrusted"
    );
}

#[test]
fn lines_without_web_seed_are_skipped_and_blank_shards_are_empty() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(
        d,
        "2026-12-01.txt",
        &[&format!("magnet:?xt=urn:btih:{HASH}"), &line("a/two")],
    );
    let r = parse(d, &hosts());
    assert!(r.resolve("a/one").is_none() && r.resolve("a/two").is_some());
    write(d, "2026-12-01.txt", &[""]);
    let r = parse(d, &hosts());
    assert!(r.entries.is_empty() && !r.broken);
}

/// `summary` and `lookup` exist to hold less than `parse`; they must never answer differently.
#[test]
fn summary_and_lookup_agree_with_parse() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let on = |repo: &str, hash: &str| line_with(repo, hash, "https://pirateface.co", "", None);
    let agree = |d: &Path| {
        let full = parse(d, &hosts());
        let s = summary(d, &hosts());
        assert_eq!(
            (s.models, s.broken, &s.build),
            (full.entries.len(), full.broken, &full.build)
        );
        for repo in ["a/one", "a/two", "a/three", "a/none"] {
            let one = lookup(d, &hosts(), repo);
            assert_eq!(one.resolve(repo), full.resolve(repo), "{repo}");
            assert!(one.entries.len() <= 1, "only the repo asked for is kept");
            assert_eq!((one.broken, &one.build), (full.broken, &full.build));
        }
        full
    };
    assert_eq!(agree(d).entries.len(), 0);
    // a/one twice in one shard (the last line wins), a/two removed by the same build.
    write(
        d,
        "2026-12-01.txt",
        &[&on("a/one", HASH), &on("a/two", HASH2), &on("a/one", HASH3)],
    );
    write(d, "removed-2026-12-01.txt", &[&HASH2.to_uppercase()]);
    let full = agree(d);
    assert_eq!(full.entries.len(), 1);
    assert_eq!(full.resolve("a/one").unwrap().infohash, HASH3);
    // A later build re-adds a/two, moves a/one and drops its old hash; a/three shares a hash.
    write(
        d,
        "2026-12-02.txt",
        &[
            &on("a/two", HASH2),
            &on("a/one", HASH),
            &on("a/three", HASH),
        ],
    );
    write(d, "removed-2026-12-02.txt", &[HASH3]);
    assert_eq!(agree(d).entries.len(), 3);
    write(d, "removed-2026-12-03.txt", &[HASH]);
    assert_eq!(
        agree(d).entries.len(),
        1,
        "a removal takes every repo on that hash"
    );
    write(d, "removed-2026-12-04.txt", &["not a hash"]);
    assert!(agree(d).broken);
}

/// `lookup` skips lines whose web seed cannot name the repo before parsing them; it must still find
/// every repo `parse` finds, however the shard escapes it.
#[test]
fn lookup_prefilter_misses_nothing_parse_finds() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let ws = "https%3A%2F%2Fpirateface.co%2Fapi%2Fws%2F";
    write(
        d,
        "2026-12-01.txt",
        &[
            // Letters escaped in the query, and in the key.
            &format!("magnet:?xt=urn:btih:{HASH}&ws={ws}acme%2F%6Dodel"),
            &format!("magnet:?xt=urn:btih:{HASH2}&%77s={ws}acme%2Fother"),
            // A tab the URL parser drops from the path.
            &format!("magnet:?xt=urn:btih:{HASH3}&ws={ws}org%2Fta%09bbed"),
            // Two web seeds: never trusted, whatever the prefilter says.
            &format!("magnet:?xt=urn:btih:{HASH}&ws={ws}dup%2Fname&ws={ws}dup%2Fname"),
            &line("plain/repo"),
        ],
    );
    write(d, "removed-2026-12-01.txt", &[]);
    let all = parse(d, &hosts());
    let mut names: Vec<&String> = all.entries.keys().collect();
    names.sort();
    assert_eq!(
        names,
        ["acme/model", "acme/other", "org/tabbed", "plain/repo"],
        "the fixture covers what it means to"
    );
    for (repo, entry) in &all.entries {
        let one = lookup(d, &hosts(), repo);
        assert_eq!(one.entries.get(repo), Some(entry), "{repo}");
        assert_eq!(one.entries.len(), 1);
    }
    assert!(lookup(d, &hosts(), "dup/name").entries.is_empty());
}
