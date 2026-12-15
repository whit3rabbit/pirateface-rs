//! Bencode with bounded decoding and canonical encoding. Own implementation because the hybrid builder
//! needs byte-exact canonical output and the decoder must expose the raw `info` bytes for hashing.

mod decode;
mod encode;

use std::collections::BTreeMap;

pub use decode::{DecodeError, Limits, decode, info_span};
pub use encode::encode;

/// A bencoded value. Dict keys are raw bytes; `BTreeMap` keeps them in canonical (bytewise) order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Dict(BTreeMap<Vec<u8>, Value>),
}

impl Value {
    pub fn bytes(b: impl Into<Vec<u8>>) -> Self {
        Value::Bytes(b.into())
    }

    pub fn str(s: &str) -> Self {
        Value::Bytes(s.as_bytes().to_vec())
    }

    pub fn dict<const N: usize>(items: [(&str, Value); N]) -> Self {
        Value::Dict(
            items
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(d) => d.get(key.as_bytes()),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        self.as_bytes().and_then(|b| std::str::from_utf8(b).ok())
    }

    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(l) => Some(l),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&BTreeMap<Vec<u8>, Value>> {
        match self {
            Value::Dict(d) => Some(d),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_canonical() {
        let v = Value::dict([
            ("z", Value::Int(-3)),
            ("a", Value::List(vec![Value::str("x"), Value::Int(0)])),
            ("m", Value::bytes(vec![0u8, 255])),
        ]);
        let bytes = encode(&v);
        assert_eq!(decode(&bytes, Limits::default()).unwrap(), v);
        assert_eq!(bytes, b"d1:al1:xi0ee1:m2:\x00\xff1:zi-3ee");
    }

    #[test]
    fn info_span_is_raw_bytes() {
        let data = b"d8:announce3:url4:infod4:name1:x6:lengthi1eee";
        let span = info_span(data, Limits::default()).unwrap().unwrap();
        assert_eq!(&data[span], b"d4:name1:x6:lengthi1ee");
    }

    #[test]
    fn rejects_malformed() {
        for bad in [
            &b"i01e"[..],
            b"i-0e",
            b"ie",
            b"5:abc",
            b"l",
            b"d1:ae",
            b"x",
            b"i1ei2e",
            b"-1:a",
        ] {
            assert!(
                decode(bad, Limits::default()).is_err(),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn depth_limit() {
        let deep = format!("{}{}", "l".repeat(200), "e".repeat(200));
        assert!(decode(deep.as_bytes(), Limits::default()).is_err());
    }

    #[test]
    fn rejects_duplicate_keys_and_container_bombs() {
        let dup_top = b"d4:infod4:name1:ae4:infod4:name1:bee";
        assert!(decode(dup_top, Limits::default()).is_err());
        assert!(info_span(dup_top, Limits::default()).is_err());

        let dup_nested = b"d4:infod4:name1:a4:name1:bee";
        assert!(decode(dup_nested, Limits::default()).is_err());
        assert!(info_span(dup_nested, Limits::default()).is_err());

        // >100k containers in <450 KB is rejected by the container cap.
        let mut bomb = Vec::with_capacity(110_000 * 4);
        bomb.push(b'l');
        for _ in 0..100_005 {
            bomb.extend_from_slice(b"de");
        }
        bomb.push(b'e');
        assert!(decode(&bomb, Limits::default()).is_err());
    }
}
