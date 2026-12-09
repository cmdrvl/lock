#![forbid(unsafe_code)]

use chrono::{DateTime, SecondsFormat, Utc};

#[cfg(feature = "cli")]
pub mod cli;
#[cfg(feature = "cli")]
pub mod doctor;
pub mod input;
pub mod lockfile;
pub mod output;
mod portable;
pub use portable::{
    BytesRefusal, CreateLockOptions, LockBytesHash, LockMemberBytes, VerifyLockOptions,
    VerifyLockOutput, create_lock_bytes, verify_lock_bytes, verify_lock_bytes_with_options,
};
pub mod refusal;
pub mod verify;
#[cfg(feature = "cli")]
pub mod witness;

#[cfg(feature = "cli")]
pub fn run() -> u8 {
    cli::run()
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(feature = "cli")]
struct OrchestrationOutput {
    outcome: output::DomainOutcome,
    payload_json: String,
}

#[cfg(feature = "cli")]
pub fn run_lock(cli: &cli::Cli) -> u8 {
    let (orchestrated, input_hash, input_bytes) =
        match input::read_jsonl_with_source(cli.input.as_deref()) {
            Ok(read) => (
                orchestrate_from_read_result(cli, read.result),
                Some(read.source.source_hash),
                Some(read.source.source_bytes),
            ),
            Err(error) => {
                let input_hash = error
                    .source
                    .as_ref()
                    .map(|source| source.source_hash.clone());
                let input_bytes = error.source.as_ref().map(|source| source.source_bytes);

                let orchestrated = match error.error {
                    input::InputError::Parse(detail) => {
                        refusal_output(refusal::bad_input_parse(detail.line, &detail.error))
                    }
                    input::InputError::Io(io_error) => {
                        refusal_output(refusal::bad_input_parse(0, &io_error.to_string()))
                    }
                };

                (orchestrated, input_hash, input_bytes)
            }
        };

    if let Some(ref output_path) = cli.output {
        if let Err(e) = std::fs::write(output_path, &orchestrated.payload_json) {
            eprintln!(
                "lock: error: failed to write output file '{}': {e}",
                output_path.display()
            );
            return 2;
        }
    } else {
        print!("{}", orchestrated.payload_json);
    }

    // Append witness record unless --no-witness.
    if !cli.no_witness {
        let input_path = cli
            .input
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "stdin".to_string());

        let outcome_str = match orchestrated.outcome {
            output::DomainOutcome::LockCreated => "LOCK_CREATED",
            output::DomainOutcome::LockPartial => "LOCK_PARTIAL",
            output::DomainOutcome::Refusal => "REFUSAL",
        };

        let params = serde_json::json!({
            "dataset_id": cli.dataset_id,
            "as_of": cli.as_of,
            "created": cli.created,
            "note": cli.note,
        });

        let inputs =
            serde_json::json!([{ "path": input_path, "hash": input_hash, "bytes": input_bytes }]);

        witness::append_witness_record(
            outcome_str,
            orchestrated.outcome.exit_code(),
            orchestrated.payload_json.as_bytes(),
            params,
            inputs,
        );
    }

    orchestrated.outcome.exit_code()
}

#[cfg(feature = "cli")]
fn orchestrate_from_read_result(
    cli: &cli::Cli,
    read_result: input::ReadResult,
) -> OrchestrationOutput {
    let input::ReadResult::Records(records) = read_result else {
        return refusal_output(refusal::empty());
    };

    if let Err(error) = input::validate_records(&records) {
        return match error {
            input::ValidationError::BadVersion(detail) => {
                let version = detail.version.as_deref().unwrap_or("<missing>");
                refusal_output(refusal::bad_input_version(detail.line, version))
            }
            input::ValidationError::MissingHash(detail) => {
                refusal_output(refusal::missing_hash(detail.count, detail.sample_paths))
            }
        };
    }

    let classification = match lockfile::classify_records(&records) {
        Ok(classification) => classification,
        Err(error) => {
            let (line, message) = match error {
                lockfile::ClassificationError::MissingPath { line_number } => {
                    (line_number, "missing path/relative_path")
                }
                lockfile::ClassificationError::MissingBytesHash { line_number } => {
                    (line_number, "missing bytes_hash")
                }
                lockfile::ClassificationError::MissingSize { line_number } => {
                    (line_number, "missing size")
                }
            };
            return refusal_output(refusal::bad_input_parse(line, message));
        }
    };

    let metadata = lockfile::hydrate_metadata(
        &records,
        env!("CARGO_PKG_VERSION"),
        cli.dataset_id.as_deref(),
        cli.as_of.as_deref(),
        cli.note.as_deref(),
    );

    let created = match resolve_created_timestamp(cli.created.as_deref()) {
        Ok(created) => created,
        Err(message) => return refusal_output(refusal::bad_input_parse(0, &message)),
    };

    let lockfile = build_lockfile(classification, metadata, created);
    match output::render_lockfile(&lockfile) {
        Ok(artifact) => OrchestrationOutput {
            outcome: artifact.outcome,
            payload_json: artifact.json,
        },
        Err(error) => refusal_output(refusal::bad_input_parse(0, &error.to_string())),
    }
}

