#![cfg(feature = "cli")]

use std::{fs, process::Command};

use cmdrvl_core::hash::{Algorithm, hash_bytes};
use lock::{
    CreateLockOptions, LockBytesHash, LockMemberBytes, VerifyLockOptions, create_lock_bytes,
    verify_lock_bytes, verify_lock_bytes_with_options,
};
use serde_json::{Value, json};

#[test]
fn create_and_verify_bytes_match_cli_and_closed_set_reports_extras() {
    let dir = tempfile::tempdir().unwrap();
    let (path, bytes) = ("member.txt", b"original".as_slice());
    let mut options = CreateLockOptions::new("2026-12-09T09:30:00Z");
    let member = LockMemberBytes { path, bytes };
    fs::write(dir.path().join(path), bytes).unwrap();
    for (hash, algorithm) in [
        (LockBytesHash::Sha256, Algorithm::Sha256),
        (LockBytesHash::Blake3, Algorithm::Blake3),
    ] {
        options.algorithm = hash;
        let created = create_lock_bytes(&[member], &options).unwrap();
        fs::write(dir.path().join("input.jsonl"), json!({
            "version":"hash.v0", "path":path, "bytes_hash":hash_bytes(algorithm, bytes), "size":bytes.len(),
        }).to_string()).unwrap();
        let native = Command::new(env!("CARGO_BIN_EXE_lock"))
            .current_dir(dir.path())
            .args(["input.jsonl", "--created", options.created, "--no-witness"])
            .output()
            .unwrap();
        assert!(native.status.success(), "{native:?}");
        assert_eq!(created.json.as_bytes(), native.stdout);
        fs::write(dir.path().join("lock.json"), &created.json).unwrap();
        let native_verify = || {
            Command::new(env!("CARGO_BIN_EXE_lock"))
                .current_dir(dir.path())
                .args([
                    "verify",
                    "lock.json",
                    "--root",
                    ".",
                    "--json",
                    "--no-witness",
                ])
                .output()
                .unwrap()
        };
        let native = native_verify();
        let portable = verify_lock_bytes(created.json.as_bytes(), &[member]).unwrap();
        assert_eq!(portable.exit_code, 0);
        assert_eq!(portable.json.as_bytes(), native.stdout);
        let absent = verify_lock_bytes(created.json.as_bytes(), &[]).unwrap();
        assert_eq!(absent.exit_code, 1);
        let report: Value = serde_json::from_str(&absent.json).unwrap();
        assert_eq!(report["members"]["failures"][0]["reason"], "MISSING");
        let drift = LockMemberBytes {
            path,
            bytes: b"modified",
        };
        fs::write(dir.path().join(path), drift.bytes).unwrap();
        let native = native_verify();
        let portable = verify_lock_bytes(created.json.as_bytes(), &[drift]).unwrap();
        assert_eq!(portable.exit_code, 1);
        assert_eq!(portable.json.as_bytes(), native.stdout);
        fs::write(dir.path().join(path), bytes).unwrap();
        let extra = LockMemberBytes {
            path: "extra",
            bytes: b"extra",
        };
        assert_eq!(
            verify_lock_bytes(created.json.as_bytes(), &[member, extra])
                .unwrap()
                .exit_code,
            0
        );
        let closed = verify_lock_bytes_with_options(
            created.json.as_bytes(),
            &[member, extra],
            &VerifyLockOptions {
                closed_set: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(closed.exit_code, 1);
        let report: Value = serde_json::from_str(&closed.json).unwrap();
        assert_eq!(report["members"]["failures"][0]["reason"], "EXTRA_MEMBER");
    }
    assert_eq!(
        verify_lock_bytes(b"not JSON", &[member]).unwrap_err().code,
        "E_BAD_LOCKFILE"
    );
    assert!(create_lock_bytes(&[member], &CreateLockOptions::new("")).is_err());
    assert!(
        create_lock_bytes(
            &[member],
            &CreateLockOptions::new("2026-12-09T09:30:00-05:00")
        )
        .is_err()
    );
}
