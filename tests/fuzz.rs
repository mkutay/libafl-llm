//! End-to-end campaigns with stub checkers and fixed model replies.

use std::{
    cell::Cell,
    collections::BTreeMap,
    env::consts::DLL_SUFFIX,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use libafl_llm::{
    arms::{Arm, Intent},
    checkers::{Comparison, Verdict},
    export::{Expr, Graph},
    fuzz::{self, Config},
    mutator::{Attempt, Disposition},
    ollama::{Reply, Sampling},
    sha256,
    summary::Summary,
    term::Name,
};
use serde_json::{Value, json};

// All exports reach region 1. Applications add region 2 and lets add region 3.
// The LLVM stubs pass this JSON through as the decoded profile.
const PROFILE: &str = r#"app=0; grep -q '"app"' input.ndjson && app=1
lete=0; grep -q letE input.ndjson && lete=1
printf '{"data":[{"functions":[{"name":"check","filenames":["/src/kernel/type_checker.cpp"],"regions":[[1,1,1,9,1,0,0,0],[2,1,2,9,%s,0,0,0],[3,1,3,9,%s,0,0,0]]}]}]}' $app $lete > "$LLVM_PROFILE_FILE""#;

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

// Only Nanoda accepts a let, so a single let tests disagreement and rechecks.
// con-leche does not support axioms, as for non-standard axioms.
fn checkers(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let bin = root.join("bin");
    let llvm = root.join("llvm");
    let lib = root.join("lib/lean");
    for directory in [&bin, &llvm, &lib] {
        fs::create_dir_all(directory).unwrap();
    }
    fs::write(lib.join(format!("libleanshared{DLL_SUFFIX}")), "").unwrap();
    script(&llvm.join("llvm-profdata"), r#"cp "$3" "$5""#);
    script(&llvm.join("llvm-cov"), r#"cat "${3#-instr-profile=}""#);
    script(
        &bin.join("lean"),
        r#"case "$1" in
--version) echo 'Lean (version 4.36.0, commit ecf6e526fbab154bce752432c3d71a80f757bacf)' ;;
-o) test "$2" = Bridge.olean ;;
-s) test "$2 $3 $4" = "131072 --run Main.lean" || exit 3
exec python3 -u "$0.py"
;;
*) exit 1 ;;
esac"#,
    );
    fs::write(bin.join("lean.py"), include_str!("fixtures/frontend.py")).unwrap();
    script(
        &bin.join("leanchecker"),
        &format!(
            r#"{PROFILE}
[ "$1 $2" = "--from-export input.ndjson" ] || exit 2
if tail -n 1 input.ndjson | grep -qx '{{'; then echo 'uncaught exception: Invalid JSON' >&2; exit 1; fi
if grep -q -e REJECT -e letE input.ndjson; then printf "Lean default kernel rejects the solution: while replaying declaration 'f':\n(kernel) type mismatch\n"; exit 1; fi
echo 'Lean default kernel accepts the solution'"#
        ),
    );
    script(
        &bin.join("con-leche"),
        r#"[ "$#" -eq 3 ] && [ "$1 $2 $3" = "--verified --jobs=1 input.ndjson" ] || exit 3
if tail -n 1 input.ndjson | grep -qx '{'; then echo 'con-leche: input.ndjson:2: parse error' >&2; exit 3; fi
if grep -q -e REJECT -e letE input.ndjson; then echo 'con-leche: invalid: type mismatch' >&2; exit 1; fi
if grep -q '"axiom"' input.ndjson; then echo 'con-leche: not implemented yet' >&2; exit 2; fi
echo 'con-leche: accepted 1 declarations (--verified)'"#,
    );
    script(
        &bin.join("nanoda"),
        r#"if [ "$1" = --help ]; then echo 'nanoda_bin 0.4.33'; exit 0; fi
[ "$1" = nanoda.json ] || exit 3
if tail -n 1 input.ndjson | grep -qx '{'; then echo 'Error: EOF while parsing' >&2; exit 1; fi
if grep -q REJECT input.ndjson; then printf "\nthread 'thread_0' panicked at src/tc.rs:1006:71:\nassertion failed\n" >&2; exit 101; fi
echo 'Checked 1 declarations with no errors'"#,
    );
    (
        bin.join("lean"),
        bin.join("nanoda"),
        bin.join("con-leche"),
        llvm,
    )
}

