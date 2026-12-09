//! In-memory creation and verification of native lock.v0 artifacts.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    build_lockfile,
    lockfile::{Classification, Member, MetadataHydration, ProfileEntry, self_hash},
    output::{ArtifactOutput, DomainOutcome, render_lockfile},
    parse_created_timestamp, refusal,
    verify::{
        self, ValidationResult,
        members::{MemberFailure, MembersResult},
    },
};
use cmdrvl_core::hash::{Algorithm, hash_bytes};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LockBytesHash {
    #[default]
    Sha256,
    Blake3,
}

impl From<LockBytesHash> for Algorithm {
    fn from(value: LockBytesHash) -> Self {
        match value {
            LockBytesHash::Sha256 => Self::Sha256,
            LockBytesHash::Blake3 => Self::Blake3,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LockMemberBytes<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone)]
pub struct CreateLockOptions<'a> {
    pub created: &'a str,
    pub algorithm: LockBytesHash,
    pub dataset_id: Option<&'a str>,
    pub as_of: Option<&'a str>,
    pub note: Option<&'a str>,
    pub tool_versions: BTreeMap<String, String>,
    pub profiles: Vec<ProfileEntry>,
}

impl<'a> CreateLockOptions<'a> {
    pub fn new(created: &'a str) -> Self {
        Self {
            created,
            algorithm: LockBytesHash::Sha256,
            dataset_id: None,
            as_of: None,
            note: None,
            tool_versions: BTreeMap::new(),
            profiles: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VerifyLockOptions<'a> {
    pub lockfile_label: &'a str,
    pub root_label: &'a str,
    pub closed_set: bool,
}

impl Default for VerifyLockOptions<'_> {
    fn default() -> Self {
        Self {
            lockfile_label: "lock.json",
            root_label: ".",
            closed_set: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyLockOutput {
    pub exit_code: u8,
    pub json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BytesRefusal {
    pub code: String,
    pub json: String,
}

impl BytesRefusal {
    fn new(json: String) -> Self {
        let value: serde_json::Value = serde_json::from_str(&json).expect("structured refusal");
        let code = value["refusal"]["code"]
            .as_str()
            .expect("refusal code")
            .to_owned();
        Self { code, json }
    }

    fn invalid_create(message: &str) -> Self {
        Self::new(refusal::bad_input_parse(0, message).to_json())
    }
}

pub fn create_lock_bytes(
    members: &[LockMemberBytes<'_>],
    options: &CreateLockOptions<'_>,
) -> Result<ArtifactOutput, BytesRefusal> {
    // Require an explicitly supplied UTC timestamp. The CLI's parser and
    // second-precision canonical rendering still define the bytes written.
    let timestamp = chrono::DateTime::parse_from_rfc3339(options.created).map_err(|error| {
        BytesRefusal::invalid_create(&format!("invalid UTC created timestamp: {error}"))
    })?;
    if timestamp.offset().local_minus_utc() != 0 {
        return Err(BytesRefusal::invalid_create(
            "created timestamp must be in UTC",
        ));
    }
    let created = parse_created_timestamp(options.created)
        .map_err(|error| BytesRefusal::invalid_create(&error))?;
    let members = indexed_members(members)?;
    if members.is_empty() {
        return Err(BytesRefusal::new(refusal::empty().to_json()));
    }
    let mut tool_versions = options.tool_versions.clone();
    tool_versions.insert("lock".to_owned(), env!("CARGO_PKG_VERSION").to_owned());
    let metadata = MetadataHydration {
        dataset_id: options.dataset_id.map(str::to_owned),
        as_of: options.as_of.map(str::to_owned),
        note: options.note.map(str::to_owned),
        profiles: options
            .profiles
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        tool_versions,
    };
    let artifact = build_lockfile(
        Classification {
            member_count: members.len() as u64,
            members: members
                .into_iter()
                .map(|(path, bytes)| Member {
                    path: path.to_owned(),
                    bytes_hash: hash_bytes(options.algorithm.into(), bytes),
                    size: bytes.len() as u64,
                    fingerprint: None,
                })
                .collect(),
            skipped: Vec::new(),
            skipped_count: 0,
            outcome: DomainOutcome::LockCreated,
        },
        metadata,
        created,
    );
    render_lockfile(&artifact).map_err(|error| BytesRefusal::invalid_create(&error.to_string()))
}

pub fn verify_lock_bytes(
    lock_json: &[u8],
    members: &[LockMemberBytes<'_>],
) -> Result<VerifyLockOutput, BytesRefusal> {
    verify_lock_bytes_with_options(lock_json, members, &VerifyLockOptions::default())
}

pub fn verify_lock_bytes_with_options(
    lock_json: &[u8],
    members: &[LockMemberBytes<'_>],
    options: &VerifyLockOptions<'_>,
) -> Result<VerifyLockOutput, BytesRefusal> {
    let text = std::str::from_utf8(lock_json).map_err(|error| {
        BytesRefusal::new(verify::refusal_bad_lockfile_parse(&error.to_string()))
    })?;
    let lock = match verify::validate_lockfile_json(text) {
        ValidationResult::Ok(lock) => lock,
        ValidationResult::Refusal(json) => return Err(BytesRefusal::new(json)),
    };
    let mut supplied = indexed_members(members)?;
    let detail = self_hash::verify_lock_hash_detail(text).map_err(|error| {
        BytesRefusal::new(verify::refusal_bad_lockfile_parse(&error.to_string()))
    })?;
    if !detail.valid {
        return Ok(VerifyLockOutput {
            exit_code: 1,
            json: verify::render_byte_verification(
                "VERIFY_FAILED",
                options.lockfile_label.to_owned(),
                detail,
                None,
            ),
        });
    }
    let expected = lock["members"].as_array().expect("validated lock members");
    let mut failures = Vec::new();
    let mut verified = 0;
    for member in expected {
        let path = member["path"].as_str().expect("validated path");
        let expected_hash = member["bytes_hash"]
            .as_str()
            .expect("validated member hash");
        let size = member["size"].as_u64().expect("validated size");
        let mut failure = MemberFailure {
            path: path.to_owned(),
            reason: "MISSING".to_owned(),
            expected: Some(expected_hash.to_owned()),
            actual: None,
            expected_size: Some(size),
            actual_size: None,
        };
        if let Some(bytes) = supplied.remove(path) {
            failure.actual_size = Some(bytes.len() as u64);
            if bytes.len() as u64 != size {
                failure.reason = "SIZE_MISMATCH".to_owned();
            } else {
                let algorithm = if expected_hash.starts_with("sha256:") {
                    Algorithm::Sha256
                } else {
                    Algorithm::Blake3
                };
                let actual = hash_bytes(algorithm, bytes);
                if actual == expected_hash {
                    verified += 1;
                    continue;
                }
                failure.reason = "HASH_MISMATCH".to_owned();
                failure.actual = Some(actual);
            }
        }
        failures.push(failure);
    }
    let extras = if options.closed_set {
        supplied.len()
    } else {
        0
    };
    if options.closed_set {
        failures.extend(supplied.into_iter().map(|(path, bytes)| MemberFailure {
            path: path.to_owned(),
            reason: "EXTRA_MEMBER".to_owned(),
            expected: None,
            actual: None,
            expected_size: None,
            actual_size: Some(bytes.len() as u64),
        }));
    }
    let result = MembersResult {
        root: options.root_label.to_owned(),
        checked: expected.len() + extras,
        verified,
        failed: failures.len(),
        failures,
        skipped: 0,
        skips: Vec::new(),
    };
    let (outcome, exit_code) = verify::members::members_outcome(&result, false);
    Ok(VerifyLockOutput {
        exit_code,
        json: verify::render_byte_verification(
            outcome,
            options.lockfile_label.to_owned(),
            detail,
            Some(serde_json::to_value(result).expect("serializable member results")),
        ),
    })
}

fn indexed_members<'a>(
    members: &[LockMemberBytes<'a>],
) -> Result<BTreeMap<&'a str, &'a [u8]>, BytesRefusal> {
    let mut indexed = BTreeMap::new();
    for (index, member) in members.iter().enumerate() {
        verify::validate_member_path(member.path, index).map_err(BytesRefusal::new)?;
        if indexed.insert(member.path, member.bytes).is_some() {
            return Err(BytesRefusal::new(verify::refusal_bad_lockfile_duplicate(
                index,
                member.path,
            )));
        }
    }
    Ok(indexed)
}
