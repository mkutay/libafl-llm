#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

use libafl_llm::experiment::analyze_experiment;
use serde_json::{Value, json};

fn fixture(directory: &Path) -> (PathBuf, PathBuf) {
    let program = directory.join("lean-fixture.sh");
    fs::write(
        &program,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'Lean fixture_commit\n'; exit 0; fi
printf '[Meta.synthInstance.cache] new: C\n'
case "$(tail -n 1 "$1")" in
  base) printf '[Meta.synthInstance.cache] cached: C\n'; exit 0 ;;
  bad)
    printf 'Probe.lean:%d:0: error: expected rejection\n' "$(wc -l < "$1")"
    printf '[Meta.synthInstance.cache] cached: C\n'
    exit 1 ;;
  bypass) exit 0 ;;
esac
exit 7
"#,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let fixtures = directory.join("fixtures");
    fs::create_dir(&fixtures).unwrap();
    fs::create_dir(fixtures.join("controls")).unwrap();
    let plan = json!({
        "description":"Process fixture, not Lean semantics", "lean_commit":"fixture_commit",
        "upstream":"fixture", "site":"body", "initial":"base",
        "prefix":"set_option trace.Meta.synthInstance.cache true\n", "suffix":"\n",
        "choices":[{"id":"base","body":"base"},{"id":"bad","body":"bad"},{"id":"bypass","body":"bypass"}]
    });
    fs::write(
        fixtures.join("plan.json"),
        serde_json::to_vec(&plan).unwrap(),
    )
    .unwrap();
    fs::write(fixtures.join("controls.json"), serde_json::to_vec(&json!([
        {"id":"accepted", "expected_outcome":"exit_zero", "new_queries":1, "cached_queries":1},
        {"id":"rejected", "expected_outcome":"diagnostic_rejection", "new_queries":1, "cached_queries":1}
    ])).unwrap()).unwrap();
    for (id, body) in [("accepted", "base"), ("rejected", "bad")] {
        fs::write(
            fixtures.join("controls").join(format!("{id}.lean")),
            format!("set_option trace.Meta.synthInstance.cache true\n{body}\n"),
        )
        .unwrap();
    }
    (program, fixtures)
}

fn run(program: &Path, fixtures: &Path, output: &Path, cwd: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_libafl-llm"))
        .args(["experiment", "--lean"])
        .arg(program)
        .arg("--fixtures")
        .arg(fixtures)
        .arg("--output-dir")
        .arg(output)
        .current_dir(cwd)
        .output()
        .unwrap()
}

