//! KRPC messages (BEP 5) for the few queries a BEP 44 client sends, and a parser that treats every
//! datagram as hostile: bounded bencode, fixed field sizes, and nothing kept that is not checked.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use crate::bencode::{self, Limits, Value};

/// Largest datagram read; anything longer is truncated by the socket and then fails to parse.
pub const MAX_PACKET: usize = 2048;
/// Nodes taken from one answer: a node that lists more is padding its answer.
const MAX_NODES: usize = 16;
/// Write tokens are a few bytes in every implementation; a long one only bloats our put.
const MAX_TOKEN: usize = 64;
/// A KRPC message is a few levels deep; v is a byte string for BEP 44 values this client reads.
const LIMITS: Limits = Limits {
    max_depth: 8,
    max_items: 512,
};

/// A query: {t, y=q, q, a, ro=1}. BEP 43 "ro" asks nodes not to add this short-lived client to
/// their routing tables.
pub fn query(tid: &[u8], method: &str, args: BTreeMap<Vec<u8>, Value>) -> Vec<u8> {
    bencode::encode(&Value::dict([
        ("t", Value::bytes(tid)),
        ("y", Value::str("q")),
        ("q", Value::str(method)),
        ("a", Value::Dict(args)),
        ("ro", Value::Int(1)),
    ]))
}

/// Arguments for a query: string keys, raw byte values.
pub fn args<const N: usize>(items: [(&str, Value); N]) -> BTreeMap<Vec<u8>, Value> {
    items
        .into_iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v))
        .collect()
}

/// A node from a compact node list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node {
    pub id: [u8; 20],
    pub addr: SocketAddr,
}

/// What a node answered: its id, nodes closer to the target, a write token, and a mutable item when
/// it holds one. The item is unchecked here; `item::verify` decides whether it is real.
#[derive(Debug, Default)]
pub struct Answer {
    pub id: [u8; 20],
    pub nodes: Vec<Node>,
    pub token: Option<Vec<u8>>,
    pub k: Option<[u8; 32]>,
    pub seq: Option<i64>,
    pub sig: Option<Vec<u8>>,
    /// The value as decoded; its canonical encoding is what the signature covers (a byte string,
    /// the only form this client reads, round-trips exactly).
    pub v: Option<Value>,
}

#[derive(Debug)]
pub enum Reply {
    Answer(Box<Answer>),
    Error,
}

/// (transaction id, reply) of a response or error datagram; None for queries, malformed or oversized
/// messages, and answers without a 20-byte id.
pub fn parse(packet: &[u8]) -> Option<(Vec<u8>, Reply)> {
    if packet.len() >= MAX_PACKET {
        return None;
    }
    let msg = bencode::decode(packet, LIMITS).ok()?;
    let tid = msg.get("t")?.as_bytes()?.to_vec();
    if tid.len() > 16 {
        return None;
    }
    match msg.get("y")?.as_bytes()? {
        b"e" => Some((tid, Reply::Error)),
        b"r" => answer(msg.get("r")?).map(|a| (tid, Reply::Answer(Box::new(a)))),
        _ => None,
    }
}

fn answer(r: &Value) -> Option<Answer> {
    let id = <[u8; 20]>::try_from(r.get("id")?.as_bytes()?).ok()?;
    let nodes = match r.get("nodes").and_then(Value::as_bytes) {
        Some(b) if b.len().is_multiple_of(26) => compact_nodes(b),
        _ => Vec::new(),
    };
    let token = r
        .get("token")
        .and_then(Value::as_bytes)
        .filter(|t| !t.is_empty() && t.len() <= MAX_TOKEN)
        .map(<[u8]>::to_vec);
    let k = r
        .get("k")
        .and_then(Value::as_bytes)
        .and_then(|b| <[u8; 32]>::try_from(b).ok());
    let sig = r
        .get("sig")
        .and_then(Value::as_bytes)
        .filter(|s| s.len() == 64)
        .map(<[u8]>::to_vec);
    Some(Answer {
        id,
        nodes,
        token,
        k,
        seq: r.get("seq").and_then(Value::as_int),
        sig,
        v: r.get("v").cloned(),
    })
}

/// 26-byte entries: 20-byte id, IPv4 address, big-endian port.
pub fn compact_nodes(b: &[u8]) -> Vec<Node> {
    b.as_chunks::<26>()
        .0
        .iter()
        .take(MAX_NODES)
        .filter_map(|c| {
            let id = <[u8; 20]>::try_from(&c[..20]).ok()?;
            let ip = Ipv4Addr::new(c[20], c[21], c[22], c[23]);
            let port = u16::from_be_bytes([c[24], c[25]]);
            Some(Node {
                id,
                addr: SocketAddr::V4(SocketAddrV4::new(ip, port)),
            })
        })
        .collect()
}

/// The compact form of nodes (what a mock node in a test answers with).
pub fn encode_nodes(nodes: &[Node]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nodes.len() * 26);
    for n in nodes {
        if let SocketAddr::V4(a) = n.addr {
            out.extend_from_slice(&n.id);
            out.extend_from_slice(&a.ip().octets());
            out.extend_from_slice(&a.port().to_be_bytes());
        }
    }
    out
}

/// True for an address worth sending a query to. A hostile node can list any address; unless the
/// lookup itself started on this machine or LAN (tests), private, loopback and link-local ones are
/// dropped so a lookup can't be turned on the user's own network.
pub fn routable(addr: &SocketAddr, allow_local: bool) -> bool {
    let SocketAddr::V4(a) = addr else {
        return false;
    };
    let ip = a.ip();
    if a.port() == 0 || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        return false;
    }
    allow_local
        || !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.octets()[0] == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_roundtrip() {
        let n = Node {
            id: [7; 20],
            addr: "1.2.3.4:6881".parse().unwrap(),
        };
        assert_eq!(compact_nodes(&encode_nodes(&[n, n])), vec![n, n]);
    }

    #[test]
    fn refuses_hostile() {
        assert!(parse(b"d1:t2:aa1:y1:re").is_none()); // no r
        assert!(parse(b"d1:rd2:id3:abce1:t2:aa1:y1:re").is_none()); // short id
        assert!(parse(&[b'l'; 100]).is_none());
        let deep = format!(
            "d1:rd2:id20:{}1:v{}{}e1:t2:aa1:y1:re",
            "x".repeat(20),
            "l".repeat(20),
            "e".repeat(20)
        );
        assert!(parse(deep.as_bytes()).is_none());
        assert!(!routable(&"10.0.0.1:1".parse().unwrap(), false));
        assert!(!routable(&"8.8.8.8:0".parse().unwrap(), false));
        assert!(routable(&"8.8.8.8:53".parse().unwrap(), false));
        assert!(routable(&"127.0.0.1:53".parse().unwrap(), true));
    }
}
