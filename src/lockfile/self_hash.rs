//! The stored `lock_hash` and the lockfile bytes are the "sorted compact" form from
//! `cmdrvl_core::sorted_compact`. It is NOT RFC 8785: switching to `cmdrvl_core::jcs` would
//! change `lock_hash` for some keys and numbers.
//!
//! That form reads numbers as 64-bit floats, so two different documents can share a hash. A
//! document that carries [`SCHEME_FIELD`] with the value [`EXACT_SCHEME`] is hashed over its
//! numbers as written instead, and is verified no other way. A document without the field is
//! verified exactly as released lock verifies it, and the result says when it rests on that
//! rounding.

use cmdrvl_core::hash::{Algorithm, hash_bytes};
use cmdrvl_core::{lockfile, sorted_compact};
use serde::Serialize;
use serde_json::Value;

use super::{Lockfile, exact_json};

/// The top-level member that names how `lock_hash` was computed.
pub const SCHEME_FIELD: &str = "lock_hash_scheme";
/// The one scheme: sorted compact form, every number as the exact decimal it states.
pub const EXACT_SCHEME: &str = "exact-decimal.v1";

/// Compute the `lock_hash` for a lockfile.
///
/// Algorithm (from PLAN.md):
/// 1. Set `lock_hash` to `""` (empty string).
/// 2. Serialize to canonical JSON (sorted keys, compact, no trailing newline).
/// 3. SHA256 the canonical byte sequence.
/// 4. Return `"sha256:<hex>"`.
pub fn compute_lock_hash(lockfile: &Lockfile) -> String {
    let value = serde_json::to_value(lockfile).expect("Lockfile should always serialize to JSON");
    lockfile::compute_lock_hash(&value)
}

/// Verify the `lock_hash` of a lockfile.
///
/// Returns `true` if the stored `lock_hash` matches a fresh computation.
pub fn verify_lock_hash(lockfile: &Lockfile) -> bool {
    let expected = compute_lock_hash(lockfile);
    lockfile.lock_hash == expected
}

/// Detail result from lock hash verification, exposing stored/computed/valid.
pub struct LockHashDetail {
    /// The `lock_hash` value stored in the lockfile.
    pub stored: String,
    /// The freshly computed `lock_hash`.
    pub computed: String,
    /// Whether the stored hash matches the computed hash.
    pub valid: bool,
    /// The document has no [`SCHEME_FIELD`] and verifies only by the released rule: its
    /// numbers as written give a different hash, or are beyond the exact bounds.
    pub legacy_fallback: bool,
}

/// Verify the `lock_hash` of a lockfile from raw JSON bytes, returning full detail.
///
/// Parses the JSON, blanks `lock_hash`, re-serializes canonically, SHA256s,
/// and compares to the stored value. Returns the stored hash, computed hash,
/// and whether they match.
///
/// A document with [`SCHEME_FIELD`] is hashed over its numbers as written, and is valid only
/// if the field is [`EXACT_SCHEME`]. Without the field the released rule decides, alone.
pub fn verify_lock_hash_detail(json: &str) -> Result<LockHashDetail, serde_json::Error> {
    match serde_json::from_str::<Value>(json) {
        Ok(value) if value.get(SCHEME_FIELD).is_none() => {
            let mut detail = released_detail(&value);
            detail.legacy_fallback =
                detail.valid && exact_lock_hash(json).as_deref() != Some(&detail.computed);
            Ok(detail)
        }
        Ok(value) => Ok(marked_detail(json, &value)),
        // `serde_json` refuses a number beyond the float range. Only a marked document, whose
        // numbers are read exactly, may hold one.
        Err(error) => match marked_shape(json) {
            Some(value) => Ok(marked_detail(json, &value)),
            None => Err(error),
        },
    }
}

/// Verify the `lock_hash` of an already parsed lockfile JSON value, by the released rule.
///
/// A document with [`SCHEME_FIELD`] is never valid here: a `Value` may already hold rounded
/// numbers. Use [`verify_lock_hash_detail`] on its text.
pub fn verify_lock_hash_detail_value(value: &Value) -> Result<LockHashDetail, serde_json::Error> {
    let mut detail = released_detail(value);
    if value.get(SCHEME_FIELD).is_some() {
        detail.computed = String::new();
        detail.valid = false;
    }
    Ok(detail)
}

/// The `lock_hash` of the document `json` over its numbers as written. `None` if it is not
/// JSON, or holds a number beyond the bounds of the exact decimal type.
pub fn exact_lock_hash(json: &str) -> Option<String> {
    let mut document = exact_json::parse(json)?;
    if let exact_json::Node::Object(members) = &mut document
        && let Some(slot) = members.get_mut("lock_hash")
    {
        *slot = exact_json::Node::Other(Value::String(String::new()));
    }
    let canonical = document.canonical()?;
    Some(hash_bytes(Algorithm::Sha256, canonical.as_bytes()))
}

