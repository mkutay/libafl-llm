use libafl_llm::arena::study::{self, Input, Options};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

fn script(root: &Path, name: &str, body: &str) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}
fn fixture(root: &Path) -> (PathBuf, PathBuf) {
    let lean = script(
        root,
        "lean",
        "printf 'Lean 611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9\\n'",
    );
    script(
        root,
        "leanchecker",
        "if grep -q BAD input.ndjson; then printf 'Lean default kernel rejects the solution:\\n'; exit 1; fi\nprintf 'Lean default kernel accepts the solution\\n'",
    );
    script(
        root,
        "con-leche",
        "if grep -q BAD input.ndjson; then printf 'con-leche: invalid: fixture\\n' >&2; exit 1; fi\nprintf 'con-leche: accepted 1 declarations\\n'",
    );
    let nanoda = script(
        root,
        "nanoda",
        r#"if [ "$1" = --version ]; then printf 'nanoda 7aa17cf6d5aca6a298db935f5a317076db2d1e25\n'; exit 0; fi
printf 'NANODA_PROBE parsed\n'
if grep -q BAD input.ndjson; then printf 'NANODA_PROBE checking_panic\n'; exit 20; fi
printf 'NANODA_PROBE accepted\n'"#,
    );
    (lean, nanoda)
}
fn cases() -> Vec<Input> {
    vec![
        Input {
            id: "seed".into(),
            family: "seed".into(),
            target: "fixture".into(),
            bytes: b"GOOD".to_vec(),
            expected: Some("accept".into()),
            origin: json!({"kind":"synthetic_process_fixture"}),
        },
        Input {
            id: "mutant".into(),
            family: "mutation".into(),
            target: "fixture".into(),
            bytes: b"BAD".to_vec(),
            expected: None,
            origin: json!({"parent":"seed"}),
        },
    ]
}

#[test]
fn unknown_mutant_rejection_is_an_observation_and_cannot_become_a_success_prediction() {
    let root = tempfile::tempdir().unwrap();
    let (lean, nanoda) = fixture(root.path());
    let out = root.path().join("study");
    let report = study::run(
        &lean,
        &nanoda,
        &out,
        &cases(),
        Options {
            repeats: 2,
            timeout: Duration::from_secs(1),
            profiles: false,
        },
        json!({"fixture":true}),
    )
    .unwrap();
    assert_eq!(report["checks_passed"], true);
    assert_eq!(report["checker_executions"], 12);
    assert_eq!(report["unknown_expectation_cases"], 1);
    assert_eq!(report["counts"]["nanoda"]["checking_panic"], 2);
    let rows = report["comparisons"].as_array().unwrap();
    assert!(
        rows.iter()
            .filter(|r| r["case"] == "mutant")
            .all(|r| r["expected"].is_null())
    );
    let before = fs::read(out.join("report.json")).unwrap();
    study::analyze(&out).unwrap();
    assert_eq!(before, fs::read(out.join("report.json")).unwrap());
    let index_path = out.join("index.json");
    let original = fs::read(&index_path).unwrap();
    let mut index: Vec<Value> = serde_json::from_slice(&original).unwrap();
    index.pop();
    fs::write(&index_path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert!(study::analyze(&out).is_err());
    fs::write(index_path, original).unwrap();
    fs::write(out.join("cases/seed/input.ndjson"), "changed").unwrap();
    assert!(study::analyze(&out).is_err());
}

#[test]
fn wrong_calibration_prediction_and_modified_configs_remain_visible() {
    let root = tempfile::tempdir().unwrap();
    let (lean, nanoda) = fixture(root.path());
    let out = root.path().join("study");
    let mut inputs = cases();
    inputs[1].expected = Some("accept".into());
    let report = study::run(
        &lean,
        &nanoda,
        &out,
        &inputs,
        Options {
            repeats: 1,
            timeout: Duration::from_secs(1),
            profiles: false,
        },
        Value::Null,
    )
    .unwrap();
    assert_eq!(report["checks_passed"], false);
    fs::write(out.join("cases/seed/nanoda.json"), "{}").unwrap();
    assert!(study::analyze(&out).is_err());
}

#[test]
fn requested_but_missing_profiles_fail_calibration_without_inventing_coverage() {
    let root = tempfile::tempdir().unwrap();
    let (lean, nanoda) = fixture(root.path());
    let report = study::run(
        &lean,
        &nanoda,
        &root.path().join("study"),
        &cases(),
        Options {
            repeats: 2,
            timeout: Duration::from_secs(1),
            profiles: true,
        },
        Value::Null,
    )
    .unwrap();
    assert_eq!(report["checks_passed"], false);
    assert_eq!(report["missing_profiles"], 4);
    assert_eq!(report["native_coverage_measured"], false);
}

#[test]
fn acceptance_disagreement_is_flagged_for_triage_with_unknown_expectations() {
    let root = tempfile::tempdir().unwrap();
    let (lean, nanoda) = fixture(root.path());
    script(
        root.path(),
        "con-leche",
        "printf 'con-leche: accepted 1 declarations\\n'",
    );
    let report = study::run(
        &lean,
        &nanoda,
        &root.path().join("study"),
        &cases(),
        Options {
            repeats: 2,
            timeout: Duration::from_secs(1),
            profiles: false,
        },
        Value::Null,
    )
    .unwrap();
    assert_eq!(report["accept_refuse_disagreements"], 2);
    let rows = report["comparisons"].as_array().unwrap();
    assert!(rows.iter().filter(|r| r["case"] == "mutant").all(|r| {
        r["triage_required"] == true
            && r["semantic_accept_reject_disagreement"] == true
            && r["prediction_matches"].is_null()
    }));
}

#[test]
fn bound_profiles_and_observations_fail_offline_verification_when_changed() {
    let root = tempfile::tempdir().unwrap();
    let (lean, _) = fixture(root.path());
    let nanoda = script(
        root.path(),
        "nanoda",
        r#"if [ "$1" = --version ]; then printf 'nanoda 7aa17cf6d5aca6a298db935f5a317076db2d1e25\n'; exit 0; fi
printf 'profile' > "$LLVM_PROFILE_FILE"
printf 'NANODA_PROBE parsed\n'
if grep -q BAD input.ndjson; then printf 'NANODA_PROBE checking_panic\n'; exit 20; fi
printf 'NANODA_PROBE accepted\n'"#,
    );
    let out = root.path().join("study");
    let report = study::run(
        &lean,
        &nanoda,
        &out,
        &cases(),
        Options {
            repeats: 1,
            timeout: Duration::from_secs(1),
            profiles: true,
        },
        Value::Null,
    )
    .unwrap();
    assert_eq!(report["checks_passed"], true);
    assert_eq!(report["missing_profiles"], 0);
    let profile = out.join("cases/seed/profile-1.profraw");
    fs::write(&profile, b"changed").unwrap();
    assert!(
        study::analyze(&out)
            .unwrap_err()
            .to_string()
            .contains("profile")
    );
    fs::write(&profile, b"profile").unwrap();
    assert_eq!(study::analyze(&out).unwrap()["checks_passed"], true);
    fs::write(out.join("observations/seed-official-1.json"), b"{}").unwrap();
    assert!(
        study::analyze(&out)
            .unwrap_err()
            .to_string()
            .contains("changed study observation")
    );
}
