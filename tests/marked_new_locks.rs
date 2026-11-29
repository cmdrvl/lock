//! Every lock `lock` creates carries `lock_hash_scheme: "exact-decimal.v1"`, so it, and a lock
//! derived from it, is verified over its numbers as written (bd-8v1). A lock released lock
//! 0.7.1 made carries no such field and is verified as 0.7.1 verifies it.
//!
//! `fixtures/released-0.7.1/` holds a lock the released macOS x86_64 binary created and what
//! it printed verifying that lock, intact and with one size changed (archive checked against
//! its `SHA256SUMS`). Do not record any of it from the code under test. Every other expected
//! hash here is SHA-256, computed in this file, of text written out in this file.

use std::{fs, process::Command};

use serde_json::Value;
use sha2::{Digest, Sha256};

const SCHEME: &str = "\"lock_hash_scheme\":\"exact-decimal.v1\"";
const RELEASED: &str = include_str!("fixtures/released-0.7.1/unmarked.lock.json");
const RELEASED_OK_JSON: &str = include_str!("fixtures/released-0.7.1/verify-ok.json");
const RELEASED_OK_TEXT: &str = include_str!("fixtures/released-0.7.1/verify-ok.txt");
const RELEASED_BAD_JSON: &str = include_str!("fixtures/released-0.7.1/verify-tampered.json");
const RELEASED_BAD_TEXT: &str = include_str!("fixtures/released-0.7.1/verify-tampered.txt");