// `def f : Type := Prop`
const ONE_SITE: &str = r#"{"meta":{"format":{"version":"3.1.0"}}}
{"il":1,"succ":0}
{"ie":0,"sort":1}
{"ie":1,"sort":0}
{"def":{"name":0,"type":0,"value":1}}
"#;
// `axiom ax : Prop` before `def f : Type := Prop`
const AXIOM: &str = r#"{"meta":{"format":{"version":"3.1.0"}}}
{"in":1,"str":{"pre":0,"str":"ax"}}
{"il":1,"succ":0}
{"ie":0,"sort":1}
{"ie":1,"sort":0}
{"axiom":{"name":1,"type":1}}
{"def":{"name":0,"type":0,"value":1}}
"#;
// Only the first value prints in the stub. The second depends on it.
const TWO: &str = r#"{"meta":{"format":{"version":"3.1.0"}}}
{"in":1,"str":{"pre":0,"str":"first"}}
{"il":1,"succ":0}
{"ie":0,"sort":1}
{"ie":1,"sort":0}
{"def":{"name":1,"type":0,"value":1}}
{"in":2,"str":{"pre":0,"str":"second"}}
{"ie":2,"const":{"name":1,"us":[]}}
{"def":{"name":2,"type":0,"value":2}}
"#;
// A universe-polymorphic identity and a constant followed by an inductive.
const INDUCTIVE: &str = r#"{"meta":{"format":{"version":"3.1.0"}}}
{"in":1,"str":{"pre":0,"str":"u"}}
{"in":2,"str":{"pre":0,"str":"constant"}}
{"in":3,"str":{"pre":0,"str":"EmptyType"}}
{"il":1,"param":1}
{"il":2,"succ":0}
{"ie":0,"sort":1}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"forallE":{"name":0,"type":1,"body":2,"binderInfo":"default"}}
{"ie":4,"forallE":{"name":0,"type":0,"body":3,"binderInfo":"default"}}
{"ie":5,"lam":{"name":0,"type":1,"body":1,"binderInfo":"default"}}
{"ie":6,"lam":{"name":0,"type":0,"body":5,"binderInfo":"default"}}
{"def":{"name":0,"levelParams":[1],"type":4,"value":6}}
{"ie":7,"sort":2}
{"ie":8,"sort":0}
{"def":{"name":2,"type":7,"value":8}}
{"inductive":{"types":[{"name":3,"type":7,"ctors":[],"numParams":0,"numIndices":0}],"ctors":[],"recs":[]}}
"#;
const IDENTITY: &str = r#"{"meta": {"format": {"version": "3.1.0"}}}
{"in": 1, "str": {"pre": 0, "str": "α"}}
{"in": 2, "str": {"pre": 0, "str": "a"}}
{"il": 1, "succ": 0}
{"ie": 0, "sort": 1}
{"ie": 1, "bvar": 0}
{"ie": 2, "bvar": 1}
{"ie": 3, "forallE": {"name": 2, "type": 1, "body": 2, "binderInfo": "default"}}
{"ie": 4, "forallE": {"name": 1, "type": 0, "body": 3, "binderInfo": "default"}}
{"ie": 5, "lam": {"name": 2, "type": 1, "body": 1, "binderInfo": "default"}}
{"ie": 6, "lam": {"name": 1, "type": 0, "body": 5, "binderInfo": "default"}}
{"def": {"name": 0, "type": 4, "value": 6}}
"#;
const BETA: &str = "(fun (x : Type) => x) Prop";
const LET: &str = "let x : Type := Prop; x";

fn reply(text: &str) -> Reply {
    Reply {
        text: text.into(),
        done: true,
        done_reason: Some("stop".into()),
        prompt_tokens: Some(10),
        output_tokens: Some(3),
    }
}

fn config(root: &Path, seeds: &[&str], arm: Arm, requests: u64, grow: bool) -> Config {
    let (lean, nanoda, con_leche, llvm) = checkers(root);
    let candidates = root.join("seeds");
    fs::create_dir(&candidates).unwrap();
    let mut exports = BTreeMap::new();
    for (i, bytes) in seeds.iter().enumerate() {
        let text = format!("def seed{i} : Type := Prop\n");
        fs::write(candidates.join(format!("seed-{i:04}.lean")), &text).unwrap();
        exports.insert(text, *bytes);
    }
    let controls = root.join("controls");
    fs::create_dir(&controls).unwrap();
    let reject = r#"{"meta":{"format":{"version":"3.1.0"}}}
{"REJECT":true}
"#;
    let bad = "def bad : Prop := Type\n";
    fs::write(controls.join("bad.lean"), bad).unwrap();
    exports.insert(bad.to_owned(), reject);
    fs::write(
        root.join("bin/exports.json"),
        serde_json::to_vec(&exports).unwrap(),
    )
    .unwrap();
    Config {
        seeds: candidates,
        group: "seed-".into(),
        controls,
        lean,
        comparisons: [
            (Comparison::Nanoda, nanoda),
            (Comparison::ConLeche, con_leche),
        ]
        .into(),
        llvm,
        output: root.join("runs/run"),
        arm,
        intents: Intent::ALL.to_vec(),
        requests: requests.try_into().unwrap(),
        seed: 1,
        grow,
        model: "test-model".into(),
        ollama: "fixture".into(),
        model_timeout: Duration::from_secs(15),
        sampling: Sampling {
            temperature: 0.2,
            top_p: 0.8,
            num_ctx: 4096.try_into().unwrap(),
            num_predict: 256.try_into().unwrap(),
        },
        timeout: Duration::from_secs(5),
    }
}

