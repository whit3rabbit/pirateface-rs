use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use super::Value;

/// Upper bound on containers (`l` and `d`) per decode: each empty `BTreeMap` leaf node allocates ~640 B,
/// so 100k containers caps peak heap from a 4 MiB `.torrent` at ~64 MiB instead of >600 MiB.
const MAX_CONTAINERS: usize = 100_000;

/// Bounds on untrusted input: nesting depth and total items (strings, ints, containers).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_depth: usize,
    pub max_items: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_depth: 64,
            max_items: 4_000_000,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("bencode: {msg} at byte {pos}")]
pub struct DecodeError {
    pub msg: &'static str,
    pub pos: usize,
}

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    limits: Limits,
    items: usize,
    containers: usize,
}

impl<'a> Decoder<'a> {
    fn err<T>(&self, msg: &'static str) -> Result<T, DecodeError> {
        Err(DecodeError { msg, pos: self.pos })
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn count(&mut self) -> Result<(), DecodeError> {
        self.items += 1;
        if self.items > self.limits.max_items {
            self.err("too many items")
        } else {
            Ok(())
        }
    }

    fn count_container(&mut self) -> Result<(), DecodeError> {
        self.containers += 1;
        if self.containers > self.limits.max_items.min(MAX_CONTAINERS) {
            self.err("too many containers")
        } else {
            Ok(())
        }
    }

    fn digits_until(&mut self, end: u8) -> Result<&'a [u8], DecodeError> {
        let start = self.pos;
        let rel = self.data[start..].iter().position(|&b| b == end);
        let Some(rel) = rel.filter(|&r| r <= 20) else {
            return self.err("bad number");
        };
        self.pos = start + rel + 1;
        Ok(&self.data[start..start + rel])
    }

    fn int(&mut self) -> Result<i64, DecodeError> {
        self.pos += 1; // 'i'
        let digits = self.digits_until(b'e')?;
        let (neg, body) = match digits.split_first() {
            Some((b'-', rest)) => (true, rest),
            _ => (false, digits),
        };
        let canonical = !body.is_empty()
            && body.iter().all(u8::is_ascii_digit)
            && !(body.len() > 1 && body[0] == b'0')
            && !(neg && body == b"0");
        if !canonical {
            return self.err("non-canonical integer");
        }
        std::str::from_utf8(digits)
            .ok()
            .and_then(|s| s.parse().ok())
            .map_or_else(|| self.err("integer overflow"), Ok)
    }

    fn bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let digits = self.digits_until(b':')?;
        if digits.is_empty()
            || !digits.iter().all(u8::is_ascii_digit)
            || (digits.len() > 1 && digits[0] == b'0')
        {
            return self.err("bad string length");
        }
        let len: usize = std::str::from_utf8(digits)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(usize::MAX);
        if len > self.data.len() - self.pos {
            return self.err("string past end of input");
        }
        let out = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(out)
    }

    fn value(&mut self, depth: usize) -> Result<Value, DecodeError> {
        self.count()?;
        if depth > self.limits.max_depth {
            return self.err("nested too deeply");
        }
        match self.peek() {
            Some(b'i') => Ok(Value::Int(self.int()?)),
            Some(b'0'..=b'9') => Ok(Value::Bytes(self.bytes()?.to_vec())),
            Some(b'l') => {
                self.count_container()?;
                self.pos += 1;
                let mut items = Vec::new();
                while self.peek() != Some(b'e') {
                    if self.peek().is_none() {
                        return self.err("unterminated list");
                    }
                    items.push(self.value(depth + 1)?);
                }
                self.pos += 1;
                Ok(Value::List(items))
            }
            Some(b'd') => {
                self.count_container()?;
                self.pos += 1;
                let mut map = BTreeMap::new();
                while self.peek() != Some(b'e') {
                    if !matches!(self.peek(), Some(b'0'..=b'9')) {
                        return self.err("dict key is not a string");
                    }
                    let key = self.bytes()?.to_vec();
                    if self.peek().is_none() || self.peek() == Some(b'e') {
                        return self.err("dict key without value");
                    }
                    let v = self.value(depth + 1)?;
                    if map.insert(key, v).is_some() {
                        return self.err("duplicate dict key");
                    }
                }
                self.pos += 1;
                Ok(Value::Dict(map))
            }
            _ => self.err("unexpected byte"),
        }
    }

    /// Validate one value without allocating a `Value` tree (used by `info_span`).
    fn skip_value(&mut self, depth: usize) -> Result<(), DecodeError> {
        self.count()?;
        if depth > self.limits.max_depth {
            return self.err("nested too deeply");
        }
        match self.peek() {
            Some(b'i') => {
                self.int()?;
                Ok(())
            }
            Some(b'0'..=b'9') => {
                self.bytes()?;
                Ok(())
            }
            Some(b'l') => {
                self.count_container()?;
                self.pos += 1;
                while self.peek() != Some(b'e') {
                    if self.peek().is_none() {
                        return self.err("unterminated list");
                    }
                    self.skip_value(depth + 1)?;
                }
                self.pos += 1;
                Ok(())
            }
            Some(b'd') => {
                self.count_container()?;
                self.pos += 1;
                let mut keys: HashSet<&'a [u8]> = HashSet::new();
                while self.peek() != Some(b'e') {
                    if !matches!(self.peek(), Some(b'0'..=b'9')) {
                        return self.err("dict key is not a string");
                    }
                    let key = self.bytes()?;
                    if !keys.insert(key) {
                        return self.err("duplicate dict key");
                    }
                    if self.peek().is_none() || self.peek() == Some(b'e') {
                        return self.err("dict key without value");
                    }
                    self.skip_value(depth + 1)?;
                }
                self.pos += 1;
                Ok(())
            }
            _ => self.err("unexpected byte"),
        }
    }
}

/// Decode exactly one value; trailing bytes are an error.
pub fn decode(data: &[u8], limits: Limits) -> Result<Value, DecodeError> {
    let mut d = Decoder {
        data,
        pos: 0,
        limits,
        items: 0,
        containers: 0,
    };
    let v = d.value(0)?;
    if d.pos != data.len() {
        return d.err("trailing data");
    }
    Ok(v)
}

/// The byte range of the top-level dict's `info` value, exactly as it appears in `data` (the infohash is
/// computed over these bytes, never over a re-encoding). Ok(None) when there is no `info` key.
pub fn info_span(data: &[u8], limits: Limits) -> Result<Option<Range<usize>>, DecodeError> {
    let mut d = Decoder {
        data,
        pos: 0,
        limits,
        items: 0,
        containers: 0,
    };
    d.count()?;
    d.count_container()?;
    if d.peek() != Some(b'd') {
        return d.err("not a dict");
    }
    d.pos += 1;
    let mut keys: HashSet<&[u8]> = HashSet::new();
    let mut found = None;
    while d.peek() != Some(b'e') {
        if !matches!(d.peek(), Some(b'0'..=b'9')) {
            return d.err("dict key is not a string");
        }
        let key = d.bytes()?;
        if !keys.insert(key) {
            return d.err("duplicate dict key");
        }
        if d.peek().is_none() || d.peek() == Some(b'e') {
            return d.err("dict key without value");
        }
        let start = d.pos;
        d.skip_value(1)?;
        if key == b"info" {
            found = Some(start..d.pos);
        }
    }
    d.pos += 1;
    if d.pos != data.len() {
        return d.err("trailing data");
    }
    Ok(found)
}
