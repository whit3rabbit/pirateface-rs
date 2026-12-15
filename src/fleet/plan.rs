//! The Smart Seeding plan: `GET /api/smart-seed/plan`, parsed into typed records. The endpoint answers
//! which individual files the network needs most inside the pledged budget, and which held files it may
//! evict. Every failure is `Error::Unavailable` with the message the user needs; nothing is deleted on
//! any of them.

use std::time::Duration;

use reqwest::Client;
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::net::read_limited;

const TIMEOUT: Duration = Duration::from_secs(30);
const BODY_LIMIT: usize = 16 << 20;

#[derive(Debug, Clone, PartialEq)]
pub struct PlanFile {
    pub path: String,
    pub file_root: String,
    pub size_bytes: i64,
    pub seeders: i64,
    pub leechers: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanModel {
    pub repo_id: String,
    pub infohash: String,
    pub reason: String,
    pub files: Vec<PlanFile>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub budget_bytes: i64,
    pub allocated_bytes: i64,
    pub models: Vec<PlanModel>,
    pub evict: Vec<String>,
}

fn malformed(why: impl std::fmt::Display) -> Error {
    Error::Unavailable(format!(
        "the Smart Seeding plan's answer is malformed: {why}"
    ))
}

/// Python's `str()` of a JSON value: strings as they are, anything else as its JSON text.
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Python's `str(entry.get(key) or "")`: a missing or falsy value is the empty string.
fn text_or_empty(entry: &Map<String, Value>, key: &str) -> String {
    match entry.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(Value::Array(a)) if a.is_empty() => String::new(),
        Some(Value::Object(o)) if o.is_empty() => String::new(),
        Some(v) => text(v),
    }
}

fn required<'a>(entry: &'a Map<String, Value>, key: &str) -> Result<&'a Value> {
    entry.get(key).ok_or_else(|| malformed(format!("'{key}'")))
}

/// A JSON number truncated toward zero, as Python's `int()` does; bools are not numbers here.
fn int_of(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        }),
        _ => None,
    }
}

/// `_number`: the key must hold a number.
fn number(entry: &Map<String, Value>, key: &str) -> Result<i64> {
    entry
        .get(key)
        .and_then(int_of)
        .ok_or_else(|| malformed(format!("{key} is missing or not a number")))
}

/// `int(entry.get(key) or 0)`: missing or falsy is 0; a string must spell an integer.
fn count(entry: &Map<String, Value>, key: &str) -> Result<i64> {
    match entry.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(0),
        Some(Value::Bool(true)) => Ok(1),
        Some(Value::String(s)) if s.is_empty() => Ok(0),
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| malformed(format!("invalid literal for int(): {s:?}"))),
        Some(v) => int_of(v).ok_or_else(|| malformed(format!("{key} is not a number"))),
    }
}

fn object<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| malformed(format!("{what} is not an object")))
}

fn array<'a>(v: &'a Value, what: &str) -> Result<&'a Vec<Value>> {
    v.as_array()
        .ok_or_else(|| malformed(format!("{what} is not a list")))
}

fn parse_file(v: &Value) -> Result<PlanFile> {
    let entry = object(v, "a file")?;
    let size_bytes = number(entry, "size_bytes")?;
    if size_bytes < 0 {
        return Err(malformed("size_bytes is negative"));
    }
    Ok(PlanFile {
        path: text(required(entry, "path")?),
        file_root: text_or_empty(entry, "file_root"),
        size_bytes,
        seeders: count(entry, "seeders")?,
        leechers: count(entry, "leechers")?,
    })
}

fn parse_model(v: &Value) -> Result<PlanModel> {
    let model = object(v, "a model")?;
    Ok(PlanModel {
        repo_id: text(required(model, "repo_id")?),
        infohash: text(required(model, "infohash")?),
        reason: text_or_empty(model, "reason"),
        files: array(required(model, "files")?, "files")?
            .iter()
            .map(parse_file)
            .collect::<Result<_>>()?,
    })
}

/// The plan in a parsed JSON body, refused with the reason when this client cannot read it.
pub fn parse(body: &Value) -> Result<Plan> {
    let body = body.as_object().ok_or_else(|| {
        Error::Unavailable("the Smart Seeding plan's answer is not an object".into())
    })?;
    let models = array(required(body, "models")?, "models")?
        .iter()
        .map(parse_model)
        .collect::<Result<_>>()?;
    let evict = match body.get("evict") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) if v.as_array().is_some_and(Vec::is_empty) => Vec::new(),
        Some(v) => array(v, "evict")?.iter().map(text).collect(),
    };
    Ok(Plan {
        budget_bytes: number(body, "budget_bytes")?,
        allocated_bytes: number(body, "allocated_bytes")?,
        models,
        evict,
    })
}

/// The URL the plan is asked at: the budget, and the held file roots when there are any.
pub fn url(api: &str, budget_bytes: u64, holding: &[String]) -> Result<url::Url> {
    let mut url = url::Url::parse(&format!("{api}/api/smart-seed/plan"))
        .map_err(|e| Error::Invalid(format!("PF_API: {e}")))?;
    url.query_pairs_mut()
        .append_pair("budget_bytes", &budget_bytes.to_string());
    if !holding.is_empty() {
        url.query_pairs_mut()
            .append_pair("holding", &holding.join(","));
    }
    Ok(url)
}

/// The plan for `budget_bytes`, asking with the held file roots. The site client never follows a
/// redirect, so a 3xx is a refusal like any other non-2xx status.
pub async fn fetch(
    http: &Client,
    api: &str,
    budget_bytes: u64,
    holding: &[String],
) -> Result<Plan> {
    let url = url(api, budget_bytes, holding)?;
    let unreachable = |e: &dyn std::fmt::Display| {
        Error::Unavailable(format!("could not reach the Smart Seeding plan: {e}"))
    };
    let resp = http
        .get(url)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| unreachable(&e))?;
    let code = resp.status().as_u16();
    if code == 404 {
        return Err(Error::Unavailable(
            "the server does not offer a Smart Seeding plan yet: GET /api/smart-seed/plan is not deployed"
                .into(),
        ));
    }
    if code >= 500 {
        return Err(Error::Unavailable(format!(
            "the server answered {code} to the Smart Seeding plan request"
        )));
    }
    if !(200..300).contains(&code) {
        return Err(Error::Unavailable(format!(
            "the server refused the Smart Seeding plan request (HTTP {code})"
        )));
    }
    let body = read_limited(resp, BODY_LIMIT)
        .await
        .map_err(|e| unreachable(&e))?;
    // A body that is not JSON is an outage, not an answer (the Python client reports it the same way).
    let json: Value = serde_json::from_slice(&body).map_err(|e| unreachable(&e))?;
    parse(&json)
}