fn build_lockfile(
    classification: lockfile::Classification,
    metadata: lockfile::MetadataHydration,
    created: String,
) -> lockfile::Lockfile {
    let mut lockfile = lockfile::Lockfile {
        version: refusal::LOCK_VERSION.to_owned(),
        lock_hash: String::new(),
        lock_hash_scheme: lockfile::self_hash::EXACT_SCHEME.to_owned(),
        dataset_id: metadata.dataset_id,
        as_of: metadata.as_of,
        note: metadata.note,
        created,
        tool_versions: metadata.tool_versions,
        profiles: metadata.profiles,
        skipped: classification.skipped,
        members: classification.members,
        skipped_count: classification.skipped_count,
        member_count: classification.member_count,
    };

    lockfile.lock_hash = lockfile::self_hash::compute_lock_hash(&lockfile);
    lockfile
}

#[cfg(feature = "cli")]
fn refusal_output(envelope: refusal::RefusalEnvelope) -> OrchestrationOutput {
    OrchestrationOutput {
        outcome: output::DomainOutcome::Refusal,
        payload_json: envelope.to_json(),
    }
}

fn parse_created_timestamp(value: &str) -> Result<String, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| {
            timestamp
                .with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Secs, true)
        })
        .map_err(|error| format!("invalid --created timestamp: expected RFC3339: {error}"))
}

#[cfg(feature = "cli")]
fn resolve_created_timestamp(value: Option<&str>) -> Result<String, String> {
    if let Some(value) = value {
        return parse_created_timestamp(value);
    }

    if let Ok(value) = std::env::var("SOURCE_DATE_EPOCH") {
        let seconds = value.parse::<i64>().map_err(|error| {
            format!("invalid SOURCE_DATE_EPOCH: expected Unix seconds: {error}")
        })?;
        let timestamp = DateTime::<Utc>::from_timestamp(seconds, 0)
            .ok_or_else(|| "invalid SOURCE_DATE_EPOCH: timestamp is out of range".to_string())?;
        return Ok(timestamp.to_rfc3339_opts(SecondsFormat::Secs, true));
    }

    Ok(Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true))
}

#[cfg(all(test, feature = "cli"))]
mod tests {
    use std::{fs, path::Path, path::PathBuf};

    use serde_json::json;
    use tempfile::TempDir;

    use super::{orchestrate_from_read_result, output, run_lock};
    use crate::{cli, input, witness::TestWitnessEnvGuard};

    fn make_cli() -> cli::Cli {
        cli::Cli {
            command: None,
            input: None,
            dataset_id: Some("dataset-a".to_owned()),
            as_of: Some("2026-02-24T00:00:00Z".to_owned()),
            created: Some("2026-02-24T00:00:00Z".to_owned()),
            json: false,
            note: Some("note".to_owned()),
            output: None,
            no_witness: false,
            describe: false,
            schema: false,
            robot_triage: false,
        }
    }

    #[test]
    fn orchestration_maps_empty_input_to_refusal() {
        let cli = make_cli();

        let output = orchestrate_from_read_result(&cli, input::ReadResult::Empty);

        assert_eq!(output.outcome, output::DomainOutcome::Refusal);
        let parsed: serde_json::Value =
            serde_json::from_str(&output.payload_json).expect("valid JSON");
        assert_eq!(parsed["outcome"], "REFUSAL");
        assert_eq!(parsed["refusal"]["code"], "E_EMPTY");
    }

    #[test]
    fn orchestration_maps_missing_hash_to_refusal() {
        let cli = make_cli();
        let records = vec![input::InputRecord {
            line_number: 1,
            value: json!({
                "version": "hash.v0",
                "relative_path": "a.csv"
            }),
        }];

        let output = orchestrate_from_read_result(&cli, input::ReadResult::Records(records));

        assert_eq!(output.outcome, output::DomainOutcome::Refusal);
        let parsed: serde_json::Value =
            serde_json::from_str(&output.payload_json).expect("valid JSON");
        assert_eq!(parsed["refusal"]["code"], "E_MISSING_HASH");
    }