fn replay(config: &Config, replies: &[&str]) -> libafl_llm::Result<Summary> {
    // An empty slice asserts that calibration stops before the first request.
    let mut replies = replies.iter();
    fuzz::run_with_model(
        config,
        || Ok("stub".into()),
        |_, _| Ok(reply(replies.next().expect("unexpected model request"))),
    )
}

fn attempts(config: &Config) -> Vec<Attempt> {
    fs::read_to_string(config.output.join("attempts.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn output(config: &Config, name: &str) -> Value {
    serde_json::from_slice(&fs::read(config.output.join(name)).unwrap()).unwrap()
}

/// Inject a failure on a particular export check, preserving the stub's usual responses.
fn fail_on_check(path: &Path, check: usize, failure: &str) {
    let stub = fs::read_to_string(path).unwrap();
    let body = stub.strip_prefix("#!/bin/sh\n").unwrap();
    script(
        path,
        &format!(
            r#"if [ "$1" != --help ]; then
    count=0
    [ ! -f checker-calls ] || read -r count < checker-calls
    count=$((count + 1))
    printf '%s\n' "$count" > checker-calls
    if [ "$count" -eq {check} ]; then
        {failure}
    fi
fi
{body}"#
        ),
    );
}

fn checker_calls(config: &Config) -> usize {
    fs::read_to_string(config.output.join("work/checker-calls"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

const CON_LECHE_SETUP_ERROR: &str = "echo 'con-leche: unknown option' >&2; exit 3";

#[test]
fn run_records_the_configuration_and_toolchain() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Typed, 1, false);
    replay(&config, &["Prop"]).unwrap();
    let run = output(&config, "run.json");
    assert_eq!(run["schema_version"], 3);
    assert_eq!(run["seeds"], json!(config.seeds));
    assert_eq!(run["group"], config.group);
    assert_eq!(run["controls"], json!(config.controls));
    assert_eq!(run["model"], config.model);
    assert_eq!(run["model_digest"], "stub");
    assert_eq!(run["ollama"], config.ollama);
    assert_eq!(run["model_timeout_ms"], 15_000);
    assert_eq!(run["checker_timeout_ms"], 5_000);
    assert_eq!(run["requests"], 1);
    assert_eq!(run["arm"], "typed");
    assert_eq!(run["intents"], json!(config.intents));
    assert_eq!(run["grow"], false);
    assert_eq!(run["seed"], config.seed);
    assert_eq!(run["frontend"]["timeout_ms"], 60_000);
    assert_eq!(
        run["frontend"]["binary"]["sha256"],
        sha256(&fs::read(&config.lean).unwrap())
    );
    for field in [
        "output",
        "lean",
        "comparisons",
        "llvm",
        "timeout",
        "model_timeout",
    ] {
        assert!(run.get(field).is_none(), "unexpected config field {field}");
    }
    assert_eq!(
        run["frontend"]["source_sha256"],
        sha256(include_bytes!("../src/Bridge.lean"))
    );
    assert_eq!(
        run["sampling"],
        json!({"temperature": 0.2, "top_p": 0.8, "num_ctx": 4096, "num_predict": 256})
    );
    let official = &run["checkers"]["official"];
    assert_eq!(
        official["version"],
        "Lean (version 4.36.0, commit ecf6e526fbab154bce752432c3d71a80f757bacf)"
    );
    assert_eq!(official["args"], json!(["--from-export", "input.ndjson"]));
    assert_eq!(official["env"]["LLVM_PROFILE_FILE"], "official.profraw");
    let nanoda = &run["checkers"]["nanoda"];
    assert_eq!(nanoda["version"], "0.4.33");
    assert_eq!(nanoda["args"], json!(["nanoda.json"]));
    assert_eq!(nanoda["config"]["export_file_path"], "input.ndjson");
    assert_eq!(nanoda["config"]["num_threads"], 1);
    assert_eq!(nanoda["config"]["stack_size_bytes"], 32 * 1024 * 1024);
    let con_leche = &run["checkers"]["con-leche"];
    assert_eq!(con_leche["version"], Value::Null);
    assert_eq!(
        con_leche["expected_revision"],
        "b46cb0e6138d975e657857526839a3c7d8a1df20"
    );
    assert_eq!(
        con_leche["args"],
        json!(["--verified", "--jobs=1", "input.ndjson"])
    );
    for tool in ["llvm-profdata", "llvm-cov"] {
        let path = config.llvm.join(tool).canonicalize().unwrap();
        let digest = sha256(&fs::read(&path).unwrap());
        let field = tool.replace('-', "_");
        assert_eq!(run["coverage"][&field], json!(path));
        assert_eq!(run["coverage"][format!("{field}_sha256")], digest);
    }

    let calibration = output(&config, "calibration.json");
    assert_eq!(
        fs::read_to_string(root.path().join("bin/starts")).unwrap(),
        "worker\n"
    );
    assert_eq!(
        calibration["seeds"][0]["source_sha256"],
        sha256(b"def seed0 : Type := Prop\n")
    );
    assert_eq!(
        calibration["controls"][0]["source_sha256"],
        sha256(b"def bad : Prop := Type\n")
    );
    assert_eq!(calibration["controls"][0]["name"], "bad");
    assert_eq!(calibration["controls"][1]["name"], "malformed");
    assert_eq!(
        calibration["seeds"][0]["sha256"],
        sha256(ONE_SITE.as_bytes())
    );
    assert!(!config.output.join("work").exists());
}

#[test]
fn every_model_request_is_accounted_for() {
    use Disposition::*;
    let root = tempfile::tempdir().unwrap();
    let mut truncated = reply("partial");
    truncated.done_reason = Some("length".into());
    truncated.prompt_tokens = None;
    let mut incomplete = reply(LET);
    incomplete.done = false;
    let cases = [
        (Ok(reply(BETA)), Checked),
        (Ok(reply(LET)), Checked),
        (Ok(reply(r#"{"replacement":"Prop"}"#)), Invalid),
        (Ok(reply("List.nil")), OutOfScope),
        (Err("generation failed".into()), Failed),
        (Ok(reply("(fun (y : Type) => y) Prop")), Duplicate),
        (Ok(truncated), Failed),
        (Ok(incomplete), Failed),
        (Ok(reply("fail frontend")), Failed),
        (Ok(reply("Prop")), Unchanged),
        (Ok(reply("```lean\nProp\n```")), Unchanged),
    ];
    let requests = cases.len() as u64;
    let config = config(root.path(), &[ONE_SITE], Arm::Typed, requests, false);
    let mut counts = BTreeMap::new();
    let mut expected = Vec::new();
    let mut cases = cases.into_iter();
    let summary = fuzz::run_with_model(
        &config,
        || Ok("stub".into()),
        |prompt, seed| {
            let (reply, outcome) = cases.next().unwrap();
            let text = reply.as_ref().ok().map(|r| r.text.clone());
            let tokens = reply.as_ref().ok().and_then(Reply::tokens);
            expected.push((sha256(prompt.as_bytes()), seed, text, outcome, tokens));
            *counts.entry(outcome).or_default() += 1;
            reply
        },
    )
    .unwrap();

    let log = attempts(&config);
    assert_eq!(log.len(), config.requests.get() as usize);
    assert_eq!(log.len(), expected.len());
    for (i, (attempt, sent)) in log.iter().zip(expected).enumerate() {
        let (hash, seed, text, outcome, tokens) = sent;
        assert_eq!(attempt.request, i);
        assert_eq!(attempt.prompt, hash);
        assert_eq!(attempt.seed, seed);
        assert_eq!(attempt.reply, text);
        assert_eq!(attempt.disposition, outcome);
        assert_eq!(attempt.checked.is_some(), outcome == Checked);
        assert_eq!(attempt.tokens, tokens);
        assert_eq!(attempt.parent, log[0].parent);
        if outcome == Checked {
            let hash = attempt.mutant.as_ref().unwrap();
            let input = config.output.join(format!("inputs/{hash}.ndjson"));
            assert_eq!(sha256(&fs::read(input).unwrap()), *hash);
        }
    }
    let error = |i: usize| log[i].error.as_deref().unwrap();
    assert_eq!(error(3), "Unknown identifier `List.nil`");
    assert_eq!(error(4), "generation failed");
    assert_eq!(log[5].mutant, log[0].mutant);
    assert_eq!(error(6), "the reply reached the token limit");
    assert_eq!(error(7), "the model returned an incomplete reply");

    let totals = summary.totals;
    assert_eq!((totals.prompt_tokens, totals.output_tokens), (90, 27));
    assert_eq!(totals.requests_missing_tokens, 2);
    assert_eq!(totals.dispositions, counts);
    assert_eq!(summary.model_unchanged, Some(true));
    let path = config.output.join(format!("prompts/{}.txt", log[0].prompt));
    let prompt = fs::read_to_string(path).unwrap();
    assert_eq!(sha256(prompt.as_bytes()), log[0].prompt);
    assert!(prompt.contains("#check (Type)\n\nexample :=\n  Prop\n"));
    assert!(!prompt.contains("JSON"));
}

#[test]
fn coverage_distinguishes_acceptance_from_checking() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Typed, 2, false);
    replay(&config, &[BETA, LET]).unwrap();
    let summary = output(&config, "summary.json");
    assert_eq!(
        summary["verdicts"],
        json!({
            "official=Accepted/nanoda=Accepted/con-leche=Accepted": 1,
            "official=Rejected/nanoda=Accepted/con-leche=Rejected": 1
        })
    );
    assert_eq!(
        summary["coverage"],
        json!({
            "new_regions": 1, "new_regions_beyond_floor": 0,
            "new_checking_regions": 2, "partial_runs": 0
        })
    );
    assert_eq!(summary["admitted"], 0);
    assert_eq!(summary["corpus"], 1);
    assert_eq!(summary["kernel_regions"], 3);
    assert_eq!(summary["reporting_regions"], 0);
    assert_eq!(summary["official_timeouts"], 0);
    assert_eq!(summary["seed_regions"], 1);
    assert_eq!(summary["leads"], 1);
    assert_eq!(summary["reproduced_leads"], 1);

    let regions = output(&config, "regions.json");
    assert_eq!(
        regions[1],
        json!(["type_checker.cpp", "check", [2, 1, 2, 9]])
    );
    let log = attempts(&config);
    let profile = log[0].checked.as_ref().unwrap().coverage.as_ref().unwrap();
    assert_eq!(profile.regions, [0, 1]);
    assert_eq!(profile.executions, 2);
    let disagreement = log[1].checked.as_ref().unwrap();
    assert_eq!(
        disagreement.kernel_error.as_deref(),
        Some("(kernel) type mismatch")
    );
    assert!(disagreement.lead());
}

#[test]
fn the_trivial_floor_wraps_each_visited_site_once() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE, IDENTITY], Arm::Minimal, 6, false);
    let summary = replay(&config, &[BETA, "Prop", "Prop", "Prop", "Prop", "Prop"]).unwrap();
    let log = attempts(&config);
    let mut visited = Vec::new();
    for attempt in &log {
        if !visited.contains(&(&attempt.parent, &attempt.site)) {
            visited.push((&attempt.parent, &attempt.site));
        }
    }
    let floor = output(&config, "floor.json");
    assert_eq!(floor["template"], "let y := (orig); @y");
    let sites = floor["sites"].as_array().unwrap();
    assert_eq!(sites.len(), visited.len());
    assert!(visited.len() < log.len());
    // The root `Prop` of ONE_SITE wraps into an accepted export that reaches
    // region 2, as BETA does; the identity's variables do not elaborate.
    let root_site = sites
        .iter()
        .find(|s| s["parent"] == sha256(ONE_SITE.as_bytes()))
        .unwrap();
    assert_eq!(root_site["reply"], "let y := (Prop); @y");
    assert_eq!(root_site["disposition"], "checked");
    assert_eq!(root_site["checked"]["official"]["verdict"], "accepted");
    let hash = root_site["mutant"].as_str().unwrap();
    assert!(config.output.join(format!("inputs/{hash}.ndjson")).exists());
    for site in sites.iter().filter(|s| s["parent"] != root_site["parent"]) {
        assert_eq!(site["disposition"], "invalid");
        assert_eq!(site["checked"], Value::Null);
    }
    assert_eq!(floor["regions"], json!([1]));
    assert_eq!(summary.floor_regions, 1);
    let coverage = &summary.totals.coverage;
    assert_eq!(
        (coverage.new_regions, coverage.new_regions_beyond_floor),
        (1, 0)
    );
}

#[test]
fn a_coverage_error_records_the_failed_attempt() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
    // Controls and seed produce profiles. The first mutant exits without one.
    fail_on_check(
        &root.path().join("bin/leanchecker"),
        4,
        "echo 'Lean default kernel accepts the solution'; exit 0",
    );
    let error = replay(&config, &[BETA]).unwrap_err().to_string();
    assert!(error.contains("wrote no coverage profile"), "{error}");
    let log = attempts(&config);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].disposition, Disposition::Failed);
    assert_eq!(log[0].reply.as_deref(), Some(BETA));
    assert_eq!(log[0].tokens, Some([10, 3]));
    assert_eq!(log[0].error.as_ref(), Some(&error));
    assert!(log[0].checked.is_none());
    assert_eq!(output(&config, "regions.json").as_array().unwrap().len(), 3);
}

