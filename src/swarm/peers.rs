//! Peers from pf's own DHT client (`crate::dht`) for each torrent the engine adds. librqbit's DHT is
//! off: in 9.1.0 it shuts down on the first UDP receive error outside Windows, and its add-peers call
//! is private, so the peers go in as the torrent's initial peers, next to its trackers.

use std::net::SocketAddr;
use std::time::Duration;

use super::Swarm;
use crate::dht::Dht;

/// How long one torrent's peer lookup may take before the torrent starts with what was found. Most
/// lookups settle in a few seconds; the trackers cover the rest.
const PEER_LOOKUP: Duration = Duration::from_secs(10);

impl Swarm {
    /// DHT peers of a v1 info hash (40 hex), or None when the DHT is off (`PF_NO_DHT`,
    /// `PF_NO_INCOMING`), unavailable, or found nobody.
    pub(crate) async fn dht_peers(&self, v1: &str) -> Option<Vec<SocketAddr>> {
        if !self.config.swarm_dht() {
            return None;
        }
        let hash: [u8; 20] = hex::decode(v1).ok()?.try_into().ok()?;
        // One lookup at a time: a lookup reads every reply off the client's single socket.
        let mut dht = self.dht.lock().await;
        if dht.is_none() {
            match Dht::new().await {
                Ok(d) => *dht = Some(d),
                Err(e) => {
                    tracing::warn!("{e}; the swarm uses trackers only");
                    return None;
                }
            }
        }
        let peers = dht.as_ref()?.get_peers(&hash, PEER_LOOKUP).await;
        tracing::debug!("DHT: {} peers for {v1}", peers.len());
        (!peers.is_empty()).then_some(peers)
    }
}
