//! The iterative lookup toward a mutable item's target: ask the closest known nodes, learn closer ones
//! from their answers, stop once the closest have all answered (or failed), the query budget is spent,
//! or time is up.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::Duration;

use tokio::time::Instant;

use super::krpc::{self, Answer, Node, Reply};
use super::{Dht, id, item};
use crate::bencode::{self, Value};

/// Queries in flight at once.
const ALPHA: usize = 4;
/// The closest nodes a lookup must hear from before it is done; also how many a put writes to.
pub(super) const K: usize = 8;
/// Candidates kept, closest first; farther ones are dropped.
const MAX_CANDIDATES: usize = 128;
/// Queries one lookup may send, routers included.
const MAX_QUERIES: usize = 256;
/// Addresses remembered so none is asked twice.
const MAX_SEEN: usize = 4096;

/// A mutable item whose signature checked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub seq: i64,
    /// The value: the byte string the item stores.
    pub value: Vec<u8>,
}

/// What a lookup found.
#[derive(Debug, Default)]
pub struct Lookup {
    /// The newest verified item whose value is a non-empty byte string.
    pub item: Option<Item>,
    /// The highest seq any verified item had, whatever its value.
    pub max_seq: Option<i64>,
    /// Nodes that answered with a write token, closest first.
    pub(super) stores: Vec<(Node, Vec<u8>)>,
}

impl Lookup {
    /// The seq a put must use to replace everything seen: one past the newest, or 1.
    pub fn next_seq(&self) -> i64 {
        self.max_seq.map_or(1, |s| s.saturating_add(1))
    }

    /// How many nodes would take a put.
    pub fn writable(&self) -> usize {
        self.stores.len()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    Asked,
    Answered,
    Failed,
}

struct Cand {
    node: Node,
    dist: [u8; 20],
    state: State,
    token: Option<Vec<u8>>,
}

struct Pending {
    addr: SocketAddr,
    sent: Instant,
    router: bool,
}

struct Walk<'a> {
    target: [u8; 20],
    public_key: &'a [u8; 32],
    salt: &'a [u8],
    allow_local: bool,
    cands: Vec<Cand>,
    seen: HashSet<SocketAddr>,
    found: Lookup,
}

impl Walk<'_> {
    /// The closest unasked candidate among the K closest that have not failed.
    fn next(&mut self) -> Option<&mut Cand> {
        self.cands
            .iter_mut()
            .filter(|c| c.state != State::Failed)
            .take(K)
            .find(|c| c.state == State::New)
    }

    fn cand(&mut self, addr: SocketAddr) -> Option<&mut Cand> {
        self.cands.iter_mut().find(|c| c.node.addr == addr)
    }

    fn fail(&mut self, addr: SocketAddr) {
        if let Some(c) = self.cand(addr) {
            c.state = State::Failed;
        }
    }

    fn learn(&mut self, nodes: &[Node]) {
        for n in nodes {
            if !krpc::routable(&n.addr, self.allow_local)
                || self.seen.len() >= MAX_SEEN
                || !self.seen.insert(n.addr)
            {
                continue;
            }
            let dist = id::distance(&n.id, &self.target);
            let at = self.cands.partition_point(|c| c.dist <= dist);
            if at < MAX_CANDIDATES {
                self.cands.insert(
                    at,
                    Cand {
                        node: *n,
                        dist,
                        state: State::New,
                        token: None,
                    },
                );
                self.cands.truncate(MAX_CANDIDATES);
            }
        }
    }

    fn answered(&mut self, from: SocketAddr, router: bool, a: Answer) {
        self.learn(&a.nodes);
        if router {
            return;
        }
        if let Some(c) = self.cand(from) {
            c.state = State::Answered;
            c.token = a.token;
        }
        let (Some(k), Some(seq), Some(sig), Some(v)) = (a.k, a.seq, a.sig, a.v) else {
            return;
        };
        let encoded = bencode::encode(&v);
        if k != *self.public_key || !item::verify(&k, self.salt, seq, &encoded, &sig) {
            return;
        }
        self.found.max_seq = Some(self.found.max_seq.map_or(seq, |m| m.max(seq)));
        if let Value::Bytes(value) = v {
            let newer = self.found.item.as_ref().is_none_or(|i| seq > i.seq);
            if !value.is_empty() && newer {
                self.found.item = Some(Item { seq, value });
            }
        }
    }
}