#[test]
fn a_final_digest_error_keeps_the_summary() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
    let read_digest = Cell::new(false);
    let error = fuzz::run_with_model(
        &config,
        || {
            if read_digest.replace(true) {
                return Err("model server unavailable".into());
            }
            Ok("stub".into())
        },
        |_, _| Ok(reply("Prop")),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        error,
        "could not read the final model digest: model server unavailable"
    );
    let summary = output(&config, "summary.json");
    assert_eq!(summary["requests"], 1);
    assert_eq!(summary.get("model_unchanged"), Some(&Value::Null));
}

#[test]
fn setup_errors_stop_calibration_and_keep_the_failed_input() {
    for (check, entries, input) in [
        (1, "controls", "bad"),
        (2, "controls", "malformed"),
        (3, "seeds", "seed-0000"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path(), &[ONE_SITE, IDENTITY], Arm::Minimal, 1, false);
        fail_on_check(
            &config.comparisons[&Comparison::ConLeche],
            check,
            CON_LECHE_SETUP_ERROR,
        );
        let error = replay(&config, &[]).unwrap_err().to_string();
        assert!(error.contains("con-leche setup error"), "{error}");
        assert_eq!(checker_calls(&config), check);
        let log = output(&config, "calibration.json");
        let record = log[entries].as_array().unwrap().last().unwrap();
        assert_eq!(record["name"], input);
        assert_eq!(
            record["checked"]["comparisons"]["con-leche"]["verdict"],
            "setup_error"
        );
        if entries == "seeds" {
            assert_eq!(record["admitted"], false);
        }
        assert!(config.output.join("regions.json").exists());
    }
}

