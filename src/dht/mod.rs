//! A minimal BitTorrent DHT client: BEP 44 mutable items (`pf keep`) and BEP 5 `get_peers` (the
//! swarm's peers). It replaces librqbit's DHT, which has no BEP 44 and, in 9.1.0, shuts down for the
//! whole session on the first UDP receive error outside Windows (an ICMP "host unreachable"), leaving
//! magnets with no peers. This speaks just enough KRPC over its own IPv4 UDP socket: an iterative
//! lookup toward a target (`get`, `get_peers`), and `put` to the closest nodes that handed out a write
//! token. It never announces: other peers find a pf seed through its trackers.
//!
//! Every datagram is untrusted: answers must match a query we sent (transaction id and address), are
//! parsed with tight bencode limits, and an item counts only once its signature, key, salt, seq and
//! size check out. The node table, query count and wait are all bounded.

mod id;
pub mod item;
pub mod krpc;
mod lookup;
mod put;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::time::Instant;

pub use lookup::{Item, Lookup, MAX_PEERS};

use crate::error::{Error, Result};

/// libtorrent's default router, which the Python client's session uses, then the two librqbit (this
/// crate's engine) starts from: one router alone is a single point of failure for a client with no
/// saved routing table.
pub const BOOTSTRAP: [&str; 3] = [
    "dht.libtorrent.org:25401",
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
];
/// How long one node gets to answer before the lookup moves on without it.
const QUERY_TIMEOUT: Duration = Duration::from_secs(3);
/// Hostname lookups for the routers, all together.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Dht {
    socket: UdpSocket,
    id: [u8; 20],
    bootstrap: Vec<SocketAddr>,
    /// Nodes on loopback or private addresses are queried only when the routers themselves are local.
    allow_local: bool,
    query_timeout: Duration,
}

impl Dht {
    /// A client that starts from the public routers. A router that can't be resolved is skipped; with
    /// none resolved it is an error, never a client that silently finds nothing.
    pub async fn new() -> Result<Self> {
        // Resolved at once, so one hanging lookup cannot use up the others' time.
        let mut lookups = tokio::task::JoinSet::new();
        for host in BOOTSTRAP {
            lookups.spawn(tokio::time::timeout(
                RESOLVE_TIMEOUT,
                tokio::net::lookup_host(host),
            ));
        }
        let mut addrs = Vec::new();
        while let Some(done) = lookups.join_next().await {
            if let Ok(Ok(Ok(found))) = done {
                addrs.extend(found.filter(SocketAddr::is_ipv4).take(4));
            }
        }
        // A client with no router would find nothing for as long as it is kept: refuse it, so the
        // caller asks again later (DNS or a VPN may not be up yet).
        if addrs.is_empty() {
            return Err(Error::Unavailable(
                "DHT: no bootstrap router could be resolved (check DNS and the network)".into(),
            ));
        }
        Self::with_bootstrap(addrs).await
    }

    /// A client that starts from these nodes (tests point it at local mock nodes).
    pub async fn with_bootstrap(bootstrap: Vec<SocketAddr>) -> Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .await
            .map_err(|e| Error::Unavailable(format!("DHT: could not open a UDP socket ({e})")))?;
        let allow_local = !bootstrap.is_empty()
            && bootstrap.iter().all(|a| match a {
                SocketAddr::V4(v4) => v4.ip().is_loopback() || v4.ip().is_private(),
                SocketAddr::V6(_) => false,
            });
        Ok(Dht {
            socket,
            id: id::random_bytes(),
            bootstrap,
            allow_local,
            query_timeout: QUERY_TIMEOUT,
        })
    }

    /// Shorter per-node waits (tests with nodes that never answer).
    pub fn set_query_timeout(&mut self, t: Duration) {
        self.query_timeout = t;
    }

    fn next_tid(&self) -> Vec<u8> {
        id::random_bytes::<4>().to_vec()
    }

    /// Send and forget: a node that can't be reached is the same as one that doesn't answer.
    async fn send(&self, to: SocketAddr, packet: &[u8]) {
        if let Err(e) = self.socket.send_to(packet, to).await {
            tracing::debug!("DHT: send to {to} failed: {e}");
        }
    }

    /// The next datagram before `until`, or None when the wait is over. Socket errors (an ICMP
    /// "port unreachable" from a dead node shows up here on some systems) are skipped.
    async fn recv(&self, buf: &mut [u8], until: Instant) -> Option<(usize, SocketAddr)> {
        loop {
            match tokio::time::timeout_at(until, self.socket.recv_from(buf)).await {
                Err(_) => return None,
                Ok(Ok(got)) => return Some(got),
                Ok(Err(e)) => tracing::debug!("DHT: receive failed: {e}"),
            }
        }
    }
}
