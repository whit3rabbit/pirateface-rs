//! BEP 5 get_peers against mock DHT nodes on 127.0.0.1: the swarm's peer source now that librqbit's
//! DHT is off. Never the real DHT.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod dht_node;

use std::collections::HashSet;
use std::net::{SocketAddr, SocketAddrV4};
use std::time::Duration;

use dht_node::{Behavior, network};
use pirateface::dht::{Dht, MAX_PEERS};

const INFO_HASH: [u8; 20] = [0x5a; 20];

fn peer(i: u16) -> SocketAddrV4 {
    SocketAddrV4::new([127, 0, 0, 1].into(), 10_000 + i)
}

async fn client(bootstrap: Vec<SocketAddr>) -> Dht {
    let mut dht = Dht::with_bootstrap(bootstrap).await.unwrap();
    dht.set_query_timeout(Duration::from_millis(300));
    dht
}

#[tokio::test]
async fn collects_distinct_peers_past_bad_nodes() {
    let (router, nodes) = network(&[
        Behavior::Honest,
        Behavior::Silent,
        Behavior::Garbage,
        Behavior::Honest,
        Behavior::Honest,
    ])
    .await;
    // Two nodes overlap; one lists an unusable address (port 0), which is never handed to the engine.
    nodes[0].state.lock().unwrap().swarm = vec![peer(1), peer(2)];
    nodes[3].state.lock().unwrap().swarm = vec![
        peer(2),
        peer(3),
        SocketAddrV4::new([127, 0, 0, 1].into(), 0),
    ];
    let dht = client(vec![router.node.addr]).await;

    let found = dht.get_peers(&INFO_HASH, Duration::from_secs(10)).await;
    let want: HashSet<SocketAddr> = [peer(1), peer(2), peer(3)].map(SocketAddr::V4).into();
    assert_eq!(found.iter().copied().collect::<HashSet<_>>(), want);
    assert_eq!(found.len(), 3, "no duplicates: {found:?}");
}

#[tokio::test]
async fn nobody_has_it_is_empty_not_an_error() {
    let (router, _nodes) = network(&[Behavior::Honest; 4]).await;
    let dht = client(vec![router.node.addr]).await;
    assert!(
        dht.get_peers(&INFO_HASH, Duration::from_secs(5))
            .await
            .is_empty()
    );
}

/// librqbit-dht 9.1.0 shut down for good on the first receive error ("host unreachable", or "port
/// unreachable" from a closed port). A dead router must cost one query, not the lookup.
#[tokio::test]
async fn unreachable_router_does_not_stop_the_lookup() {
    let closed = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let dead = closed.local_addr().unwrap();
    drop(closed);
    let (router, nodes) = network(&[Behavior::Honest; 3]).await;
    nodes[1].state.lock().unwrap().swarm = vec![peer(7)];
    let dht = client(vec![dead, router.node.addr]).await;
    let found = dht.get_peers(&INFO_HASH, Duration::from_secs(10)).await;
    assert_eq!(found, vec![SocketAddr::V4(peer(7))]);
}

#[tokio::test]
async fn keeps_at_most_the_peer_cap() {
    // 300 distinct peers, 100 per node: each answer fits one 2 KiB datagram.
    let (router, nodes) = network(&[Behavior::Honest; 3]).await;
    for (n, node) in nodes.iter().enumerate() {
        let base = (n as u16) * 100;
        node.state.lock().unwrap().swarm = (1..=100).map(|i| peer(base + i)).collect();
    }
    let dht = client(vec![router.node.addr]).await;
    let found = dht.get_peers(&INFO_HASH, Duration::from_secs(10)).await;
    assert_eq!(found.len(), MAX_PEERS);
    assert_eq!(found.iter().collect::<HashSet<_>>().len(), MAX_PEERS);
}