#[test]
fn setup_errors_stop_model_requests_and_keep_the_failed_attempt() {
    for (name, binary, failure, comparisons) in [
        (
            "official",
            "leanchecker",
            "echo 'uncaught exception: permission denied' >&2; exit 1",
            0,
        ),
        (
            "nanoda",
            "nanoda",
            "echo 'Error: failed to open configuration file: fixture' >&2; exit 1",
            1,
        ),
        ("con-leche", "con-leche", CON_LECHE_SETUP_ERROR, 2),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 2, true);
        fail_on_check(&root.path().join("bin").join(binary), 4, failure);
        let error = replay(&config, &[BETA]).unwrap_err().to_string();
        assert!(error.contains(&format!("{name} setup error")), "{error}");
        let log = attempts(&config);
        assert_eq!(log.len(), 1);
        let attempt = &log[0];
        assert_eq!(attempt.disposition, Disposition::Failed);
        assert_eq!(attempt.tokens, Some([10, 3]));
        assert_eq!(attempt.error.as_ref(), Some(&error));
        assert!(!attempt.admitted);
        let checked = attempt.checked.as_ref().unwrap();
        assert_eq!(checked.verdicts().last(), Some((name, Verdict::SetupError)));
        assert_eq!(checked.comparisons.len(), comparisons);
        assert!(!config.output.join("leads.json").exists());
        assert!(!config.output.join("summary.json").exists());
    }
}