    #[test]
    fn orchestration_maps_skipped_records_to_lock_partial() {
        let cli = make_cli();
        let records = vec![
            input::InputRecord {
                line_number: 1,
                value: json!({
                    "version": "hash.v0",
                    "relative_path": "a.csv",
                    "bytes_hash": "sha256:aaaa",
                    "size": 1
                }),
            },
            input::InputRecord {
                line_number: 2,
                value: json!({
                    "version": "hash.v0",
                    "_skipped": true,
                    "relative_path": "b.csv",
                    "_warnings": []
                }),
            },
        ];

        let output = orchestrate_from_read_result(&cli, input::ReadResult::Records(records));

        assert_eq!(output.outcome, output::DomainOutcome::LockPartial);
        let parsed: serde_json::Value =
            serde_json::from_str(&output.payload_json).expect("valid JSON");
        assert_eq!(parsed["skipped_count"], 1);
        assert_eq!(parsed["member_count"], 1);
    }

    #[test]
    fn orchestration_maps_complete_records_to_lock_created() {
        let cli = make_cli();
        let records = vec![input::InputRecord {
            line_number: 1,
            value: json!({
                "version": "hash.v0",
                "relative_path": "a.csv",
                "bytes_hash": "sha256:aaaa",
                "size": 1,
                "tool_versions": { "hash": "0.1.0" }
            }),
        }];

        let output = orchestrate_from_read_result(&cli, input::ReadResult::Records(records));

        assert_eq!(output.outcome, output::DomainOutcome::LockCreated);
        let parsed: serde_json::Value =
            serde_json::from_str(&output.payload_json).expect("valid JSON");
        assert_eq!(parsed["skipped_count"], 0);
        assert_eq!(parsed["member_count"], 1);
        assert_eq!(parsed["version"], "lock.v0");
    }

    #[test]
    fn run_lock_output_flag_writes_to_file() {
        let (_input_dir, input_path) = write_input_file(concat!(
            r#"{"version":"hash.v0","relative_path":"a.csv","bytes_hash":"sha256:aaaa","size":1,"tool_versions":{"hash":"0.1.0"}}"#,
            "\n"
        ));
        let out_dir = tempfile::tempdir().expect("create temp dir");
        let out_path = out_dir.path().join("test.lock.json");
        let ledger_dir = tempfile::tempdir().expect("create temp dir");
        let ledger_path = ledger_dir.path().join("witness.jsonl");
        let _guard = TestWitnessEnvGuard::set(ledger_path.display().to_string());

        let mut cli = make_file_cli(input_path, true);
        cli.output = Some(out_path.clone());

        let code = run_lock(&cli);

        assert_eq!(code, 0);
        let contents = fs::read_to_string(&out_path).expect("read output file");
        let parsed: serde_json::Value = serde_json::from_str(&contents).expect("valid JSON");
        assert_eq!(parsed["version"], "lock.v0");
        assert_eq!(parsed["member_count"], 1);
    }

    #[test]
    fn run_lock_returns_refusal_for_missing_input_file() {
        let ledger_dir = tempfile::tempdir().expect("create temp dir");
        let ledger_path = ledger_dir.path().join("witness.jsonl");
        let _guard = TestWitnessEnvGuard::set(ledger_path.display().to_string());
        let mut cli = make_cli();
        cli.input = Some("does-not-exist.jsonl".into());

        let code = run_lock(&cli);

        assert_eq!(code, 2);
    }

    #[test]
    fn run_lock_invalid_raw_input_writes_actionable_refusal() {
        let input_dir = tempfile::tempdir().expect("create temp dir");
        let input_path = input_dir.path().join("artifact.pdf");
        fs::write(&input_path, "not jsonl").expect("write raw artifact");

        let output_dir = tempfile::tempdir().expect("create temp dir");
        let output_path = output_dir.path().join("refusal.json");

        let mut cli = make_file_cli(input_path, true);
        cli.output = Some(output_path.clone());

        let code = run_lock(&cli);

        assert_eq!(code, 2);
        let refusal_json = fs::read_to_string(output_path).expect("read refusal output");
        let parsed: serde_json::Value = serde_json::from_str(&refusal_json).expect("valid JSON");
        assert_eq!(parsed["outcome"], "REFUSAL");
        assert_eq!(parsed["refusal"]["code"], "E_BAD_INPUT");
        assert_eq!(
            parsed["refusal"]["detail"]["standalone_alternative"],
            "pack seal <artifact-or-lockfile> --output <evidence-dir>"
        );
        assert_eq!(
            parsed["refusal"]["next_command"],
            r#"vacuum <path> | hashbytes | lock --dataset-id "<dataset>" > dataset.lock.json"#
        );
    }

