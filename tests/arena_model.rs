use libafl_llm::arena::{
    model,
    study::{self, Input, Options},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};

fn script(root: &Path, name: &str, body: &str) {
    let path = root.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn model_requests_are_accounted_for_and_distinct_scoped_edits_replay() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    script(
        dir,
        "lean",
        "printf 'Lean 611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9\\n'",
    );
    script(
        dir,
        "leanchecker",
        "printf 'Lean default kernel accepts the solution\\n'",
    );
    script(
        dir,
        "con-leche",
        "printf 'con-leche: accepted 1 declarations\\n'",
    );
    script(
        dir,
        "nanoda",
        "if [ \"$1\" = --version ]; then printf 'nanoda 7aa17cf6d5aca6a298db935f5a317076db2d1e25\\n'; else printf 'NANODA_PROBE parsed\\nNANODA_PROBE accepted\\n'; fi",
    );
    script(
        dir,
        "curl",
        r#"
case "$*" in
  */api/tags*) printf '%s' '{"models":[{"name":"gemma4:12b-it-q4_K_M","digest":"fixture-digest"}]}' ;;
  */api/version*) printf '%s' '{"version":"fixture"}' ;;
  */api/generate*)
    n=0; [ ! -f "$MODEL_TEST_DIR/count" ] || n=$(cat "$MODEL_TEST_DIR/count")
    n=$((n + 1)); printf '%s' "$n" > "$MODEL_TEST_DIR/count"
    case "$n" in
      1|2) printf '%s' '{"done":true,"response":"{\"beta\":{\"original\":true}}"}' ;;
      3) printf '%s' '{"done":true,"response":"{\"bvar\":9}"}' ;;
      4) printf '%s' '{"done":true,"response":"{\"original\":true}"}' ;;
      5) printf '%s' '{"done":true,"response":"not JSON"}' ;;
      6) printf '%s' 'timeout' >&2; exit 28 ;;
    esac ;;
esac
"#,
    );
    let rows = [
        json!({"meta":{"format":{"version":"3.1.0"}}}),
        json!({"il":1,"succ":0}),
        json!({"ie":0,"sort":1}),
        json!({"ie":1,"bvar":0}),
        json!({"ie":2,"forallE":{"name":0,"type":0,"body":0,"binderInfo":"default"}}),
        json!({"ie":3,"lam":{"name":0,"type":0,"body":1,"binderInfo":"default"}}),
        json!({"def":{"name":0,"type":2,"value":3}}),
    ];
    let seed = rows
        .iter()
        .map(|r| format!("{r}\n"))
        .collect::<String>()
        .into_bytes();
    let baseline = dir.join("baseline");
    let options = Options {
        repeats: 1,
        timeout: Duration::from_secs(2),
        profiles: false,
    };
    study::run(
        &dir.join("lean"),
        &dir.join("nanoda"),
        &baseline,
        &[Input {
            id: "seed".into(),
            family: "seed".into(),
            target: "fixture".into(),
            bytes: seed,
            expected: Some("accept".into()),
            origin: json!({"kind":"fixture"}),
        }],
        options,
        json!({"study":"test_calibration"}),
    )
    .unwrap();
    let plan = dir.join("model-plan.json");
    model::write_plan(&baseline, 1, 3, model::DEFAULT_MODEL, 10, &plan).unwrap();
    let frozen: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
    let requests = frozen["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 6);
    assert_eq!(requests[0]["condition"], "minimal");
    assert_eq!(requests[1]["condition"], "typed");
    assert_eq!(requests[2]["condition"], "typed");
    assert_eq!(requests[0]["format_schema"], requests[1]["format_schema"]);
    assert!(
        !requests[0]["prompt"]
            .as_str()
            .unwrap()
            .contains("Additional local expected type")
    );
    assert!(
        requests[1]["prompt"]
            .as_str()
            .unwrap()
            .contains("Additional local expected type")
    );
    let samples = dir.join("samples");
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let output = Command::new(env!("CARGO_BIN_EXE_libafl-llm"))
        .args(["arena", "model-sample", "--baseline"])
        .arg(&baseline)
        .arg("--plan")
        .arg(&plan)
        .arg("--output-dir")
        .arg(&samples)
        .env("PATH", path)
        .env("MODEL_TEST_DIR", dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let checked = dir.join("checked");
    let report = model::evaluate(
        &baseline,
        &plan,
        &samples,
        &dir.join("lean"),
        &dir.join("nanoda"),
        &checked,
        options,
    )
    .unwrap();
    assert_eq!(report["model_requests"], 6);
    assert_eq!(report["checker_executions"], 6);
    assert_eq!(report["unknown_expectation_cases"], 1);
    let checked_plan: Value =
        serde_json::from_slice(&fs::read(checked.join("plan.json")).unwrap()).unwrap();
    let counts = &checked_plan["provenance"]["dispositions"];
    for key in [
        "evaluated",
        "duplicate",
        "invalid_or_out_of_scope",
        "unchanged",
        "invalid_recipe",
        "request_failed",
    ] {
        assert_eq!(counts[key], 1, "{key}");
    }
    assert_eq!(
        checked_plan["provenance"]["attempts"][1]["duplicate_of"],
        "model-00000"
    );
    study::analyze(&checked).unwrap();

    let attempt_path = samples.join("attempts/00000.json");
    fs::write(&attempt_path, "changed").unwrap();
    assert!(
        model::evaluate(
            &baseline,
            &plan,
            &samples,
            &dir.join("lean"),
            &dir.join("nanoda"),
            &dir.join("tampered"),
            options
        )
        .is_err()
    );

    // Rebind the outer plan hash to exercise response-to-mutation verification itself.
    let mut changed = checked_plan;
    changed["provenance"]["attempts"][0]["record"]["transport"]["stdout"] =
        r#"{"done":true,"response":"{\"bvar\":0}"}"#.into();
    let bytes = serde_json::to_vec_pretty(&changed).unwrap();
    fs::write(checked.join("plan.json"), &bytes).unwrap();
    let provenance_path = checked.join("provenance.json");
    let mut provenance: Value =
        serde_json::from_slice(&fs::read(&provenance_path).unwrap()).unwrap();
    provenance["plan_sha256"] = hash(&bytes).into();
    fs::write(
        provenance_path,
        serde_json::to_vec_pretty(&provenance).unwrap(),
    )
    .unwrap();
    assert!(study::analyze(&checked).is_err());
}