impl Dht {
    /// Handle one datagram: only the node we asked, answering the query we sent it, counts.
    fn on_packet(
        &self,
        walk: &mut Walk<'_>,
        pending: &mut HashMap<Vec<u8>, Pending>,
        packet: &[u8],
        from: SocketAddr,
    ) {
        let Some((tid, reply)) = krpc::parse(packet) else {
            return;
        };
        if !pending.get(&tid).is_some_and(|p| p.addr == from) {
            return;
        }
        let router = pending.remove(&tid).is_some_and(|p| p.router);
        match reply {
            Reply::Answer(a) => walk.answered(from, router, *a),
            Reply::Error => walk.fail(from),
        }
    }

    /// Look up the mutable item for (public key, salt) within `timeout`. Never fails: no answer is an
    /// empty `Lookup`.
    pub async fn get_mutable(
        &self,
        public_key: &[u8; 32],
        salt: &[u8],
        timeout: Duration,
    ) -> Lookup {
        let deadline = Instant::now() + timeout;
        let mut walk = Walk {
            target: item::target(public_key, salt),
            public_key,
            salt,
            allow_local: self.allow_local,
            cands: Vec::new(),
            seen: self.bootstrap.iter().copied().collect(),
            found: Lookup::default(),
        };
        let mut pending: HashMap<Vec<u8>, Pending> = HashMap::new();
        let mut queries = 0usize;
        for &addr in &self.bootstrap {
            let tid = self.next_tid();
            let args = krpc::args([
                ("id", Value::bytes(self.id)),
                ("target", Value::bytes(walk.target)),
            ]);
            self.send(addr, &krpc::query(&tid, "find_node", args)).await;
            pending.insert(
                tid,
                Pending {
                    addr,
                    sent: Instant::now(),
                    router: true,
                },
            );
            queries += 1;
        }
        let mut buf = vec![0u8; krpc::MAX_PACKET];
        loop {
            while pending.len() < ALPHA && queries < MAX_QUERIES {
                let Some(c) = walk.next() else { break };
                c.state = State::Asked;
                let addr = c.node.addr;
                let tid = self.next_tid();
                let args = krpc::args([
                    ("id", Value::bytes(self.id)),
                    ("target", Value::bytes(walk.target)),
                ]);
                self.send(addr, &krpc::query(&tid, "get", args)).await;
                pending.insert(
                    tid,
                    Pending {
                        addr,
                        sent: Instant::now(),
                        router: false,
                    },
                );
                queries += 1;
            }
            if pending.is_empty() || Instant::now() >= deadline {
                break;
            }
            let wake = pending
                .values()
                .map(|p| p.sent + self.query_timeout)
                .min()
                .map_or(deadline, |t| t.min(deadline));
            if let Some((n, from)) = self.recv(&mut buf, wake).await {
                self.on_packet(&mut walk, &mut pending, &buf[..n], from);
            }
            let now = Instant::now();
            let late: Vec<Vec<u8>> = pending
                .iter()
                .filter(|(_, p)| now >= p.sent + self.query_timeout)
                .map(|(t, _)| t.clone())
                .collect();
            for t in late {
                if let Some(p) = pending.remove(&t) {
                    walk.fail(p.addr);
                }
            }
        }
        walk.found.stores = walk
            .cands
            .into_iter()
            .filter(|c| c.state == State::Answered)
            .filter_map(|c| Some((c.node, c.token?)))
            .collect();
        walk.found
    }
}