/// The shape of a document that carries [`SCHEME_FIELD`], read without converting numbers.
pub(crate) fn marked_shape(json: &str) -> Option<Value> {
    let document = exact_json::parse(json)?;
    document.get(SCHEME_FIELD)?;
    document.shape()
}

fn stored_hash(value: &Value) -> String {
    value
        .get("lock_hash")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn released_detail(value: &Value) -> LockHashDetail {
    let stored = stored_hash(value);
    let computed = lockfile::compute_lock_hash(value);
    let valid = stored == computed;
    LockHashDetail {
        stored,
        computed,
        valid,
        legacy_fallback: false,
    }
}

fn marked_detail(json: &str, value: &Value) -> LockHashDetail {
    let stored = stored_hash(value);
    let known = value.get(SCHEME_FIELD).and_then(Value::as_str) == Some(EXACT_SCHEME);
    let computed = known
        .then(|| exact_lock_hash(json))
        .flatten()
        .unwrap_or_default();
    let valid = !computed.is_empty() && stored == computed;
    LockHashDetail {
        stored,
        computed,
        valid,
        legacy_fallback: false,
    }
}

/// Verify the `lock_hash` of a lockfile from raw JSON bytes.
///
/// Convenience wrapper around [`verify_lock_hash_detail`] that returns only
/// the boolean result.
pub fn verify_lock_hash_from_json(json: &str) -> Result<bool, serde_json::Error> {
    verify_lock_hash_detail(json).map(|detail| detail.valid)
}

/// Serialize a value to canonical JSON (sorted keys at all levels, compact, no trailing newline).
pub fn to_canonical_json<T>(value: &T) -> Result<String, serde_json::Error>
where
    T: Serialize,
{
    let json_value = serde_json::to_value(value)?;
    Ok(sorted_compact::to_string(&json_value))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::lockfile::{Lockfile, Member};

    fn make_test_lockfile() -> Lockfile {
        let mut tool_versions = BTreeMap::new();
        tool_versions.insert("vacuum".to_string(), "0.1.0".to_string());
        tool_versions.insert("hash".to_string(), "0.1.0".to_string());
        tool_versions.insert("lock".to_string(), "0.1.0".to_string());

        Lockfile {
            version: "lock.v0".to_string(),
            lock_hash: String::new(),
            lock_hash_scheme: "exact-decimal.v1".to_string(),
            dataset_id: Some("test-dataset".to_string()),
            as_of: None,
            note: None,
            created: "2026-01-15T10:30:00Z".to_string(),
            tool_versions,
            profiles: vec![],
            skipped: vec![],
            members: vec![
                Member {
                    path: "alpha.csv".to_string(),
                    bytes_hash: "sha256:aaaa".to_string(),
                    size: 100,
                    fingerprint: None,
                },
                Member {
                    path: "beta.csv".to_string(),
                    bytes_hash: "sha256:bbbb".to_string(),
                    size: 200,
                    fingerprint: None,
                },
            ],
            skipped_count: 0,
            member_count: 2,
        }
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_level() {
        let input = serde_json::json!({
            "zeta": {
                "delta": 4,
                "alpha": 1
            },
            "beta": [
                { "gamma": 3, "beta": 2 },
                { "epsilon": 5, "alpha": 1 }
            ],
            "alpha": 0
        });

        let canonical = to_canonical_json(&input).expect("canonical serialization should succeed");

        assert_eq!(
            canonical,
            r#"{"alpha":0,"beta":[{"beta":2,"gamma":3},{"alpha":1,"epsilon":5}],"zeta":{"alpha":1,"delta":4}}"#
        );
    }

    #[test]
    fn canonical_json_is_deterministic_for_equivalent_values() {
        let first: serde_json::Value =
            serde_json::from_str(r#"{"b":{"y":2,"x":1},"a":[{"d":4,"c":3}], "z":0}"#)
                .expect("valid json");
        let second: serde_json::Value =
            serde_json::from_str(r#"{"z":0,"a":[{"c":3,"d":4}],"b":{"x":1,"y":2}}"#)
                .expect("valid json");

        let canonical_first =
            to_canonical_json(&first).expect("canonical serialization should succeed");
        let canonical_second =
            to_canonical_json(&second).expect("canonical serialization should succeed");

        assert_eq!(canonical_first, canonical_second);
    }

    #[test]
    fn canonical_json_has_no_trailing_newline() {
        let input = serde_json::json!({"b": 1, "a": 2});
        let canonical = to_canonical_json(&input).expect("canonical serialization should succeed");
        assert!(!canonical.ends_with('\n'));
    }

    #[test]
    fn lockfile_canonical_json_orders_top_level_and_nested_keys() {
        let lockfile = make_test_lockfile();
        let canonical = to_canonical_json(&lockfile).expect("should serialize");
        let parsed: Value = serde_json::from_str(&canonical).expect("should parse");

        let top_level_keys = parsed
            .as_object()
            .expect("top level should be object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            top_level_keys,
            vec![
                "as_of",
                "created",
                "dataset_id",
                "lock_hash",
                "lock_hash_scheme",
                "member_count",
                "members",
                "note",
                "profiles",
                "skipped",
                "skipped_count",
                "tool_versions",
                "version"
            ]
        );

        let member_keys = parsed["members"][0]
            .as_object()
            .expect("member should be object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            member_keys,
            vec!["bytes_hash", "fingerprint", "path", "size"]
        );
    }

    #[test]
    fn compute_produces_sha256_prefixed_hex() {
        let lockfile = make_test_lockfile();
        let hash = compute_lock_hash(&lockfile);
        assert!(
            hash.starts_with("sha256:"),
            "hash should start with sha256:"
        );
        let hex_part = &hash["sha256:".len()..];
        assert_eq!(hex_part.len(), 64, "SHA256 hex should be 64 chars");
        assert!(
            hex_part.chars().all(|c| c.is_ascii_hexdigit()),
            "hash should be hex"
        );
    }

    #[test]
    fn compute_is_deterministic() {
        let lockfile = make_test_lockfile();
        let hash1 = compute_lock_hash(&lockfile);
        let hash2 = compute_lock_hash(&lockfile);
        assert_eq!(hash1, hash2, "same input must produce same hash");
    }

    #[test]
    fn verify_round_trip() {
        let mut lockfile = make_test_lockfile();
        lockfile.lock_hash = compute_lock_hash(&lockfile);
        assert!(
            verify_lock_hash(&lockfile),
            "freshly computed lock_hash must verify"
        );
    }

    #[test]
    fn verify_detects_tampering() {
        let mut lockfile = make_test_lockfile();
        lockfile.lock_hash = compute_lock_hash(&lockfile);

        // Tamper with the lockfile.
        lockfile.dataset_id = Some("tampered".to_string());

        assert!(
            !verify_lock_hash(&lockfile),
            "tampered lockfile must not verify"
        );
    }

    #[test]
    fn verify_detects_hash_tampering() {
        let mut lockfile = make_test_lockfile();
        lockfile.lock_hash =
            "sha256:0000000000000000000000000000000000000000000000000000000000000000".to_string();
        assert!(
            !verify_lock_hash(&lockfile),
            "wrong lock_hash must not verify"
        );
    }

    #[test]
    fn verify_from_json_round_trip() {
        let mut lockfile = make_test_lockfile();
        lockfile.lock_hash = compute_lock_hash(&lockfile);

        // Serialize the complete lockfile (with real lock_hash) to JSON.
        let json = to_canonical_json(&lockfile).expect("should serialize");

        assert!(
            verify_lock_hash_from_json(&json).expect("should parse"),
            "round-trip from JSON must verify"
        );
    }

    #[test]
    fn verify_from_json_detects_tampering() {
        let mut lockfile = make_test_lockfile();
        lockfile.lock_hash = compute_lock_hash(&lockfile);

        // Serialize, then tamper.
        let mut value: Value = serde_json::to_value(&lockfile).expect("should serialize");
        value["dataset_id"] = Value::String("tampered".to_string());
        let tampered_json = serde_json::to_string(&value).expect("should serialize");

        assert!(
            !verify_lock_hash_from_json(&tampered_json).expect("should parse"),
            "tampered JSON must not verify"
        );
    }

    #[test]
    fn verify_from_json_detects_nested_member_tampering() {
        let mut lockfile = make_test_lockfile();
        lockfile.lock_hash = compute_lock_hash(&lockfile);

        let mut value: Value = serde_json::to_value(&lockfile).expect("should serialize");
        value["members"][0]["size"] = Value::from(999_u64);
        let tampered_json = serde_json::to_string(&value).expect("should serialize");

        assert!(
            !verify_lock_hash_from_json(&tampered_json).expect("should parse"),
            "tampering nested member fields must invalidate verification"
        );
    }

    #[test]
    fn different_data_produces_different_hash() {
        let lockfile1 = make_test_lockfile();
        let mut lockfile2 = make_test_lockfile();
        lockfile2.dataset_id = Some("other-dataset".to_string());

        let hash1 = compute_lock_hash(&lockfile1);
        let hash2 = compute_lock_hash(&lockfile2);
        assert_ne!(hash1, hash2, "different data must produce different hashes");
    }

    #[test]
    fn pre_hash_lockfile_uses_empty_lock_hash() {
        // Verify that the canonical JSON used for hashing has lock_hash as ""
        let lockfile = make_test_lockfile();
        let mut pre_hash = lockfile.clone();
        pre_hash.lock_hash = String::new();
        let canonical = to_canonical_json(&pre_hash).expect("should serialize");

        let parsed: Value = serde_json::from_str(&canonical).expect("should parse");
        assert_eq!(
            parsed["lock_hash"], "",
            "pre-hash canonical form must have empty lock_hash"
        );
    }
}