fn sha256(text: &str) -> String {
    format!(
        "sha256:{}",
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

fn stored(lock: &str) -> String {
    let value: Value = serde_json::from_str(lock).expect("lock JSON");
    value["lock_hash"].as_str().expect("lock_hash").to_owned()
}

/// `lock` with its `lock_hash` written as `hash`.
fn with_hash(lock: &str, hash: &str) -> String {
    let from = format!("\"lock_hash\":\"{}\"", stored(lock));
    assert_eq!(lock.matches(&from).count(), 1, "{lock}");
    lock.replace(&from, &format!("\"lock_hash\":\"{hash}\""))
}

/// The SHA-256 of a lock's own text with `lock_hash` blanked. For a lock written in sorted
/// compact form this is its self-hash.
fn text_hash(lock: &str) -> String {
    sha256(&with_hash(lock, ""))
}

/// `lock` rehashed over its own text.
fn rehashed(lock: &str) -> String {
    with_hash(lock, &text_hash(lock))
}

/// `lock` with the member `x_n` appended, written as `number`. It sorts after `version`.
fn with_number(lock: &str, number: &str) -> String {
    let body = lock.strip_suffix('}').expect("one object");
    format!("{body},\"x_n\":{number}}}")
}

fn lock_command(work: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lock"));
    command
        .current_dir(work)
        .env("EPISTEMIC_WITNESS", work.join("witness.jsonl"))
        .env_remove("SOURCE_DATE_EPOCH");
    command
}

fn create(input: &str) -> (Option<i32>, String) {
    let work = tempfile::tempdir().expect("temp dir");
    fs::write(work.path().join("in.jsonl"), input).expect("input");
    let output = lock_command(work.path())
        .args(["in.jsonl", "--no-witness"])
        .output()
        .expect("lock runs");
    (
        output.status.code(),
        String::from_utf8(output.stdout).expect("UTF-8"),
    )
}

fn verify(lock: &str, json: bool) -> (Option<i32>, String) {
    let work = tempfile::tempdir().expect("temp dir");
    fs::write(work.path().join("in.lock.json"), lock).expect("lock");
    let mut command = lock_command(work.path());
    command.args(["verify", "in.lock.json", "--no-witness"]);
    if json {
        command.arg("--json");
    }
    let output = command.output().expect("lock runs");
    (
        output.status.code(),
        String::from_utf8(output.stdout).expect("UTF-8"),
    )
}

fn assert_verdict(lock: &str, exit: i32, computed: &str) -> Value {
    let (code, body) = verify(lock, true);
    assert_eq!(code, Some(exit), "{body}");
    let body: Value = serde_json::from_str(&body).expect("verdict");
    assert_eq!(body["lock_hash"]["computed"], computed, "{body}");
    assert_eq!(body["lock_hash"]["valid"], exit == 0, "{body}");
    body
}

const MEMBER: &str = r#"{"version":"hash.v0","relative_path":"a.csv","size":3,"bytes_hash":"sha256:01","tool_versions":{"hash":"0.6.0"}}"#;
const LARGEST: &str = r#"{"version":"hash.v0","relative_path":"big.bin","size":18446744073709551615,"bytes_hash":"sha256:02"}"#;
const SKIPPED: &str = r#"{"version":"hash.v0","relative_path":"b.csv","_skipped":true,"_warnings":[{"tool":"hash","code":"E_IO","message":"m","detail":{"n":9007199254740992.1}}]}"#;

fn created() -> Vec<String> {
    [
        (vec![MEMBER], 0),
        (vec![MEMBER, LARGEST], 0),
        (vec![MEMBER, SKIPPED], 1),
        (vec![SKIPPED], 1),
    ]
    .into_iter()
    .map(|(records, exit)| {
        let (code, lock) = create(&format!("{}\n", records.join("\n")));
        assert_eq!(code, Some(exit), "{lock}");
        lock
    })
    .collect()
}

#[test]
fn every_created_lock_is_marked_and_its_hash_covers_the_mark() {
    for lock in created() {
        assert_eq!(lock.matches(SCHEME).count(), 1, "{lock}");
        assert_eq!(stored(&lock), text_hash(&lock), "{lock}");
        let body = assert_verdict(&lock, 0, &stored(&lock));
        assert!(body["lock_hash"].get("legacy_fallback").is_none());

        // Taking the mark off changes the document, so the stored hash no longer holds.
        let unmarked = lock.replace(&format!("{SCHEME},"), "");
        assert_ne!(unmarked, lock);
        assert_verdict(&unmarked, 1, &text_hash(&unmarked));
    }
}

/// A lock made from a new one by editing and rehashing keeps the mark, and with it the exact
/// rule: no hash of rounded numbers verifies it.
#[test]
fn a_lock_derived_from_a_created_one_is_verified_exactly() {
    let base = created().swap_remove(0);
    let exact = rehashed(&with_number(&base, "9007199254740992.1"));
    assert_verdict(&exact, 0, &stored(&exact));

    // Another number a float reads the same: the stored hash no longer holds.
    let other = exact.replace("9007199254740992.1}", "9007199254740992.2}");
    assert_ne!(other, exact);
    assert_verdict(&other, 1, &text_hash(&other));

    // The hash released lock would compute, over the rounded number, is refused.
    let rounded = text_hash(&with_number(&base, "9007199254740992.0"));
    assert_verdict(&with_hash(&exact, &rounded), 1, &stored(&exact));
}

/// `lock` has one way to make a lock, from records. A lock is not one of them.
#[test]
fn create_does_not_take_a_lock_as_input() {
    for lock in [created().swap_remove(0), RELEASED.to_owned()] {
        let (code, refusal) = create(&format!("{lock}\n"));
        assert_eq!(code, Some(2), "{refusal}");
        let refusal: Value = serde_json::from_str(&refusal).expect("refusal");
        assert_eq!(refusal["refusal"]["code"], "E_BAD_INPUT", "{refusal}");
    }
}

#[test]
fn a_released_0_7_1_lock_verifies_exactly_as_0_7_1_does() {
    assert!(!RELEASED.contains("lock_hash_scheme"));
    assert_eq!(stored(RELEASED), text_hash(RELEASED));
    let tampered = RELEASED.replace("\"size\":3", "\"size\":4");
    assert_ne!(tampered, RELEASED);
    // `tool_versions` names the binary that verifies.
    let own = format!("\"lock\":\"{}\"", env!("CARGO_PKG_VERSION"));
    for (lock, exit, json, text) in [
        (RELEASED, 0, RELEASED_OK_JSON, RELEASED_OK_TEXT),
        (tampered.as_str(), 1, RELEASED_BAD_JSON, RELEASED_BAD_TEXT),
    ] {
        let released = json.replace("\"lock\":\"0.7.1\"", &own);
        assert_eq!(verify(lock, true), (Some(exit), released));
        assert_eq!(verify(lock, false), (Some(exit), text.to_owned()));
    }
}

#[test]
fn a_released_0_7_1_lock_never_accepts_a_hash_only_the_exact_form_matches() {
    let extended = with_number(RELEASED, "9007199254740992.1");
    let rounded = text_hash(&with_number(RELEASED, "9007199254740992.0"));
    let exact_only = text_hash(&extended);
    assert_ne!(exact_only, rounded);

    let body = assert_verdict(&with_hash(&extended, &exact_only), 1, &rounded);
    assert!(body["lock_hash"].get("legacy_fallback").is_none(), "{body}");
    let body = assert_verdict(&with_hash(&extended, &rounded), 0, &rounded);
    assert_eq!(body["lock_hash"]["legacy_fallback"], true, "{body}");
}
