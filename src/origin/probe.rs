//! A top-level object's "sha256" string, read without building the rest of the row. It goes through the
//! same serde_json calls as `Json` (`deserialize_any`, keys as strings), so exactly the lines `Json`
//! refuses are refused, with the same error text; only the values are thrown away.

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use super::Json;

/// `Some` only for an object whose last "sha256" key holds a string (as `Json::get` then `as_str`).
pub(super) struct Sha256Probe(pub Option<String>);

impl<'de> Deserialize<'de> for Sha256Probe {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ProbeVisitor)
    }
}

/// Any JSON value, parsed and dropped.
struct Discard;

impl<'de> Deserialize<'de> for Discard {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(DiscardVisitor).map(|()| Discard)
    }
}

struct DiscardVisitor;

impl<'de> Visitor<'de> for DiscardVisitor {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_none<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<Discard>()?.is_some() {}
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while map.next_entry::<Discard, Discard>()?.is_some() {}
        Ok(())
    }
}

/// A key, compared with "sha256" without allocating: the same `deserialize_string` a `String` key uses.
struct IsSha256(bool);

impl<'de> Deserialize<'de> for IsSha256 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_string(KeyVisitor)
    }
}

struct KeyVisitor;

impl<'de> Visitor<'de> for KeyVisitor {
    type Value = IsSha256;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a string")
    }
    fn visit_str<E>(self, v: &str) -> Result<IsSha256, E> {
        Ok(IsSha256(v == "sha256"))
    }
}

struct ProbeVisitor;

impl<'de> Visitor<'de> for ProbeVisitor {
    type Value = Sha256Probe;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_unit<E>(self) -> Result<Sha256Probe, E> {
        Ok(Sha256Probe(None))
    }
    fn visit_none<E>(self) -> Result<Sha256Probe, E> {
        Ok(Sha256Probe(None))
    }
    fn visit_bool<E>(self, _: bool) -> Result<Sha256Probe, E> {
        Ok(Sha256Probe(None))
    }
    fn visit_i64<E>(self, _: i64) -> Result<Sha256Probe, E> {
        Ok(Sha256Probe(None))
    }
    fn visit_u64<E>(self, _: u64) -> Result<Sha256Probe, E> {
        Ok(Sha256Probe(None))
    }
    fn visit_f64<E>(self, _: f64) -> Result<Sha256Probe, E> {
        Ok(Sha256Probe(None))
    }
    fn visit_str<E>(self, _: &str) -> Result<Sha256Probe, E> {
        Ok(Sha256Probe(None))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Sha256Probe, A::Error> {
        DiscardVisitor.visit_seq(seq).map(|()| Sha256Probe(None))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Sha256Probe, A::Error> {
        let mut sha = None;
        while let Some(IsSha256(is_sha)) = map.next_key::<IsSha256>()? {
            if is_sha {
                // A repeated key: the last value wins, as in `Json`.
                sha = map.next_value::<Json>()?.as_str().map(str::to_owned);
            } else {
                map.next_value::<Discard>()?;
            }
        }
        Ok(Sha256Probe(sha))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same verdict and error text as `Json`, and the same sha256, over awkward lines.
    #[test]
    fn agrees_with_json() {
        let lines = [
            r#"{"sha256":"ab","x":[1,{"y":null}]}"#,
            r#"{"sha256":"ab","sha256":"cd"}"#,
            r#"{"sha256":"ab","sha256":5}"#,
            r#"{"sha256":5,"sha256":"ef"}"#,
            r#"["sha256","ab"]"#,
            r#""sha256""#,
            r#"{"a":1e999}"#,
            r#"{"a":"\ud800"}"#,
            r#"{"a":"\u00zz"}"#,
            r#"{"sha256":"ab"}"#,
            r#"{"a":1,}"#,
            r#"{"a":18446744073709551616}"#,
            r#"{"a":-0.0,"b":true,"c":false}"#,
            r#"{"a":1} trailing"#,
            "{\"a\":\"\x01\"}",
            &format!("{}1{}", "[".repeat(200), "]".repeat(200)),
            "",
        ];
        for line in lines {
            let json = serde_json::from_str::<Json>(line);
            let probe = serde_json::from_str::<Sha256Probe>(line);
            match (json, probe) {
                (Ok(j), Ok(p)) => {
                    assert_eq!(
                        j.get("sha256").and_then(Json::as_str),
                        p.0.as_deref(),
                        "{line}"
                    )
                }
                (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string(), "{line}"),
                (j, p) => panic!("{line}: json {j:?}, probe ok {}", p.is_ok()),
            }
        }
    }
}