#[test]
fn setup_errors_stop_lead_rechecks_and_keep_the_repeat_results() {
    for repeat in 1..=2 {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
        let check = 4 + repeat;
        fail_on_check(
            &config.comparisons[&Comparison::ConLeche],
            check,
            CON_LECHE_SETUP_ERROR,
        );
        let error = replay(&config, &[LET]).unwrap_err().to_string();
        assert_eq!(
            error,
            format!("con-leche setup error on repeat {repeat} of request 0")
        );
        assert_eq!(checker_calls(&config), check);
        let log = attempts(&config);
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].disposition, Disposition::Checked);
        let leads = output(&config, "leads.json");
        let lead = &leads[0];
        assert_eq!(lead["checked"], json!(log[0].checked));
        assert_eq!(lead["reproduced"], false);
        let repeats = lead["repeats"].as_array().unwrap();
        assert_eq!(repeats.len(), repeat);
        assert_eq!(
            repeats[repeat - 1]["comparisons"]["con-leche"]["verdict"],
            "setup_error"
        );
        assert!(!config.output.join("summary.json").exists());
    }
}

#[test]
fn only_configured_comparisons_participate() {
    for with_nanoda in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut config = config(root.path(), &[ONE_SITE], Arm::Typed, 1, false);
        config
            .comparisons
            .retain(|&kind, _| with_nanoda && kind == Comparison::Nanoda);
        let summary = replay(&config, &[LET]).unwrap();
        let run = output(&config, "run.json");
        assert_eq!(
            run["checkers"].as_object().unwrap().len(),
            1 + config.comparisons.len()
        );
        let log = attempts(&config);
        let checked = log[0].checked.as_ref().unwrap();
        assert_eq!(checked.official.verdict, Verdict::Rejected);
        assert!(checked.comparisons.keys().eq(config.comparisons.keys()));
        assert_eq!(summary.reproduced_leads, usize::from(with_nanoda));
        let seconds: f64 = checked.results().map(|(_, result)| result.seconds).sum();
        assert!((summary.totals.checker_seconds - seconds).abs() < 1e-9);
        assert_eq!(summary.intents.len(), 1);
    }
}

#[test]
fn calibration_explains_skips_and_schedules_each_export_once() {
    let root = tempfile::tempdir().unwrap();
    let seeds = [
        ONE_SITE,
        ONE_SITE,
        "{",
        r#"{"axiom":{"name":0,"type":0}}"#,
        r#"{"def":{"name":0,"type":7,"value":0}}"#,
        IDENTITY,
    ];
    let config = config(root.path(), &seeds, Arm::Minimal, 6, false);
    let summary = replay(&config, &["Prop"; 6]).unwrap();
    assert_eq!(summary.corpus, 2);
    let log = attempts(&config);
    let first = sha256(seeds[0].as_bytes());
    assert_eq!(log.iter().filter(|a| a.parent == first).count(), 3);

    let report = output(&config, "calibration.json");
    let rows = report["seeds"].as_array().unwrap();
    assert_eq!(rows.len(), seeds.len());
    assert_eq!(rows[0]["admitted"], true);
    assert_eq!(rows[0]["sites"], 1);
    assert_eq!(rows[0]["eligible_sites"], 1);
    for (row, reason) in rows[1..5].iter().zip([
        "duplicate",
        "parse_error",
        "no_value_declaration",
        "traversal_error",
    ]) {
        assert_eq!(row["skipped"]["reason"], reason);
        assert_eq!(row["checked"], Value::Null);
        assert_eq!(row["admitted"], false);
    }
    assert_eq!(rows[4]["skipped"]["detail"], "missing expression 7");
    // Only the two variable occurrences in the identity survive the stub frontend.
    assert_eq!(rows[5]["sites"], 5);
    assert_eq!(rows[5]["eligible_sites"], 2);
    // Inference needs a fresh level for the type of Type, but the edit to Prop does not.
    let edit = log
        .iter()
        .find(|a| a.disposition == Disposition::Checked)
        .unwrap();
    assert_eq!(edit.parent, rows[5]["sha256"]);
    let hash = edit.mutant.as_ref().unwrap();
    let export = fs::read_to_string(config.output.join(format!("inputs/{hash}.ndjson"))).unwrap();
    let rows = export
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    assert_eq!(rows.filter(|row| row.get("il").is_some()).count(), 1);
}