#[test]
fn cli_runs_a_self_contained_suite_and_offline_analysis_detects_corruption() {
    let temp = tempfile::tempdir().unwrap();
    let (program, fixtures) = fixture(temp.path());
    let output = temp.path().join("runs").join("experiment");
    let result = run(&program, &fixtures, &output, temp.path());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report_file = output.join("report.json");
    let report_bytes = fs::read(&report_file).unwrap();
    let report: Value = serde_json::from_slice(&report_bytes).unwrap();
    assert_eq!(report["checks_passed"], true);
    assert_eq!(report["total_target_executions"], 23); // 3 * (3 main + 2 calibration + 2 oracle) + 2 controls
    assert_eq!(report["unique_main_sources"], 3);
    assert_eq!(report["new_control_sources"], 0);
    assert_eq!(report["unique_sources_across_all_phases"], 5);
    assert_eq!(report["exhaustive_order_analysis"]["orders"], 2);
    let checks = report["trials"]["seed-1"]["consistency_checks"]
        .as_array()
        .unwrap();
    let rejection = checks
        .iter()
        .find(|check| check["parent_outcome"] == "diagnostic_rejection")
        .unwrap();
    assert_eq!(rejection["diagnostics_match"], true);
    assert_eq!(rejection["replay_cached_queries"], 1);
    assert_eq!(rejection["evidence_complete"], true);
    assert_eq!(rejection["passed"], true);
    assert_eq!(
        fs::read_to_string(output.join("feedback-comparison.csv"))
            .unwrap()
            .lines()
            .count(),
        13
    );
    let repeated = run(&program, &fixtures, &output, temp.path());
    assert!(!repeated.status.success());
    assert_eq!(fs::read(&report_file).unwrap(), report_bytes);

    // Reanalysis must work after both the target and the original fixture directory disappear.
    fs::remove_dir_all(fixtures).unwrap();
    fs::remove_file(program).unwrap();
    assert_eq!(analyze_experiment(&output).unwrap(), report);
    assert_eq!(fs::read(&report_file).unwrap(), report_bytes);

    let source = output.join("seed-1/candidate-000.lean");
    let original_source = fs::read(&source).unwrap();
    fs::write(&source, b"changed source").unwrap();
    assert!(
        analyze_experiment(&output)
            .unwrap_err()
            .to_string()
            .contains("hash or size mismatch")
    );
    assert_eq!(fs::read(&report_file).unwrap(), report_bytes);
    fs::write(&source, original_source).unwrap();

    let trial_file = output.join("seed-1/report.json");
    let mut trial: Value = serde_json::from_slice(&fs::read(&trial_file).unwrap()).unwrap();
    trial["runs"][1]["parent_sha256"] = json!("not-a-retained-parent");
    fs::write(
        output.join("seed-1/runs.json"),
        serde_json::to_vec(&trial["runs"]).unwrap(),
    )
    .unwrap();
    fs::write(trial_file, serde_json::to_vec(&trial).unwrap()).unwrap();
    assert!(
        analyze_experiment(&output)
            .unwrap_err()
            .to_string()
            .contains("parent was not previously retained")
    );
    assert_eq!(fs::read(&report_file).unwrap(), report_bytes);
}

#[test]
fn cli_records_failed_predictions_and_returns_a_failure_status() {
    let temp = tempfile::tempdir().unwrap();
    let (program, fixtures) = fixture(temp.path());
    let manifest = fixtures.join("controls.json");
    let mut controls: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    controls[0]["expected_outcome"] = json!("diagnostic_rejection");
    fs::write(manifest, serde_json::to_vec(&controls).unwrap()).unwrap();
    let output = temp.path().join("out");
    let result = run(&program, &fixtures, &output, temp.path());
    assert_eq!(result.status.code(), Some(2));
    let report: Value =
        serde_json::from_slice(&fs::read(output.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["checks_passed"], false);
    assert_eq!(report["controls"][0]["matches_prediction"], false);
    assert_eq!(report["total_target_executions"], 23);
}

#[test]
fn consistency_requires_a_hit_and_checks_diagnostic_agreement() {
    let temp = tempfile::tempdir().unwrap();
    let (program, fixtures) = fixture(temp.path());
    let output = temp.path().join("out");
    assert!(
        run(&program, &fixtures, &output, temp.path())
            .status
            .success()
    );

    let file = output.join("seed-1/report.json");
    let raw = fs::read(&file).unwrap();
    for (stdout, evidence_complete, diagnostics_match) in [
        ("Probe.lean:3:0: error: expected rejection\n", false, true),
        (
            "Probe.lean:3:0: error: different rejection\n[Meta.synthInstance.cache] cached: C\n",
            true,
            false,
        ),
    ] {
        let mut report: Value = serde_json::from_slice(&raw).unwrap();
        let rejection = report["oracle_replays"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|row| row["execution"]["outcome"] == "diagnostic_rejection")
            .unwrap();
        rejection["execution"]["stdout"] = json!(stdout);
        fs::write(&file, serde_json::to_vec(&report).unwrap()).unwrap();
        let analyzed = analyze_experiment(&output).unwrap();
        let checks = analyzed["trials"]["seed-1"]["consistency_checks"]
            .as_array()
            .unwrap();
        let rejection = checks
            .iter()
            .find(|row| row["parent_outcome"] == "diagnostic_rejection")
            .unwrap();
        assert_eq!(rejection["evidence_complete"], evidence_complete);
        assert_eq!(rejection["diagnostics_match"], diagnostics_match);
        assert_eq!(rejection["passed"], false);
        assert_eq!(analyzed["checks_passed"], false);
    }
}
