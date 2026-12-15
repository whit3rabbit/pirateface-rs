//! BEP 44 put: the signed item to the closest nodes that handed out a write token.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use ed25519_dalek::SigningKey;
use tokio::time::Instant;

use super::krpc::{self, Reply};
use super::lookup::K;
use super::{Dht, Lookup, item};
use crate::bencode::{self, Value};

impl Dht {
    /// Store `value` (the raw byte string; bencoded here) under the key's salted target with `seq`, on
    /// up to 8 of the nodes `lookup` found. Returns how many nodes said they stored it.
    pub async fn put_mutable(
        &self,
        key: &SigningKey,
        salt: &[u8],
        value: &[u8],
        seq: i64,
        lookup: &Lookup,
        timeout: Duration,
    ) -> usize {
        let v = Value::bytes(value);
        let encoded = bencode::encode(&v);
        if encoded.len() > item::MAX_VALUE || salt.len() > item::MAX_SALT || seq < 0 {
            return 0;
        }
        let sig = item::sign(key, salt, seq, &encoded);
        let deadline = Instant::now() + timeout;
        let mut pending: HashMap<Vec<u8>, SocketAddr> = HashMap::new();
        for (node, token) in lookup.stores.iter().take(K) {
            let mut args = krpc::args([
                ("id", Value::bytes(self.id)),
                ("k", Value::bytes(key.verifying_key().to_bytes())),
                ("seq", Value::Int(seq)),
                ("sig", Value::bytes(sig)),
                ("token", Value::bytes(token.clone())),
                ("v", v.clone()),
            ]);
            if !salt.is_empty() {
                args.insert(b"salt".to_vec(), Value::bytes(salt));
            }
            let mut tid = self.next_tid();
            while pending.contains_key(&tid) {
                tid = self.next_tid();
            }
            self.send(node.addr, &krpc::query(&tid, "put", args)).await;
            pending.insert(tid, node.addr);
        }
        // Every put went out just now: a node that has not answered within one query timeout is dropped,
        // as the lookup walk drops it, instead of holding the whole publish until `timeout`.
        let deadline = deadline.min(Instant::now() + self.query_timeout);
        let mut stored = 0;
        let mut buf = vec![0u8; krpc::MAX_PACKET];
        while !pending.is_empty() {
            let Some((n, from)) = self.recv(&mut buf, deadline).await else {
                break;
            };
            let Some((tid, reply)) = krpc::parse(&buf[..n]) else {
                continue;
            };
            if pending.get(&tid) == Some(&from) {
                pending.remove(&tid);
                if matches!(reply, Reply::Answer(_)) {
                    stored += 1;
                }
            }
        }
        stored
    }
}
