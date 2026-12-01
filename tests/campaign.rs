#![cfg(unix)]

use libafl_llm::campaign::run_campaign;
use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

fn write_plan(path: &std::path::Path) {
    let plan = serde_json::json!({
        "description":"Process fixture for testing LibAFL wiring, not Lean semantics",
        "lean_commit":"fixture_commit", "upstream":"fixture", "site":"body",
        "prefix":"-- α → β\nset_option trace.Meta.synthInstance.cache true\n",
        "suffix":"\n", "initial":"base",
        "choices":[{"id":"base","body":"base"},{"id":"bad","body":"bad"},{"id":"bypass","body":"bypass"}]
    });
    fs::write(path, serde_json::to_vec(&plan).unwrap()).unwrap();
}

#[test]
fn loop_retains_rejected_novel_activity_and_preserves_the_local_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let program = temp.path().join("fixture.sh");
    let output = temp.path().join("out");
    let journal_path = format!(
        "'{}'",
        output
            .join("runs.json")
            .to_string_lossy()
            .replace('\'', "'\\''")
    );
    fs::write(
        &program,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'Lean fixture_commit\n'; exit 0; fi
if [ -f {journal_path} ] && grep -q '"retained": null' {journal_path}; then
  printf 'previous admission decision was not persisted\n' >&2
  exit 7
fi
printf '[Meta.synthInstance.cache] new: C\n'
case "$(tail -n 1 "$1")" in
  base) printf '[Meta.synthInstance.cache] cached: C\n'; exit 0 ;;
  bad) printf '[Meta.synthInstance.cache] new: D\nerror: deliberately rejected\n'; exit 1 ;;
  bypass) exit 0 ;;
esac
exit 7
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let plan = temp.path().join("plan.json");
    write_plan(&plan);
    let report = run_campaign(&program, &plan, &output, 3, 1, Duration::from_secs(5)).unwrap();
    assert_eq!(report["main_executions"], 3);
    assert_eq!(report["corpus_size"], 2);
    assert_eq!(report["mutator_skips"], 1);
    assert_eq!(report["total_target_executions"], 6);
    assert_eq!(report["oracle_executions"], 1);
    assert_eq!(report["catalog_exhausted"], true);
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join("runs.json")).unwrap()).unwrap();
    assert_eq!(journal, report["runs"]);
    let runs = report["runs"].as_array().unwrap();
    let bad = runs.iter().find(|r| r["choice"] == "bad").unwrap();
    assert_eq!(bad["execution"]["outcome"], "diagnostic_rejection");
    assert_eq!(bad["retained"], true);
    assert_eq!(
        runs.iter().find(|r| r["choice"] == "bypass").unwrap()["retained"],
        false
    );
    for run in runs {
        let source = fs::read_to_string(output.join(run["source_file"].as_str().unwrap())).unwrap();
        assert!(source.starts_with("-- α → β\nset_option trace.Meta.synthInstance.cache true\n"));
        assert!(source.ends_with('\n'));
        if !run["parent_sha256"].is_null() {
            assert!(runs.iter().any(|parent| parent["retained"] == true
                && parent["execution"]["source_sha256"] == run["parent_sha256"]));
        }
    }
    assert_eq!(report["oracle_replays"].as_array().unwrap().len(), 1);
}

#[test]
fn refuses_to_search_without_a_calibrated_signal() {
    let temp = tempfile::tempdir().unwrap();
    let program = temp.path().join("fixture.sh");
    fs::write(
        &program,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf 'fixture_commit\\n'; fi\nexit 0\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let plan = temp.path().join("plan.json");
    write_plan(&plan);
    let output = temp.path().join("out");
    assert!(run_campaign(&program, &plan, &output, 3, 1, Duration::from_secs(5)).is_err());
    assert!(output.join("calibration.json").exists());
    assert!(!output.join("report.json").exists());
}

#[test]
fn rejects_empty_revision_and_failed_version_probe_before_creating_a_run() {
    let temp = tempfile::tempdir().unwrap();
    let program = temp.path().join("fixture.sh");
    fs::write(&program, "#!/bin/sh\nprintf 'fixture_commit\\n'\nexit 1\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let plan_file = temp.path().join("plan.json");
    write_plan(&plan_file);
    let output = temp.path().join("out");
    assert!(run_campaign(&program, &plan_file, &output, 3, 1, Duration::from_secs(5)).is_err());
    assert!(!output.exists());
    let mut plan: serde_json::Value =
        serde_json::from_slice(&fs::read(&plan_file).unwrap()).unwrap();
    plan["lean_commit"] = serde_json::json!("");
    fs::write(&plan_file, serde_json::to_vec(&plan).unwrap()).unwrap();
    assert!(run_campaign(&program, &plan_file, &output, 3, 1, Duration::from_secs(5)).is_err());
    assert!(!output.exists());
}
