//! The Pirate Face work endpoints: lease, renew, release and complete a job. Every call answers with
//! (HTTP status, JSON or None); status 0 means the site could not be reached at all. The key goes only
//! to PF_API, through the site client, which never follows a redirect.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::api::SiteClient;
use crate::net::retryable;

static LEASE_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?i)[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").expect("static regex")
});

pub type Answer = (u16, Option<Value>);

/// A status worth asking again after a pause: no answer, a timeout, rate limiting, a 3xx this client
/// cannot turn into an answer, or a server error.
pub fn transient(status: u16) -> bool {
    status == 0 || reqwest::StatusCode::from_u16(status).is_ok_and(retryable)
}

/// The lease id from a structured 409 answer, when present and well formed.
pub fn held_lease_id(answer: Option<&Value>) -> Option<String> {
    let id = answer?.get("leaseId")?.as_str()?;
    LEASE_ID.is_match(id).then(|| id.to_owned())
}

/// Take one job: 200 with the job, 204 when nothing is queued. `max_bytes` caps the model size
/// (0 = no cap); absent means the server's default cap.
pub async fn lease(
    site: &SiteClient,
    key: &str,
    name: Option<&str>,
    max_bytes: Option<u64>,
) -> Answer {
    let mut body = Map::new();
    if let Some(n) = name.filter(|n| !n.is_empty()) {
        body.insert("name".into(), json!(n));
    }
    if let Some(m) = max_bytes {
        body.insert("maxBytes".into(), json!(m));
    }
    site.post_answer(key, "/api/work/lease", &Value::Object(body), 120)
        .await
}

/// Keep a lease. `progress` is (bytes done, bytes total), which the rescue board draws.
pub async fn renew(
    site: &SiteClient,
    key: &str,
    lease_id: &str,
    progress: Option<(u64, u64)>,
    name: Option<&str>,
) -> Answer {
    let mut body = Map::new();
    body.insert("leaseId".into(), json!(lease_id));
    if let Some(n) = name.filter(|n| !n.is_empty()) {
        body.insert("name".into(), json!(n));
    }
    if let Some((done, total)) = progress {
        body.insert("bytesDone".into(), json!(done));
        body.insert("bytesTotal".into(), json!(total));
    }
    site.post_answer(key, "/api/work/lease", &Value::Object(body), 30)
        .await
}

/// Give a lease back after a failed build, so the lane can lease again at once instead of after it
/// lapses. Best effort: unanswered, the lease lapses on its own.
pub async fn release(site: &SiteClient, key: &str, lease_id: &str) -> Answer {
    let body = json!({"leaseId": lease_id, "release": true});
    site.post_answer(key, "/api/work/lease", &body, 30).await
}

/// Post the .torrent and the per-file sha256 manifest, plus the block proof fields. Also returns the
/// body as sent, for the "unexpected 200 body" line (which shows the site's key order).
pub async fn complete(
    site: &SiteClient,
    key: &str,
    lease_id: &str,
    torrent: &[u8],
    manifest: &Value,
    block_proofs: &Value,
) -> (u16, Option<Value>, Vec<u8>) {
    let mut body = json!({
        "leaseId": lease_id,
        "torrent": data_encoding::BASE64.encode(torrent),
        "manifest": manifest,
    });
    if let (Some(b), Some(p)) = (body.as_object_mut(), block_proofs.as_object()) {
        b.extend(p.clone());
    }
    site.post_answer_body(key, "/api/work/complete", &body, 330)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_and_lease_ids() {
        for s in [0, 302, 408, 425, 429, 500, 503] {
            assert!(transient(s), "{s}");
        }
        for s in [200, 204, 400, 401, 404, 409, 410] {
            assert!(!transient(s), "{s}");
        }
        let id = "6AD1F0C4-0c1e-4f8a-9a56-77f9a1c0b7d2";
        assert_eq!(
            held_lease_id(Some(&json!({"leaseId": id}))).as_deref(),
            Some(id)
        );
        assert!(held_lease_id(Some(&json!({"leaseId": "job"}))).is_none());
        assert!(held_lease_id(Some(&json!("x"))).is_none());
    }
}
