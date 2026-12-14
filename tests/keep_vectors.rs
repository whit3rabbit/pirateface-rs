//! Known answers from the Python client (tests/fixtures/keep_vectors.json, made by keep_vectors.py):
//! the repo id's key, target and signatures, and the stored value's merge, read and magnet.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use pirateface::dht::item;
use pirateface::keep::record::{self, Entry};
use pirateface::keep::{key, pyjson, show};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("fixtures/keep_vectors.json")).unwrap()
}

fn entry(v: &Value) -> Entry {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let n = |k: &str| v.get(k).and_then(Value::as_u64);
    Entry {
        ih: s("ih"),
        ih2: s("ih2"),
        n: s("n"),
        sz: n("sz"),
        f: n("f"),
        at: n("at"),
        note: s("note"),
    }
}

#[test]
fn keys_targets_signatures() {
    let v = vectors();
    for raw in [
        "Qwen/Qwen3-0.6B",
        " https://HuggingFace.co/meta-llama/Llama-3.1-8B/ ",
        "a/b",
    ] {
        let want = &v[raw];
        let repo = key::normalize(raw).unwrap();
        assert_eq!(repo, want["norm"].as_str().unwrap());
        assert_eq!(
            hex::encode(key::repo_seed(&repo)),
            want["seed"].as_str().unwrap()
        );
        let sk = key::signing_key(&repo);
        let pk = sk.verifying_key().to_bytes();
        assert_eq!(hex::encode(pk), want["pk"].as_str().unwrap(), "{raw}");
        assert_eq!(key::target(&pk), want["target"].as_str().unwrap());
        let value = b"7:{\"v\":1}";
        let sig = item::sign(&sk, key::SALT, 7, value);
        assert_eq!(hex::encode(sig), want["sig7"].as_str().unwrap());
        assert!(item::verify(&pk, key::SALT, 7, value, &sig));
        assert!(!item::verify(&pk, key::SALT, 8, value, &sig));
        assert!(!item::verify(&pk, b"pf-keep/v2", 7, value, &sig));
    }
}

#[test]
fn bad_repo_ids() {
    let v = vectors();
    for raw in ["Qwen", "a/b/c", "-a/b", "https://huggingface.co/"] {
        let err = key::normalize(raw).unwrap_err().to_string();
        assert_eq!(err, v[raw].as_str().unwrap());
    }
}

#[test]
fn bep44_vectors() {
    // BEP 44 test vectors 1 and 2 (the same key; vector 2 is salted).
    let v = vectors();
    let pk: [u8; 32] = hex::decode(v["bep44_pk"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(
        hex::encode(item::target(&pk, b"")),
        v["bep44_target"].as_str().unwrap()
    );
    assert_eq!(
        hex::encode(item::target(&pk, b"foobar")),
        v["bep44_target_salt"].as_str().unwrap()
    );
    assert_eq!(
        item::signed_buffer(b"foobar", 1, b"12:Hello World!"),
        b"4:salt6:foobar3:seqi1e1:v12:Hello World!"
    );
    let sig = hex::decode("6834284b6b24c3204eb2fea824d82f88883a3d95e8b4a21b8c0ded553d17d17ddf9a8a7104b1258f30bed3787e6cb896fca78c58f8e03b5f18f14951a87d9a08").unwrap();
    assert!(item::verify(&pk, b"foobar", 1, b"12:Hello World!", &sig));
    let sig1 = hex::decode("305ac8aeb6c9c151fa120f120ea2cfb923564e11552d06a5d856091e5e853cff1260d3f39e4999684aa92eb73ffd136e6f4f3ecbfda0ce53a1608ecd7ae21f01").unwrap();
    assert!(item::verify(&pk, b"", 1, b"12:Hello World!", &sig1));
}

#[test]
fn merge_matches_python() {
    let v = vectors();
    let repo = "qwen/qwen3-0.6b";
    let e1 = entry(&v["e1"]);
    let merged = record::merge(b"", repo, &e1).unwrap();
    assert_eq!(
        String::from_utf8(merged).unwrap(),
        v["merge_empty"].as_str().unwrap()
    );
    let stored = v["stored"].as_str().unwrap().as_bytes();
    let merged = record::merge(stored, repo, &e1).unwrap();
    assert_eq!(
        String::from_utf8(merged).unwrap(),
        v["merge_full"].as_str().unwrap()
    );
    let big = Entry {
        ih: Some("c".repeat(40)),
        n: Some("y".repeat(255)),
        at: Some(1),
        note: Some("z".repeat(80)),
        ..Entry::default()
    };
    let merged = record::merge(b"", repo, &big).unwrap();
    assert_eq!(
        String::from_utf8(merged).unwrap(),
        v["merge_big"].as_str().unwrap()
    );
    let huge = Entry {
        ih: Some("c".repeat(40)),
        n: Some("\u{1}".repeat(255)),
        note: Some("q".repeat(80)),
        ..Entry::default()
    };
    let long_repo = format!("{}/{}", "r".repeat(96), "s".repeat(96));
    let err = record::merge(b"", &long_repo, &huge)
        .unwrap_err()
        .to_string();
    assert_eq!(err, v["merge_too_big"].as_str().unwrap());
}

#[test]
fn entries_and_magnet_match_python() {
    let v = vectors();
    let got = record::entries(v["odd"].as_str().unwrap().as_bytes(), "qwen/qwen3-0.6b");
    let want: Vec<Entry> = v["entries_odd"]
        .as_array()
        .unwrap()
        .iter()
        .map(entry)
        .collect();
    assert_eq!(got, want);
    assert!(record::entries(b"not json", "qwen/qwen3-0.6b").is_empty());
    assert!(record::entries(br#"{"v":2,"repo":"a/b","t":[{"ih":""}]}"#, "a/b").is_empty());
    assert!(record::entries(br#"{"v":1,"repo":"a/c","t":[{"ih":""}]}"#, "a/b").is_empty());
    let e = Entry {
        ih: Some("a".repeat(40)),
        ih2: Some("b".repeat(64)),
        n: Some("Qwen 3/x_y.z~ é&".into()),
        ..Entry::default()
    };
    assert_eq!(record::magnet_of(&e), v["magnet"].as_str().unwrap());
}

#[test]
fn python_json_and_sizes() {
    let v = serde_json::json!({"b": "é\u{7f}\n\"😀", "a": [], "c": {}, "d": [1, null]});
    assert_eq!(
        pyjson::dumps(&v),
        "{\n  \"a\": [],\n  \"b\": \"\\u00e9\\u007f\\n\\\"\\ud83d\\ude00\",\n  \"c\": {},\n  \"d\": [\n    1,\n    null\n  ]\n}"
    );
    assert_eq!(show::mb(1_503_300_328.0), "1.5 GB");
    assert_eq!(show::mb(250_000.0), "0.2 MB");
    assert_eq!(show::mb(512.0), "0.5 kB");
    assert_eq!(show::utc(0), "1970-01-01 00:00 UTC");
    assert_eq!(show::utc(1_765_000_000), "2025-12-06 05:46 UTC");
    assert_eq!(show::utc(951_825_600), "2000-02-29 12:00 UTC");
}
