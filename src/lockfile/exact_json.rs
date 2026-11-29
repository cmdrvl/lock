//! JSON read without losing a number, and its canonical form (bd-8v1).
//!
//! `serde_json` reads a number with a fraction or an exponent, or an integer too large for 64
//! bits, as a 64-bit float. That rounds it, so two different documents can hash alike.
//! [`Node`] keeps every number as the text the document wrote, and [`Node::canonical`] writes
//! the sorted compact form that `lock_hash` covers, each number taken as the exact decimal it
//! states. An ordinary number comes out as `serde_json` writes it.
//!
//! No `serde_json` feature is turned on for this: `arbitrary_precision` and `raw_value` both
//! change what some documents mean to every reader of a `serde_json::Value`.

use std::collections::BTreeMap;

use cmdrvl_core::exact_decimal::ExactDecimal;
use serde::de::IgnoredAny;
use serde_json::Value;

/// How deeply arrays and objects may nest: as deeply as `serde_json` reads.
const MAX_DEPTH: usize = 127;

/// One JSON value, with each number as written.
#[derive(Debug)]
pub(crate) enum Node<'a> {
    Object(BTreeMap<String, Node<'a>>),
    Array(Vec<Node<'a>>),
    Number(&'a str),
    /// A string, `true`, `false` or `null`.
    Other(Value),
}

impl<'a> Node<'a> {
    pub(crate) fn get(&self, key: &str) -> Option<&Node<'a>> {
        match self {
            Node::Object(members) => members.get(key),
            _ => None,
        }
    }

    /// The same document as a `Value`, for checks of its shape. A number beyond the float
    /// range stands as the largest float of its sign: never hash or print one from here.
    pub(crate) fn shape(&self) -> Option<Value> {
        Some(match self {
            Node::Object(members) => Value::Object(
                members
                    .iter()
                    .map(|(name, member)| Some((name.clone(), member.shape()?)))
                    .collect::<Option<_>>()?,
            ),
            Node::Array(items) => {
                Value::Array(items.iter().map(Node::shape).collect::<Option<_>>()?)
            }
            Node::Number(token) => serde_json::from_str(token).unwrap_or_else(|_| {
                Value::from(if token.starts_with('-') {
                    f64::MIN
                } else {
                    f64::MAX
                })
            }),
            Node::Other(value) => value.clone(),
        })
    }

    /// The sorted compact form, as `cmdrvl_core::sorted_compact` writes it, with exact
    /// numbers. `None` if a number is beyond the bounds of the exact decimal type.
    pub(crate) fn canonical(&self) -> Option<String> {
        let mut out = String::new();
        self.write(&mut out, &mut |token| {
            ExactDecimal::parse(token).ok().map(|n| n.to_string())
        })?;
        Some(out)
    }

    /// The same text, but with a number beyond the exact bounds kept as written.
    pub(crate) fn canonical_or_as_written(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, &mut |token| {
            Some(ExactDecimal::parse(token).map_or_else(|_| token.to_owned(), |n| n.to_string()))
        })
        .expect("every number is written");
        out
    }

    fn write(
        &self,
        out: &mut String,
        number: &mut dyn FnMut(&str) -> Option<String>,
    ) -> Option<()> {
        match self {
            Node::Object(members) => {
                out.push('{');
                // A `BTreeMap` iterates in Rust string order, which `sorted_compact` uses.
                for (index, (name, member)) in members.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&scalar(&Value::String(name.clone())));
                    out.push(':');
                    member.write(out, number)?;
                }
                out.push('}');
            }
            Node::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write(out, number)?;
                }
                out.push(']');
            }
            Node::Number(token) => out.push_str(&number(token)?),
            Node::Other(value) => out.push_str(&scalar(value)),
        }
        Some(())
    }
}

/// A string, `true`, `false` or `null` as `serde_json` prints it.
fn scalar(value: &Value) -> String {
    serde_json::to_string(value).expect("a JSON scalar serializes")
}