#[test]
fn campaign_edits_an_earlier_value_and_admits_an_export_ending_in_an_inductive() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[TWO, INDUCTIVE], Arm::Typed, 2, false);
    let summary = replay(&config, &[BETA, "Prop"]).unwrap();
    assert_eq!(summary.corpus, 2);
    let report = output(&config, "calibration.json");
    let seeds = report["seeds"].as_array().unwrap();
    for seed in seeds {
        assert_eq!(seed["admitted"], true);
        assert_eq!(seed["value_declarations"], 2);
        assert_eq!(seed["targets"], 2);
    }
    assert_eq!(seeds[0]["sites"], 2);
    assert_eq!(seeds[0]["eligible_sites"], 1);
    assert_eq!(seeds[0]["eligible_targets"], 1);
    assert_eq!(seeds[1]["eligible_targets"], 2);
    // Sort u can round-trip only under the first declaration's universe parameters.
    assert_eq!(seeds[1]["eligible_sites"], 4);

    let log = attempts(&config);
    let edit = &log[0];
    assert_eq!(edit.parent, sha256(TWO.as_bytes()));
    assert_eq!(edit.site.declaration, Name::new(&["first"]));
    assert_eq!(edit.disposition, Disposition::Checked);
    let hash = edit.mutant.as_ref().unwrap();
    let bytes = fs::read(config.output.join(format!("inputs/{hash}.ndjson"))).unwrap();
    assert!(bytes.ends_with(format!("{}\n", TWO.lines().last().unwrap()).as_bytes()));
    let mut graph = Graph::parse(&bytes).unwrap();
    assert_eq!(graph.value(), 2);
    graph.select(&edit.site.declaration).unwrap();
    assert!(matches!(
        graph.expr(graph.value()).unwrap(),
        Expr::App { .. }
    ));

    let floor = output(&config, "floor.json");
    let wrapped = &floor["sites"][0];
    assert_eq!(wrapped["site"], json!(edit.site));
    assert_eq!(wrapped["mutant"], hash.as_str());
}

#[test]
fn only_accepted_mutants_with_new_kernel_regions_grow_the_corpus() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[TWO], Arm::Typed, 3, true);
    // Both applications are accepted, but only the first reaches a new region.
    let nested = "(fun (x : Type) => (fun (y : Type) => y) x) Prop";
    let summary = replay(&config, &[LET, BETA, nested]).unwrap();
    assert_eq!(
        summary.totals.verdicts["official=Accepted/nanoda=Accepted/con-leche=Accepted"],
        2
    );
    assert_eq!((summary.totals.admitted, summary.corpus), (1, 2));
    let log = attempts(&config);
    assert!(log[1].admitted);
    assert_eq!(Some(&log[2].parent), log[1].mutant.as_ref());
    assert_eq!(log[2].site.declaration, Name::new(&["first"]));
}

#[test]
fn the_official_kernel_admits_seeds_and_only_accepting_comparisons_check_mutants() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[AXIOM], Arm::Minimal, 2, false);
    let summary = replay(&config, &[BETA, LET]).unwrap();
    let calibration = output(&config, "calibration.json");
    let seed = &calibration["seeds"][0];
    assert_eq!(seed["admitted"], true);
    assert_eq!(
        seed["checked"]["comparisons"]["con-leche"]["verdict"],
        "unsupported"
    );
    let nanoda_only = |checked: &Value| {
        let names = checked["comparisons"].as_object().unwrap().keys();
        assert!(names.eq(["nanoda"]), "{checked}");
    };
    for attempt in attempts(&config) {
        nanoda_only(&json!(attempt.checked.unwrap()));
    }
    nanoda_only(&output(&config, "floor.json")["sites"][0]["checked"]);
    // Nanoda's acceptance of the let is still a disagreement.
    let leads = output(&config, "leads.json");
    assert_eq!(leads.as_array().unwrap().len(), 1);
    for repeat in leads[0]["repeats"].as_array().unwrap() {
        nanoda_only(repeat);
    }
    assert_eq!(
        summary.totals.verdicts,
        BTreeMap::from([
            ("official=Accepted/nanoda=Accepted".into(), 1),
            ("official=Rejected/nanoda=Accepted".into(), 1),
        ])
    );
}