    #[test]
    fn run_lock_appends_witness_for_lock_created_by_default() {
        let input_jsonl = concat!(
            r#"{"version":"hash.v0","relative_path":"a.csv","bytes_hash":"sha256:aaaa","size":1,"tool_versions":{"hash":"0.1.0"}}"#,
            "\n"
        );
        let (_input_dir, input_path) = write_input_file(input_jsonl);
        let ledger_dir = tempfile::tempdir().expect("create temp dir");
        let ledger_path = ledger_dir.path().join("witness.jsonl");
        let _guard = TestWitnessEnvGuard::set(ledger_path.display().to_string());

        let code = run_lock(&make_file_cli(input_path, false));

        assert_eq!(code, 0);
        let record = read_single_witness_record(&ledger_path);
        assert_eq!(record["outcome"], "LOCK_CREATED");
        assert_eq!(record["exit_code"], 0);
        assert_eq!(
            record["inputs"][0]["hash"],
            format!("blake3:{}", blake3::hash(input_jsonl.as_bytes()).to_hex())
        );
        assert_eq!(record["inputs"][0]["bytes"], input_jsonl.len() as u64);
    }

    #[test]
    fn run_lock_appends_witness_for_lock_partial_by_default() {
        let (_input_dir, input_path) = write_input_file(concat!(
            r#"{"version":"hash.v0","relative_path":"a.csv","bytes_hash":"sha256:aaaa","size":1,"tool_versions":{"hash":"0.1.0"}}"#,
            "\n",
            r#"{"version":"hash.v0","_skipped":true,"relative_path":"b.csv","_warnings":[]}"#,
            "\n"
        ));
        let ledger_dir = tempfile::tempdir().expect("create temp dir");
        let ledger_path = ledger_dir.path().join("witness.jsonl");
        let _guard = TestWitnessEnvGuard::set(ledger_path.display().to_string());

        let code = run_lock(&make_file_cli(input_path, false));

        assert_eq!(code, 1);
        let record = read_single_witness_record(&ledger_path);
        assert_eq!(record["outcome"], "LOCK_PARTIAL");
        assert_eq!(record["exit_code"], 1);
    }

    #[test]
    fn run_lock_appends_witness_for_refusal_by_default() {
        let (_input_dir, input_path) = write_input_file(concat!(
            r#"{"version":"hash.v0","relative_path":"a.csv","size":1}"#,
            "\n"
        ));
        let ledger_dir = tempfile::tempdir().expect("create temp dir");
        let ledger_path = ledger_dir.path().join("witness.jsonl");
        let _guard = TestWitnessEnvGuard::set(ledger_path.display().to_string());

        let code = run_lock(&make_file_cli(input_path, false));

        assert_eq!(code, 2);
        let record = read_single_witness_record(&ledger_path);
        assert_eq!(record["outcome"], "REFUSAL");
        assert_eq!(record["exit_code"], 2);
        assert!(record["inputs"][0]["hash"].as_str().is_some());
    }

    #[test]
    fn run_lock_no_witness_suppresses_append() {
        let (_input_dir, input_path) = write_input_file(concat!(
            r#"{"version":"hash.v0","relative_path":"a.csv","bytes_hash":"sha256:aaaa","size":1}"#,
            "\n"
        ));
        let ledger_dir = tempfile::tempdir().expect("create temp dir");
        let ledger_path = ledger_dir.path().join("witness.jsonl");
        let _guard = TestWitnessEnvGuard::set(ledger_path.display().to_string());

        let code = run_lock(&make_file_cli(input_path, true));

        assert_eq!(code, 0);
        assert!(!ledger_path.exists());
    }

    #[test]
    fn run_lock_keeps_exit_semantics_when_witness_append_fails() {
        let (_input_dir, input_path) = write_input_file(concat!(
            r#"{"version":"hash.v0","relative_path":"a.csv","bytes_hash":"sha256:aaaa","size":1}"#,
            "\n"
        ));
        let _guard = TestWitnessEnvGuard::set("/dev/null/witness.jsonl");

        let code = run_lock(&make_file_cli(input_path, false));

        assert_eq!(code, 0);
    }

    fn make_file_cli(input: PathBuf, no_witness: bool) -> cli::Cli {
        let mut cli = make_cli();
        cli.input = Some(input);
        cli.no_witness = no_witness;
        cli
    }

    fn write_input_file(contents: &str) -> (TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("input.jsonl");
        fs::write(&path, contents).expect("write input file");
        (dir, path)
    }

    fn read_single_witness_record(path: &Path) -> serde_json::Value {
        let content = fs::read_to_string(path).expect("read witness ledger");
        let mut lines = content.lines();
        let line = lines.next().expect("witness record must exist");
        assert!(
            lines.next().is_none(),
            "expected exactly one witness record"
        );
        serde_json::from_str(line).expect("parse witness record")
    }
}
