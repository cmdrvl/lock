//! Exact numbers in lockfiles (bd-8v1).
//!
//! A lock that carries `lock_hash_scheme: "exact-decimal.v1"` is verified over its numbers as
//! written, with no other rule to fall back on. A lock without the field gets exactly the
//! verdict released lock gives it, which reads numbers as 64-bit floats, and says so when the
//! verdict rests on that rounding.
//!
//! Every expected hash here is SHA-256 of a canonical text written out by hand. "Released"
//! hashes were also OBSERVED from released lock 0.7.1, which gives `...992.1` and `...992.2`
//! one self-hash.

use std::{fs, process::Command};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const EXACT: &str = "exact-decimal.v1";

fn sha256(text: &str) -> String {
    format!(
        "sha256:{}",
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

/// A small lock as written: `stored` as its `lock_hash`, `extra` as the text of member `n`.
fn document(stored: &str, scheme: Option<&str>, extra: &str) -> String {
    let scheme = scheme.map_or(String::new(), |value| {
        format!("\"lock_hash_scheme\":{value},")
    });
    format!(
        "{{\"lock_hash\":\"{stored}\",{scheme}\"member_count\":0,\"members\":[],\"n\":{extra},\"version\":\"lock.v0\"}}"
    )
}

/// The hash of that lock when `n` is written canonically as `number`.
fn hash_with(scheme: Option<&str>, number: &str) -> String {
    sha256(&document("", scheme, number))
}

fn marked(stored: &str, extra: &str) -> String {
    document(stored, Some(&format!("\"{EXACT}\"")), extra)
}

fn exact_hash(number: &str) -> String {
    hash_with(Some(&format!("\"{EXACT}\"")), number)
}

struct Verdict {
    exit: Option<i32>,
    body: Value,
    human: String,
}

fn verify(lock: &str) -> Verdict {
    let work = tempfile::tempdir().expect("temp dir");
    fs::write(work.path().join("in.lock.json"), lock).expect("lock");
    let run = |json: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lock"));
        command
            .current_dir(work.path())
            .env("EPISTEMIC_WITNESS", work.path().join("witness.jsonl"))
            .args(["verify", "in.lock.json", "--no-witness"]);
        if json {
            command.arg("--json");
        }
        command.output().expect("lock runs")
    };
    let output = run(true);
    Verdict {
        exit: output.status.code(),
        body: serde_json::from_slice(&output.stdout).expect("JSON verdict"),
        human: String::from_utf8(run(false).stdout).expect("UTF-8"),
    }
}

fn assert_ok(verdict: &Verdict, computed: &str) {
    assert_eq!(verdict.exit, Some(0), "{}", verdict.body);
    assert_eq!(verdict.body["outcome"], "VERIFY_OK", "{}", verdict.body);
    assert_eq!(verdict.body["lock_hash"]["computed"], computed);
    assert_eq!(verdict.body["lock_hash"]["valid"], true);
}

fn assert_failed(verdict: &Verdict, computed: &str) {
    assert_eq!(verdict.exit, Some(1), "{}", verdict.body);
    assert_eq!(verdict.body["outcome"], "VERIFY_FAILED", "{}", verdict.body);
    assert_eq!(verdict.body["lock_hash"]["computed"], computed);
    assert_eq!(verdict.body["lock_hash"]["valid"], false);
}

fn flagged(verdict: &Verdict) -> bool {
    let field = verdict.body["lock_hash"].get("legacy_fallback");
    let warned = verdict.human.contains("legacy");
    match field {
        Some(value) => {
            assert_eq!(value, &Value::Bool(true), "{}", verdict.body);
            assert!(warned, "no warning in the human output: {}", verdict.human);
            true
        }
        None => {
            assert!(!warned, "{}", verdict.human);
            false
        }
    }
}

// (two numbers as written that a float holds as one, the one text released lock hashes)
const COLLIDING: [(&str, &str, &str); 2] = [
    (
        "9007199254740992.1",
        "9007199254740992.2",
        "9007199254740992.0",
    ),
    (
        "18446744073709551617",
        "18446744073709551619",
        "1.8446744073709552e+19",
    ),
];

#[test]
fn a_marked_lock_tells_apart_numbers_a_float_cannot() {
    for (first, second, _) in COLLIDING {
        let canonical = |token: &str| {
            if token.len() == 20 {
                // Beyond 64 bits an integer takes the notation released lock prints.
                format!("1.844674407370955161{}e+19", &token[19..])
            } else {
                token.to_owned()
            }
        };
        let stored = exact_hash(&canonical(first));
        let verdict = verify(&marked(&stored, first));
        assert_ok(&verdict, &stored);
        assert!(!flagged(&verdict));

        let verdict = verify(&marked(&stored, second));
        assert_failed(&verdict, &exact_hash(&canonical(second)));
        assert!(!flagged(&verdict));
    }
}

#[test]
fn a_marked_lock_never_falls_back_to_the_rounded_rule() {
    for (first, _, rounded) in COLLIDING {
        let stored = exact_hash(rounded);
        // The stored hash is what the rounded rule computes for this document.
        let verdict = verify(&marked(&stored, first));
        assert_eq!(verdict.body["outcome"], "VERIFY_FAILED", "{}", verdict.body);
        assert!(!flagged(&verdict));
    }
}

#[test]
fn a_marked_lock_writes_ordinary_numbers_as_released_does() {
    // (as written, canonical text: the same one released lock prints)
    for (written, canonical) in [
        ("5", "5"),
        ("-0", "-0.0"),
        ("1.50", "1.5"),
        ("100.0", "100.0"),
        ("1e3", "1000.0"),
        ("1e21", "1e+21"),
        ("1E-7", "1e-7"),
        ("0.1", "0.1"),
    ] {
        let stored = exact_hash(canonical);
        let verdict = verify(&marked(&stored, written));
        assert_ok(&verdict, &stored);
    }
}

#[test]
fn a_marked_lock_may_hold_a_number_beyond_the_float_range() {
    let stored = exact_hash("1e+400");
    assert_ok(&verify(&marked(&stored, "1e400")), &stored);
    assert_failed(&verify(&marked(&stored, "1e401")), &exact_hash("1e+401"));
}

#[test]
fn an_unmarked_lock_keeps_the_released_verdict_and_says_when_it_rests_on_rounding() {
    for (first, second, rounded) in COLLIDING {
        let stored = hash_with(None, rounded);
        for token in [first, second] {
            let verdict = verify(&document(&stored, None, token));
            assert_ok(&verdict, &stored);
            assert!(flagged(&verdict), "{}", verdict.body);
        }
        // A hash only the exact numbers give was never released, and still does not verify.
        let exact_only = hash_with(None, "9007199254740992.1");
        let verdict = verify(&document(&exact_only, None, "9007199254740992.1"));
        assert_failed(&verdict, &hash_with(None, "9007199254740992.0"));
        assert!(!flagged(&verdict), "a failed lock rests on nothing");
    }
}

#[test]
fn an_unmarked_lock_of_ordinary_numbers_reports_exactly_the_released_fields() {
    let stored = hash_with(None, "1000.0");
    let verdict = verify(&document(&stored, None, "1e3"));
    assert_ok(&verdict, &stored);
    assert!(!flagged(&verdict));
    assert_eq!(
        verdict.body["lock_hash"],
        json!({"stored": stored, "computed": stored, "valid": true})
    );

    // Beyond the float range an unmarked lock is refused, as released refuses it.
    let verdict = verify(&document("sha256:feed", None, "1e400"));
    assert_eq!(verdict.body["outcome"], "REFUSAL", "{}", verdict.body);
    assert_eq!(verdict.body["refusal"]["code"], "E_BAD_LOCKFILE");
}

#[test]
fn any_other_scheme_value_is_refused() {
    for scheme in [
        "\"exact-decimal.v2\"",
        "\"\"",
        "null",
        "1",
        "[\"exact-decimal.v1\"]",
    ] {
        // The stored hash is correct under both rules, so only the field refuses it.
        let stored = hash_with(Some(scheme), "5");
        let verdict = verify(&document(&stored, Some(scheme), "5"));
        assert_eq!(verdict.exit, Some(2), "{scheme}: {}", verdict.body);
        assert_eq!(
            verdict.body["refusal"]["code"], "E_BAD_LOCKFILE",
            "{scheme}"
        );
    }
}

#[test]
fn the_library_does_not_verify_a_marked_lock_from_a_parsed_value() {
    let stored = exact_hash("5");
    let lock = marked(&stored, "5");
    assert!(lock::lockfile::self_hash::verify_lock_hash_from_json(&lock).expect("JSON"));
    let value: Value = serde_json::from_str(&lock).expect("JSON");
    // A `Value` may already hold rounded numbers.
    let detail = lock::lockfile::self_hash::verify_lock_hash_detail_value(&value).expect("detail");
    assert!(!detail.valid);
}

#[test]
fn the_verify_schema_allows_the_flag() {
    let schema: Value = serde_json::from_str(include_str!("../schemas/lock-verify-v0.schema.json"))
        .expect("schema");
    assert_eq!(
        schema["$defs"]["lock_hash_result"]["properties"]["legacy_fallback"]["const"],
        true
    );
}

/// Create a lock from one member and one skipped record whose warning detail is `detail`.
fn created_detail(detail: &str) -> Value {
    let work = tempfile::tempdir().expect("temp dir");
    let digest = format!("sha256:{}", "ab".repeat(32));
    let input = format!(
        "{{\"version\":\"hash.v0\",\"relative_path\":\"a.csv\",\"size\":3,\"bytes_hash\":\"{digest}\"}}\n{{\"version\":\"hash.v0\",\"relative_path\":\"b.csv\",\"_skipped\":true,\"_warnings\":[{{\"tool\":\"hash\",\"code\":\"E_X\",\"message\":\"m\",\"detail\":{{\"n\":{detail}}}}}]}}\n"
    );
    fs::write(work.path().join("in.jsonl"), input).expect("input");
    let output = Command::new(env!("CARGO_BIN_EXE_lock"))
        .current_dir(work.path())
        .env("EPISTEMIC_WITNESS", work.path().join("witness.jsonl"))
        .args(["in.jsonl", "--no-witness"])
        .output()
        .expect("lock runs");
    let lock = String::from_utf8(output.stdout).expect("UTF-8");
    assert_eq!(output.status.code(), Some(1), "{lock}");
    assert!(
        lock::lockfile::self_hash::verify_lock_hash_from_json(&lock).expect("JSON"),
        "{lock}"
    );
    let lock: Value = serde_json::from_str(&lock).expect("lock JSON");
    lock["skipped"][0]["warnings"][0]["detail"]["n"].clone()
}

#[test]
fn create_copies_a_warning_number_exactly() {
    for (written, stored) in [
        ("9007199254740992.1", "9007199254740992.1"),
        ("9007199254740992.2", "9007199254740992.2"),
        ("18446744073709551617", "1.8446744073709551617e+19"),
        ("985085759598861.85", "985085759598861.85"),
        (
            "{\"b\":[9007199254740992.1,\"1.50\",true,null],\"a\":1e3}",
            "{\"a\":1000.0,\"b\":[9007199254740992.1,\"1.50\",true,null]}",
        ),
    ] {
        assert_eq!(created_detail(written), stored, "{written}");
    }
}

#[test]
fn create_copies_ordinary_warning_values_as_released() {
    // OBSERVED from released lock 0.7.1.
    for (written, stored) in [
        ("1.50", "1.5"),
        ("1e3", "1000.0"),
        ("7", "7"),
        ("\"9007199254740992.1\"", "9007199254740992.1"),
        ("true", "true"),
        ("{\"b\":[1.5,2],\"a\":\"x\"}", "{\"a\":\"x\",\"b\":[1.5,2]}"),
    ] {
        assert_eq!(created_detail(written), stored, "{written}");
    }
}
