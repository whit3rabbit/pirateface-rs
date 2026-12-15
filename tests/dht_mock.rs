//! The BEP 44 client against mock DHT nodes on 127.0.0.1: publish, read back, republish with the next
//! seq, and stay correct when nodes forge items, send junk, or never answer. Never the real DHT.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod dht_node;

use std::time::{Duration, Instant};

use dht_node::{Behavior, network};
use pirateface::dht::Dht;
use pirateface::keep::record::{self, Entry};
use pirateface::keep::{key, publish};

const REPO: &str = "qwen/qwen3-0.6b";

fn entry(ih: char, at: u64) -> Entry {
    Entry {
        ih: Some(ih.to_string().repeat(40)),
        n: Some("Qwen3-0.6B".into()),
        at: Some(at),
        ..Entry::default()
    }
}

async fn client(router: &dht_node::MockNode) -> Dht {
    let mut dht = Dht::with_bootstrap(vec![router.node.addr]).await.unwrap();
    dht.set_query_timeout(Duration::from_millis(300));
    dht
}

#[tokio::test]
async fn publish_then_resolve_then_republish() {
    let (router, nodes) = network(&[Behavior::Honest; 10]).await;
    let dht = client(&router).await;
    let sk = key::signing_key(REPO);
    let first = entry('a', 100);
    let (seq, stored) = publish::round(&dht, REPO, &sk, &first).await.unwrap();
    assert_eq!((seq, stored), (1, 8), "8 closest nodes take the put");
    assert_eq!(
        nodes
            .iter()
            .map(|n| n.state.lock().unwrap().puts)
            .sum::<usize>(),
        8
    );

    let (seq, value) = publish::fetch(&dht, REPO, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(seq, 1);
    assert_eq!(record::entries(&value, REPO), vec![first.clone()]);

    let second = entry('b', 200);
    let (seq, stored) = publish::round(&dht, REPO, &sk, &second).await.unwrap();
    assert_eq!((seq, stored), (2, 8));
    let (seq, value) = publish::fetch(&dht, REPO, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(seq, 2);
    assert_eq!(record::entries(&value, REPO), vec![second, first]);
    // Another repo's pointer is elsewhere: nothing there.
    assert!(
        publish::fetch(&dht, "a/b", Duration::from_secs(10))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn hostile_and_silent_nodes_are_ignored() {
    use Behavior::*;
    let (router, nodes) = network(&[
        Honest, Forge, Silent, Garbage, Honest, Forge, Honest, Silent,
    ])
    .await;
    let dht = client(&router).await;
    let sk = key::signing_key(REPO);
    // One forger claims the repo's real key (so only the signature check stops it), one another key.
    nodes[1].state.lock().unwrap().forge_k = Some(sk.verifying_key().to_bytes().to_vec());
    let started = Instant::now();
    let (seq, stored) = publish::round(&dht, REPO, &sk, &entry('c', 5))
        .await
        .unwrap();
    // Forged items (seq 999, bad signature) must not raise the seq; only nodes that answered with a
    // token and accepted the put count.
    assert_eq!(seq, 1);
    assert_eq!(
        stored, 5,
        "3 honest + 2 forging nodes store it; silent and junk ones don't"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "silent nodes only cost the query timeout"
    );
    let (seq, value) = publish::fetch(&dht, REPO, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(seq, 1);
    assert_eq!(record::entries(&value, REPO).len(), 1);
    assert!(nodes[3].state.lock().unwrap().puts == 0);
}

#[tokio::test]
async fn no_routers_finds_nothing_quickly() {
    let dht = Dht::with_bootstrap(Vec::new()).await.unwrap();
    let started = Instant::now();
    assert!(
        publish::fetch(&dht, REPO, Duration::from_secs(30))
            .await
            .is_none()
    );
    let sk = key::signing_key(REPO);
    assert_eq!(
        publish::round(&dht, REPO, &sk, &entry('d', 1))
            .await
            .unwrap(),
        (1, 0)
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn lookup_respects_its_deadline() {
    let (router, _nodes) = network(&[Behavior::Silent; 4]).await;
    let mut dht = Dht::with_bootstrap(vec![router.node.addr]).await.unwrap();
    dht.set_query_timeout(Duration::from_secs(30));
    let started = Instant::now();
    assert!(
        publish::fetch(&dht, REPO, Duration::from_millis(500))
            .await
            .is_none()
    );
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// A node that hands out a token but never acknowledges the put costs one query timeout, not the
/// caller's whole put budget.
#[tokio::test]
async fn a_silent_put_costs_one_query_timeout() {
    let behaviors: Vec<Behavior> = (0..10)
        .map(|i| {
            if i % 2 == 0 {
                Behavior::Honest
            } else {
                Behavior::DropPut
            }
        })
        .collect();
    let (router, _nodes) = network(&behaviors).await;
    let dht = client(&router).await;
    let sk = key::signing_key(REPO);
    let pk = sk.verifying_key().to_bytes();
    let found = dht
        .get_mutable(&pk, b"pf-keep/v1", Duration::from_secs(10))
        .await;
    let start = Instant::now();
    let stored = dht
        .put_mutable(
            &sk,
            b"pf-keep/v1",
            b"{}",
            1,
            &found,
            Duration::from_secs(30),
        )
        .await;
    assert!(stored > 0, "the honest nodes still store it");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}