/// Parse a whole JSON document. `None` if it is not one, or nests deeper than [`MAX_DEPTH`].
pub(crate) fn parse(text: &str) -> Option<Node<'_>> {
    // `serde_json` checks the grammar, without converting any number. What follows can then
    // find where each value ends without checking it again.
    serde_json::from_str::<IgnoredAny>(text).ok()?;
    let mut reader = Reader { text, at: 0 };
    reader.value(0)
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Reader<'a> {
    /// The next byte that is not white space.
    fn peek(&mut self) -> Option<u8> {
        let bytes = self.text.as_bytes();
        while matches!(bytes.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
        bytes.get(self.at).copied()
    }

    fn value(&mut self, depth: usize) -> Option<Node<'a>> {
        match self.peek()? {
            b'{' | b'[' if depth >= MAX_DEPTH => None,
            b'{' => {
                self.at += 1;
                let mut members = BTreeMap::new();
                while self.peek()? != b'}' {
                    let name = serde_json::from_str::<String>(self.string()?).ok()?;
                    self.peek()?;
                    self.at += 1; // the colon
                    let member = self.value(depth + 1)?;
                    // A repeated name keeps its last value, as in `serde_json`.
                    members.insert(name, member);
                    if self.peek()? == b',' {
                        self.at += 1;
                    }
                }
                self.at += 1;
                Some(Node::Object(members))
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                while self.peek()? != b']' {
                    items.push(self.value(depth + 1)?);
                    if self.peek()? == b',' {
                        self.at += 1;
                    }
                }
                self.at += 1;
                Some(Node::Array(items))
            }
            b'"' => Some(Node::Other(serde_json::from_str(self.string()?).ok()?)),
            first => {
                let start = self.at;
                let rest = &self.text.as_bytes()[start..];
                self.at += rest
                    .iter()
                    .position(|byte| b" \t\n\r,]}".contains(byte))
                    .unwrap_or(rest.len());
                let token = &self.text[start..self.at];
                if first == b'-' || first.is_ascii_digit() {
                    Some(Node::Number(token))
                } else {
                    Some(Node::Other(serde_json::from_str(token).ok()?))
                }
            }
        }
    }

    /// The string starting here, with its quotes.
    fn string(&mut self) -> Option<&'a str> {
        let start = self.at;
        let bytes = self.text.as_bytes();
        let mut at = start + 1;
        while *bytes.get(at)? != b'"' {
            at += if bytes[at] == b'\\' { 2 } else { 1 };
        }
        self.at = at + 1;
        self.text.get(start..self.at)
    }
}

#[cfg(test)]
mod tests {
    use cmdrvl_core::sorted_compact;

    use super::*;

    /// Where no number is at stake, the canonical text is the released one.
    #[test]
    fn canonical_text_is_sorted_compact_for_ordinary_documents() {
        for text in [
            " {\"b\" : [1, -2.5e3, \"x\\\"]},\", true, false, null, {}, []], \"a\\u0062\": 5 } ",
            "{\"k\":1,\"k\":2,\"\\ue000\":1,\"\\ud800\\udc00\":2,\"z\":\"\\u0007\\n/\"}",
            "[1.0,1e21,1e16,1.5e-7,0.0000001,100,18446744073709551615,-9223372036854775808,-0.0]",
        ] {
            let value: Value = serde_json::from_str(text).expect("valid");
            let node = parse(text).expect("valid");
            assert_eq!(
                node.canonical(),
                Some(sorted_compact::to_string(&value)),
                "{text}"
            );
            assert_eq!(node.shape(), Some(value), "{text}");
        }
    }

    #[test]
    fn nesting_is_limited_where_serde_limits_it() {
        for depth in [126, 127, 128, 129, 200] {
            let text = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
            let serde_reads = serde_json::from_str::<Value>(&text).is_ok();
            let beyond_range = format!("{}1e400{}", "[".repeat(depth), "]".repeat(depth));
            assert_eq!(parse(&beyond_range).is_some(), serde_reads, "depth {depth}");
        }
    }

    #[test]
    fn text_that_is_not_json_does_not_parse() {
        for text in ["", "{\"a\":01}", "{\"a\":1,}", "[1] x", "{\"a\":NaN}"] {
            assert!(parse(text).is_none(), "{text}");
        }
    }
}