#[test]
fn an_admitted_mutant_is_compared_like_its_parent() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[AXIOM], Arm::Minimal, 2, true);
    // A mutant that a comparison refuses is a lead and never joins the corpus,
    // so the beta redex joins with the seed's comparisons. The let then
    // replaces either of its sites.
    let summary = replay(&config, &[BETA, LET]).unwrap();
    assert_eq!(summary.corpus, 2);
    let log = attempts(&config);
    assert!(log[0].admitted);
    assert_eq!(Some(&log[1].parent), log[0].mutant.as_ref());
    for attempt in &log {
        let checked = attempt.checked.as_ref().unwrap();
        assert!(checked.comparisons.keys().eq([&Comparison::Nanoda]));
    }
}

#[test]
fn the_bundled_nanoda_is_rejected_before_calibration() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Typed, 1, false);
    script(
        &config.comparisons[&Comparison::Nanoda],
        r#"[ "$1" = --help ] || exit 3
echo 'nanoda_bin 0.4.17'"#,
    );

    let error = fuzz::run(&config).unwrap_err().to_string();
    assert!(error.contains("nanoda_bin 0.4.33"), "{error}");
    assert!(error.contains("nanoda_bin 0.4.17"), "{error}");
    assert!(!config.output.exists());
}

#[test]
fn a_broken_oracle_stops_the_run_before_fuzzing() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, true);
    script(
        &root.path().join("bin/leanchecker"),
        &format!("{PROFILE}\necho 'Lean default kernel accepts the solution'"),
    );
    let error = replay(&config, &[]).unwrap_err().to_string();
    assert!(error.contains("oracle control"), "{error}");
    let report = output(&config, "calibration.json");
    assert_eq!(report["controls"].as_array().unwrap().len(), 2);
    assert_eq!(report["seeds"], json!([]));
    assert_eq!(config.output.join("inputs").read_dir().unwrap().count(), 0);
    assert!(!config.output.join("attempts.jsonl").exists());
}

#[test]
fn arms_share_parents_sites_and_seeds_when_the_corpus_is_fixed() {
    let visits = |arm| {
        let root = tempfile::tempdir().unwrap();
        let seeds = [ONE_SITE, INDUCTIVE];
        let mut config = config(root.path(), &seeds, arm, 8, false);
        config.intents = vec![Intent::Same, Intent::Cost, Intent::Cost];
        // A different number of checker calls must not shift the next random draw.
        let text = if arm == Arm::Minimal {
            "List.nil"
        } else {
            "Prop"
        };
        let summary = replay(&config, &[text; 8]).unwrap();
        assert_eq!(summary.totals.verdicts.is_empty(), arm == Arm::Minimal);
        assert_eq!(summary.intents.len(), 2);
        assert_eq!(
            summary.intents[&Intent::Same].requests + summary.intents[&Intent::Cost].requests,
            8
        );
        attempts(&config)
            .into_iter()
            .map(|a| (a.parent, a.site, a.seed, a.intent))
            .collect::<Vec<_>>()
    };
    let minimal = visits(Arm::Minimal);
    assert_eq!(minimal.len(), 8);
    assert_eq!(minimal, visits(Arm::Typed));
    assert!(minimal.iter().any(|(_, site, _, _)| !site.path.is_empty()));
    assert!(minimal.iter().any(|v| v.0 != minimal[0].0));
    assert!(minimal.iter().any(|v| v.3 != minimal[0].3));
}

#[test]
fn an_out_of_scope_round_trip_excludes_only_that_site() {
    let root = tempfile::tempdir().unwrap();
    let seed = IDENTITY.replace(r#""meta": {"#, r#""meta": {"outOfScope":true,"#);
    let config = config(root.path(), &[&seed], Arm::Typed, 1, false);
    replay(&config, &["Prop"]).unwrap();
    let seed = &output(&config, "calibration.json")["seeds"][0];
    assert_eq!(seed["admitted"], true);
    assert_eq!(seed["eligible_sites"], 1);
    assert_eq!(attempts(&config)[0].site.depth, 2);
}

#[test]
fn simplified_originals_never_reach_the_model() {
    let root = tempfile::tempdir().unwrap();
    let seed = ONE_SITE.replace(r#""meta":{"#, r#""meta":{"simplified":true,"#);
    let config = config(root.path(), &[&seed], Arm::Typed, 1, false);
    let err = replay(&config, &[]).unwrap_err();
    assert!(err.to_string().contains("no seed"));
    let log = output(&config, "calibration.json");
    assert_eq!(log["seeds"][0]["eligible_sites"], 0);
    assert_eq!(log["seeds"][0]["skipped"]["reason"], "no_faithful_sites");
}

#[test]
fn a_source_error_stops_before_any_model_request() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
    fs::write(config.seeds.join("seed-0000.lean"), "def broken :=").unwrap();
    let err = replay(&config, &[]).unwrap_err().to_string();
    assert!(err.contains("seed-0000.lean: invalid source"), "{err}");
    let row = &output(&config, "calibration.json")["seeds"][0];
    assert_eq!(row["source_sha256"], sha256(b"def broken :="));
    assert_eq!(row["frontend_error"], err);
    assert_eq!(row["checked"], Value::Null);
    assert!(!config.output.join("attempts.jsonl").exists());
}
