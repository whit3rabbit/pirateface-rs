//! Area C: network latency against loopback mocks. The DHT walk with dead nodes and a BEP 44 put where
//! one storing node never acknowledges. Wall time is the metric; nothing leaves 127.0.0.1.

#![allow(clippy::unwrap_used)]

#[path = "../tests/dht_node/mod.rs"]
mod dht_node;

use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use dht_node::{Behavior, network};
use pirateface::dht::Dht;

const QUERY: Duration = Duration::from_millis(300);

async fn client(router: &dht_node::MockNode) -> Dht {
    let mut dht = Dht::with_bootstrap(vec![router.node.addr]).await.unwrap();
    dht.set_query_timeout(QUERY);
    dht
}

fn dht(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut g = c.benchmark_group("dht");
    g.sample_size(10);

    // Half the nodes never answer: the walk is paced by how many queries it keeps in flight.
    let (router, _nodes) = rt.block_on(network(&[
        Behavior::Silent,
        Behavior::Honest,
        Behavior::Silent,
        Behavior::Honest,
        Behavior::Silent,
        Behavior::Honest,
        Behavior::Silent,
        Behavior::Honest,
        Behavior::Silent,
        Behavior::Honest,
        Behavior::Silent,
        Behavior::Honest,
        Behavior::Silent,
        Behavior::Honest,
        Behavior::Silent,
        Behavior::Honest,
    ]));
    let dht = rt.block_on(client(&router));
    g.bench_function("get_peers_half_silent_16", |b| {
        b.iter(|| rt.block_on(dht.get_peers(&[7u8; 20], Duration::from_secs(10))))
    });

    // Nodes that take the get (and hand out a token) but drop the put. The put timeout here is 5 s,
    // standing in for publish's 60 s.
    // Every other node drops puts, so the 8 closest always include some.
    let behaviors: Vec<Behavior> = (0..10)
        .map(|i| {
            if i % 2 == 0 {
                Behavior::Honest
            } else {
                Behavior::DropPut
            }
        })
        .collect();
    let (router, _nodes) = rt.block_on(network(&behaviors));
    let dht = rt.block_on(client(&router));
    let key = pirateface::keep::key::signing_key("bench/model");
    let pk = key.verifying_key().to_bytes();
    let mut seq = 0i64;
    g.bench_function("put_one_node_drops_put", |b| {
        b.iter(|| {
            seq += 1;
            rt.block_on(async {
                let found = dht
                    .get_mutable(&pk, b"pf-keep/v1", Duration::from_secs(10))
                    .await;
                dht.put_mutable(
                    &key,
                    b"pf-keep/v1",
                    b"{\"v\":1}",
                    seq.max(found.next_seq()),
                    &found,
                    Duration::from_secs(5),
                )
                .await
            })
        })
    });
    g.finish();
}

criterion_group!(benches, dht);
criterion_main!(benches);
