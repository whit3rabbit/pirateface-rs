//! In-process mock DHT nodes on 127.0.0.1 for the DHT client tests. Honest nodes answer find_node,
//! get_peers, get and put as BEP 5/44 say (checking tokens, signatures and seq); the others misbehave on purpose.

#![allow(dead_code, clippy::unwrap_used)]

use std::net::{SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};

use pirateface::bencode::{self, Limits, Value};
use pirateface::dht::item;
use pirateface::dht::krpc::{Node, encode_nodes, encode_peer};
use tokio::net::UdpSocket;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Behavior {
    Honest,
    /// Never answers.
    Silent,
    /// Answers get with a high-seq item whose signature is wrong.
    Forge,
    /// Answers with junk, then with a well-formed answer under the wrong transaction id.
    Garbage,
    /// Answers every query but never acknowledges a put (a node that went away mid-publish).
    DropPut,
}

#[derive(Default)]
pub struct Stored {
    pub k: Vec<u8>,
    pub seq: i64,
    pub sig: Vec<u8>,
    pub v: Option<Value>,
}

pub struct State {
    pub peers: Vec<Node>,
    pub stored: Option<Stored>,
    pub puts: usize,
    pub queries: usize,
    /// The key a forging node claims (the real one makes it a bad-signature forgery).
    pub forge_k: Option<Vec<u8>>,
    /// Peers this node hands out for get_peers (any info hash).
    pub swarm: Vec<SocketAddrV4>,
}

pub struct MockNode {
    pub node: Node,
    pub state: Arc<Mutex<State>>,
}

fn token(id: &[u8; 20]) -> Vec<u8> {
    let mut t = b"tk".to_vec();
    t.extend_from_slice(&id[..4]);
    t
}

fn reply(tid: &[u8], r: Value) -> Vec<u8> {
    bencode::encode(&Value::dict([
        ("t", Value::bytes(tid)),
        ("y", Value::str("r")),
        ("r", r),
    ]))
}

fn error(tid: &[u8], code: i64, msg: &str) -> Vec<u8> {
    bencode::encode(&Value::dict([
        ("t", Value::bytes(tid)),
        ("y", Value::str("e")),
        ("e", Value::List(vec![Value::Int(code), Value::str(msg)])),
    ]))
}

fn answer(id: [u8; 20], behavior: Behavior, state: &Mutex<State>, msg: &Value) -> Option<Vec<u8>> {
    let tid = msg.get("t")?.as_bytes()?;
    let q = msg.get("q")?.as_str()?;
    let a = msg.get("a")?;
    let mut st = state.lock().unwrap();
    st.queries += 1;
    let mut r = std::collections::BTreeMap::new();
    r.insert(b"id".to_vec(), Value::bytes(id));
    match q {
        "find_node" | "get" => {
            r.insert(b"nodes".to_vec(), Value::bytes(encode_nodes(&st.peers)));
            if q == "get" {
                r.insert(b"token".to_vec(), Value::bytes(token(&id)));
                if behavior == Behavior::Forge {
                    r.insert(
                        b"k".to_vec(),
                        Value::bytes(st.forge_k.clone().unwrap_or(vec![1u8; 32])),
                    );
                    r.insert(b"seq".to_vec(), Value::Int(999));
                    r.insert(b"sig".to_vec(), Value::bytes(vec![0u8; 64]));
                    r.insert(b"v".to_vec(), Value::str("{\"v\":1}"));
                } else if let Some(s) = &st.stored {
                    let target = item::target(&s.k.clone().try_into().unwrap(), b"pf-keep/v1");
                    if a.get("target")?.as_bytes()? == target {
                        r.insert(b"k".to_vec(), Value::bytes(s.k.clone()));
                        r.insert(b"seq".to_vec(), Value::Int(s.seq));
                        r.insert(b"sig".to_vec(), Value::bytes(s.sig.clone()));
                        r.insert(b"v".to_vec(), s.v.clone()?);
                    }
                }
            }
        }
        "get_peers" => {
            a.get("info_hash")?.as_bytes()?;
            r.insert(b"nodes".to_vec(), Value::bytes(encode_nodes(&st.peers)));
            r.insert(b"token".to_vec(), Value::bytes(token(&id)));
            if !st.swarm.is_empty() {
                let values = st.swarm.iter().map(|p| Value::bytes(encode_peer(p)));
                r.insert(b"values".to_vec(), Value::List(values.collect()));
            }
        }
        "put" => {
            if behavior == Behavior::DropPut {
                return None;
            }
            if a.get("token")?.as_bytes()? != token(&id) {
                return Some(error(tid, 203, "bad token"));
            }
            let k: [u8; 32] = a.get("k")?.as_bytes()?.try_into().ok()?;
            let seq = a.get("seq")?.as_int()?;
            let sig = a.get("sig")?.as_bytes()?;
            let v = a.get("v")?.clone();
            let salt = a.get("salt").and_then(Value::as_bytes).unwrap_or_default();
            if !item::verify(&k, salt, seq, &bencode::encode(&v), sig) {
                return Some(error(tid, 206, "invalid signature"));
            }
            if st.stored.as_ref().is_some_and(|s| s.seq >= seq) {
                return Some(error(tid, 302, "sequence number less than current"));
            }
            st.stored = Some(Stored {
                k: k.to_vec(),
                seq,
                sig: sig.to_vec(),
                v: Some(v),
            });
            st.puts += 1;
        }
        _ => return Some(error(tid, 204, "method unknown")),
    }
    Some(reply(tid, Value::Dict(r)))
}

impl MockNode {
    pub async fn start(id: [u8; 20], behavior: Behavior) -> MockNode {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = socket.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            peers: Vec::new(),
            stored: None,
            puts: 0,
            queries: 0,
            forge_k: None,
            swarm: Vec::new(),
        }));
        let shared = state.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            while let Ok((n, from)) = socket.recv_from(&mut buf).await {
                let limits = Limits {
                    max_depth: 16,
                    max_items: 4096,
                };
                let Ok(msg) = bencode::decode(&buf[..n], limits) else {
                    continue;
                };
                if behavior == Behavior::Silent {
                    shared.lock().unwrap().queries += 1;
                    continue;
                }
                let Some(out) = answer(id, behavior, &shared, &msg) else {
                    continue;
                };
                if behavior == Behavior::Garbage {
                    let _ = socket.send_to(b"d1:t", from).await;
                    let tid = msg.get("t").and_then(Value::as_bytes).unwrap_or_default();
                    let mut wrong = tid.to_vec();
                    wrong.push(b'x');
                    let r = Value::dict([("id", Value::bytes(id)), ("token", Value::str("zz"))]);
                    let _ = socket.send_to(&reply(&wrong, r), from).await;
                    continue;
                }
                let _ = socket.send_to(&out, from).await;
            }
        });
        MockNode {
            node: Node { id, addr },
            state,
        }
    }
}

/// A router plus nodes with these behaviors; every node knows every other.
pub async fn network(behaviors: &[Behavior]) -> (MockNode, Vec<MockNode>) {
    let router = MockNode::start([0xee; 20], Behavior::Honest).await;
    let mut nodes = Vec::new();
    for (i, b) in behaviors.iter().enumerate() {
        let mut id = [0u8; 20];
        id[0] = (i as u8) * 16;
        id[19] = i as u8;
        nodes.push(MockNode::start(id, *b).await);
    }
    let all: Vec<Node> = nodes.iter().map(|n| n.node).collect();
    router.state.lock().unwrap().peers = all.clone();
    for n in &nodes {
        n.state.lock().unwrap().peers = all.clone();
    }
    (router, nodes)
}
