//! End-to-end campaigns with stub checkers and fixed model replies.

use std::{
    cell::Cell,
    env::consts::DLL_SUFFIX,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use libafl_llm::{
    arms::{Arm, Intent},
    checkers::{Checked, Comparison, Verdict},
    fuzz::{self, Config},
    ollama::{Reply, Sampling},
    sha256,
};
use serde_json::{Value, json};

/// The stub kernel's profile: three regions, one that every run reaches, one
/// for exports with an `app` and one for exports with a `letE`. The raw
/// profile is an `llvm-cov export`, which the stub `llvm-profdata` copies and
/// the stub `llvm-cov` prints.
const PROFILE: &str = r#"app=0; grep -q '"app"' input.ndjson && app=1
lete=0; grep -q letE input.ndjson && lete=1
printf '{"data":[{"functions":[{"name":"check","filenames":["/src/kernel/type_checker.cpp"],"regions":[[1,1,1,9,1,0,0,0],[2,1,2,9,%s,0,0,0],[3,1,3,9,%s,0,0,0]]}]}]}' $app $lete > "$LLVM_PROFILE_FILE""#;

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

/// Stub checkers: a malformed last row is a parse error and `REJECT` is
/// refused by all three. The official kernel and con-leche also reject any
/// `letE`, which Nanoda accepts, so let-wrapped mutants are disagreements.
/// Returns `lean`, `nanoda`, `con-leche` and the LLVM directory.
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
--run)
python3 - <<'PYTHON'
import json
rows = [json.loads(line) for line in open('parent.ndjson')]
exprs = {r['ie']:r for r in rows if 'ie' in r}
prop = ['zero','sort']
ty = ['zero','succ','sort']
var = {'bvar':0}
lam = {'lam':'default'}
beta = ty+[var,lam]+prop+['app']
def respond(req):
    text = req['reply']
    if text is None:
        row = exprs[req['original']]
        if 'bvar' in row:
            node = [{'bvar':row['bvar']}]
            rhs = 'x'+str(len(req['binders'])-row['bvar'])
        elif row.get('sort')==0:
            node, rhs = prop, 'Prop'
        else:
            return {'error':'unavailable site'}
        if 'simplified' in rows[0]['meta']:
            node = ty
        return {'term':node,'original':rhs,'context':'#check (Type)\n\n'}
    if text=='fail frontend':
        raise SystemExit(1)
    if text=='List.nil':
        return {'error':'Unknown identifier `List.nil`'}
    fixtures = {
        'Prop':prop,
        'let x : Type := Prop; x':ty+prop+[var,{'let':False}],
        '(fun (x : Type) => x) Prop':beta,
        '(fun (y : Type) => y) Prop':beta,
        '(fun (x : Type) => (fun (y : Type) => y) x) Prop':ty+ty+[var,lam,var,'app',lam]+prop+['app'],
    }
    return {'term':fixtures[text]} if text in fixtures else {'error':'invalid term'}
json.dump([respond(r) for r in json.load(open('request.json'))],open('result.json','w'))
PYTHON
;;
*) exit 1 ;;
esac"#,
    );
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

/// Export rows as ndjson.
fn ndjson(rows: &[Value]) -> String {
    rows.iter().map(|row| format!("{row}\n")).collect()
}

/// `def f : Type := Prop`, whose one site is its value.
fn one_site() -> String {
    ndjson(&[
        json!({"meta": {"format": {"version": "3.1.0"}}}),
        json!({"il": 1, "succ": 0}),
        json!({"ie": 0, "sort": 1}),
        json!({"ie": 1, "sort": 0}),
        json!({"def": {"name": 0, "type": 0, "value": 1}}),
    ])
}

/// `def f : ∀ (α : Type), α → α := fun α a => a`, with sites under binders.
fn identity() -> String {
    ndjson(&[
        json!({"meta": {"format": {"version": "3.1.0"}}}),
        json!({"il": 1, "succ": 0}),
        json!({"ie": 0, "sort": 1}),
        json!({"ie": 1, "bvar": 0}),
        json!({"ie": 2, "bvar": 1}),
        json!({"ie": 3, "forallE": {"name": 0, "type": 1, "body": 2, "binderInfo": "default"}}),
        json!({"ie": 4, "forallE": {"name": 0, "type": 0, "body": 3, "binderInfo": "default"}}),
        json!({"ie": 5, "lam": {"name": 0, "type": 1, "body": 1, "binderInfo": "default"}}),
        json!({"ie": 6, "lam": {"name": 0, "type": 0, "body": 5, "binderInfo": "default"}}),
        json!({"def": {"name": 0, "type": 4, "value": 6}}),
    ])
}

fn reply(text: &str) -> Reply {
    Reply {
        text: text.into(),
        done: true,
        done_reason: Some("stop".into()),
        prompt_tokens: Some(10),
        output_tokens: Some(3),
    }
}

fn config(root: &Path, seeds: &[String], arm: Arm, requests: u64, grow: bool) -> Config {
    let (lean, nanoda, con_leche, llvm) = checkers(root);
    let candidates = root.join("seeds");
    fs::create_dir(&candidates).unwrap();
    for (i, bytes) in seeds.iter().enumerate() {
        fs::write(candidates.join(format!("seed-{i:04}.ndjson")), bytes).unwrap();
    }
    let controls = root.join("controls");
    fs::create_dir(&controls).unwrap();
    let reject = ndjson(&[
        json!({"meta": {"format": {"version": "3.1.0"}}}),
        json!({"REJECT": true}),
    ]);
    fs::write(controls.join("bad.ndjson"), reject).unwrap();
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

fn lines(path: &Path) -> Vec<Value> {
    let text = fs::read_to_string(path).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn read_json(path: PathBuf) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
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
fn every_model_request_is_accounted_for() {
    let root = tempfile::tempdir().unwrap();
    let replies = [
        Ok(reply("(fun (x : Type) => x) Prop")),
        Ok(reply("let x : Type := Prop; x")),
        Ok(reply("Prop")),
        Ok(reply("fun x => x")),
        Ok(reply("List.nil")),
        Err("generation failed".into()),
        Ok(reply("(fun (y : Type) => y) Prop")),
        Ok(Reply {
            done_reason: Some("length".into()),
            prompt_tokens: None,
            ..reply("partial")
        }),
        Ok(Reply {
            done: false,
            ..reply("let x : Type := Prop; x")
        }),
    ];
    let config = config(root.path(), &[one_site()], Arm::Typed, 9, false);
    let mut requests = Vec::new();
    let mut replies = replies.into_iter();
    let summary = fuzz::run_with_model(
        &config,
        || Ok("stub".into()),
        |prompt, seed| {
            requests.push((sha256(prompt.as_bytes()), seed));
            replies.next().unwrap()
        },
    )
    .unwrap();
    assert_eq!(summary.totals.prompt_tokens, 70);
    assert_eq!(summary.totals.output_tokens, 21);
    assert_eq!(summary.totals.requests_missing_tokens, 2);
    assert_eq!(summary.model_unchanged, Some(true));
    let summary = serde_json::to_value(summary).unwrap();
    let dispositions = json!({"checked": 2, "duplicate": 1, "failed": 3, "invalid": 1, "out_of_scope": 1, "unchanged": 1});
    assert_eq!(summary["dispositions"], dispositions);
    assert_eq!(
        summary["verdicts"],
        json!({
            "official=Accepted/nanoda=Accepted/con-leche=Accepted": 1,
            "official=Rejected/nanoda=Accepted/con-leche=Rejected": 1
        })
    );
    assert_eq!(
        (summary["admitted"].as_u64(), summary["corpus"].as_u64()),
        (Some(0), Some(1))
    );
    // The seed reaches one region; the accepted wrapper adds `app` and the
    // rejected let `letE`. The seventh reply differs from the first only in a
    // binder name, so it makes the same mutant.
    assert_eq!(summary["kernel_regions"], 3);
    assert_eq!(summary["reporting_regions"], 0);
    assert_eq!(summary["seed_regions"], 1);
    let coverage = json!({"new_regions": 1, "new_checking_regions": 2, "partial_runs": 0});
    assert_eq!(summary["coverage"], coverage);
    assert_eq!(summary["official_timeouts"], 0);
    assert_eq!(
        (
            summary["leads"].as_u64(),
            summary["reproduced_leads"].as_u64()
        ),
        (Some(1), Some(1))
    );
    let attempts = lines(&config.output.join("attempts.jsonl"));
    assert_eq!(attempts.len(), 9);
    let run = read_json(config.output.join("run.json"));
    assert_eq!(run["schema_version"], 3);
    assert_eq!(run["seeds"], json!(config.seeds));
    assert_eq!(run["group"], config.group);
    assert_eq!(run["controls"], json!(config.controls));
    assert_eq!(run["model_digest"], "stub");
    assert_eq!(run["ollama"], config.ollama);
    assert_eq!(run["model_timeout_ms"], 15_000);
    assert_eq!(run["checker_timeout_ms"], 5_000);
    assert_eq!(run["requests"], 9);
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
    assert_eq!(requests.len(), attempts.len());
    for ((hash, seed), attempt) in requests.iter().zip(&attempts) {
        assert_eq!(attempt["prompt"], *hash);
        assert_eq!(attempt["seed"], *seed);
    }
    assert_eq!(attempts[5]["error"], "generation failed");
    assert_eq!(attempts[7]["error"], "the reply reached the token limit");
    assert_eq!(attempts[7]["reply"], "partial");
    assert_eq!(attempts[7]["tokens"], Value::Null);
    assert_eq!(
        attempts[8]["error"],
        "the model returned an incomplete reply"
    );
    assert_eq!(attempts[8]["reply"], "let x : Type := Prop; x");
    assert_eq!(attempts[8]["tokens"], json!([10, 3]));
    assert_eq!(attempts[8]["checked"], Value::Null);
    assert_eq!(attempts[6]["mutant"], attempts[0]["mutant"]);
    assert_eq!(attempts[0]["reply"], "(fun (x : Type) => x) Prop");
    assert_eq!(attempts[4]["error"], "Unknown identifier `List.nil`");
    assert!(
        attempts
            .iter()
            .all(|attempt| attempt["parent"] == attempts[0]["parent"])
    );
    for attempt in &attempts[..2] {
        let mutant = attempt["mutant"].as_str().unwrap();
        assert!(
            config
                .output
                .join(format!("inputs/{mutant}.ndjson"))
                .exists()
        );
    }
    let prompt = attempts[0]["prompt"].as_str().unwrap();
    let prompt = fs::read_to_string(config.output.join(format!("prompts/{prompt}.txt"))).unwrap();
    assert!(prompt.contains("#check (Type)\n\nexample :=\n  Prop\n"));
    assert!(!prompt.contains("JSON"));
    let calibration = read_json(config.output.join("calibration.json"));
    assert_eq!(calibration["seeds"][0]["admitted"], true);
    assert_eq!(calibration["seeds"][0]["name"], "seed-0000");
    assert_eq!(
        calibration["seeds"][0]["sha256"],
        sha256(one_site().as_bytes())
    );
    assert_eq!(calibration["controls"].as_array().unwrap().len(), 2);
    assert_eq!(calibration["controls"][0]["name"], "bad");
    assert_eq!(calibration["controls"][1]["name"], "malformed");
    let regions = read_json(config.output.join("regions.json"));
    assert_eq!(
        regions[1],
        json!(["type_checker.cpp", "check", [2, 1, 2, 9]])
    );
    assert_eq!(attempts[0]["checked"]["coverage"]["regions"], json!([0, 1]));
    assert_eq!(attempts[0]["checked"]["coverage"]["executions"], 2);
    let disagreement = &attempts[1]["checked"];
    assert_eq!(disagreement["kernel_error"], "(kernel) type mismatch");
    assert_eq!(disagreement["official"]["verdict"], "rejected");
    assert_eq!(disagreement["comparisons"]["nanoda"]["verdict"], "accepted");
    assert_eq!(
        disagreement["comparisons"]["con-leche"]["verdict"],
        "rejected"
    );
    assert!(!config.output.join("work").exists());
}

#[test]
fn a_coverage_error_records_the_failed_attempt() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[one_site()], Arm::Minimal, 1, false);
    let checker = root.path().join("bin/leanchecker");
    let stub = fs::read_to_string(&checker).unwrap();
    fs::write(
        &checker,
        stub.replace(
            PROFILE,
            &format!("if [ ! -f omit.profile ]; then\n{PROFILE}\nfi"),
        ),
    )
    .unwrap();
    let text = "(fun (x : Type) => x) Prop";
    let error = fuzz::run_with_model(
        &config,
        || Ok("stub".into()),
        |_, _| {
            fs::write(config.output.join("work/omit.profile"), [])?;
            Ok(reply(text))
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("wrote no coverage profile"), "{error}");
    let attempts = lines(&config.output.join("attempts.jsonl"));
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["disposition"], "failed");
    assert_eq!(attempts[0]["reply"], text);
    assert_eq!(attempts[0]["tokens"], json!([10, 3]));
    assert_eq!(attempts[0]["error"], error);
    assert_eq!(attempts[0]["checked"], Value::Null);
    let regions = read_json(config.output.join("regions.json"));
    assert_eq!(regions.as_array().unwrap().len(), 3);
}

#[test]
fn a_final_digest_error_keeps_the_summary() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[one_site()], Arm::Minimal, 1, false);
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
    let summary = read_json(config.output.join("summary.json"));
    assert_eq!(summary["requests"], 1);
    assert_eq!(
        summary.as_object().unwrap().get("model_unchanged"),
        Some(&Value::Null)
    );
}

#[test]
fn setup_errors_stop_calibration_and_keep_the_failed_input() {
    for (check, entries, input) in [
        (1, "controls", "bad"),
        (2, "controls", "malformed"),
        (3, "seeds", "seed-0000"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = config(
            root.path(),
            &[one_site(), identity()],
            Arm::Minimal,
            1,
            false,
        );
        fail_on_check(
            &config.comparisons[&Comparison::ConLeche],
            check,
            CON_LECHE_SETUP_ERROR,
        );
        let error = fuzz::run_with_model(
            &config,
            || Ok("stub".into()),
            |_, _| unreachable!("failed calibration must stop generation"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("con-leche setup error"), "{error}");
        assert_eq!(checker_calls(&config), check);
        let log = read_json(config.output.join("calibration.json"));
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
        let config = config(root.path(), &[one_site()], Arm::Minimal, 2, true);
        fail_on_check(&root.path().join("bin").join(binary), 4, failure);
        let mut calls = 0;
        let error = fuzz::run_with_model(
            &config,
            || Ok("stub".into()),
            |_, _| {
                calls += 1;
                Ok(reply("(fun (x : Type) => x) Prop"))
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(&format!("{name} setup error")), "{error}");
        assert_eq!(calls, 1);
        let mut attempts = lines(&config.output.join("attempts.jsonl"));
        assert_eq!(attempts.len(), 1);
        let attempt = &mut attempts[0];
        assert_eq!(attempt["disposition"], "failed");
        assert_eq!(attempt["tokens"], json!([10, 3]));
        assert_eq!(attempt["error"], error);
        assert_eq!(attempt["admitted"], false);
        let checked: Checked = serde_json::from_value(attempt["checked"].take()).unwrap();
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
        let config = config(root.path(), &[one_site()], Arm::Minimal, 1, false);
        let check = 4 + repeat;
        fail_on_check(
            &config.comparisons[&Comparison::ConLeche],
            check,
            CON_LECHE_SETUP_ERROR,
        );
        let error = fuzz::run_with_model(
            &config,
            || Ok("stub".into()),
            |_, _| Ok(reply("let x : Type := Prop; x")),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            format!("con-leche setup error on repeat {repeat} of request 0")
        );
        assert_eq!(checker_calls(&config), check);
        let attempts = lines(&config.output.join("attempts.jsonl"));
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["disposition"], "checked");
        let leads = read_json(config.output.join("leads.json"));
        let lead = &leads[0];
        assert_eq!(lead["checked"], attempts[0]["checked"]);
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
        let mut config = config(root.path(), &[one_site()], Arm::Typed, 1, false);
        config
            .comparisons
            .retain(|&kind, _| with_nanoda && kind == Comparison::Nanoda);
        let summary = fuzz::run_with_model(
            &config,
            || Ok("stub".into()),
            |_, _| Ok(reply("let x : Type := Prop; x")),
        )
        .unwrap();
        let run = read_json(config.output.join("run.json"));
        assert_eq!(
            run["checkers"].as_object().unwrap().len(),
            1 + config.comparisons.len()
        );
        let mut attempts = lines(&config.output.join("attempts.jsonl"));
        let checked: Checked = serde_json::from_value(attempts[0]["checked"].take()).unwrap();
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
        one_site(),
        one_site(),
        "{".into(),
        ndjson(&[json!({"axiom": {"name": 0, "type": 0}})]),
        ndjson(&[json!({"def": {"name": 0, "type": 7, "value": 0}})]),
        identity(),
    ];
    let config = config(root.path(), &seeds, Arm::Minimal, 6, false);
    let summary =
        fuzz::run_with_model(&config, || Ok("stub".into()), |_, _| Ok(reply("Prop"))).unwrap();
    assert_eq!(summary.corpus, 2);
    let attempts = lines(&config.output.join("attempts.jsonl"));
    let first = sha256(seeds[0].as_bytes());
    assert_eq!(attempts.iter().filter(|a| a["parent"] == first).count(), 3);

    let report = read_json(config.output.join("calibration.json"));
    let rows = report["seeds"].as_array().unwrap();
    assert_eq!(rows.len(), seeds.len());
    assert_eq!(rows[0]["admitted"], true);
    assert_eq!(rows[0]["sites"], 1);
    assert_eq!(rows[0]["eligible_sites"], 1);
    for (row, reason) in rows[1..5].iter().zip([
        "duplicate",
        "parse_error",
        "unsupported_declaration",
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
    let edit = attempts
        .iter()
        .find(|a| a["parent"] == rows[5]["sha256"] && a["disposition"] == "checked")
        .unwrap();
    let hash = edit["mutant"].as_str().unwrap();
    let exported = lines(&config.output.join(format!("inputs/{hash}.ndjson")));
    // Preparing the type of Type creates a temporary successor level. The
    // replacement Prop needs no new level in the export.
    assert_eq!(
        exported
            .iter()
            .filter(|row| row.get("il").is_some())
            .count(),
        1
    );
}

#[test]
fn only_accepted_mutants_with_new_kernel_regions_grow_the_corpus() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[one_site()], Arm::Typed, 3, true);
    // The checkers disagree on the let. Both applications are accepted,
    // but only the first reaches a new region.
    let mut replies = [
        "let x : Type := Prop; x",
        "(fun (x : Type) => x) Prop",
        "(fun (x : Type) => (fun (y : Type) => y) x) Prop",
    ]
    .into_iter();
    let summary = fuzz::run_with_model(
        &config,
        || Ok("stub".into()),
        |_, _| Ok(reply(replies.next().unwrap())),
    )
    .unwrap();
    assert_eq!(
        summary.totals.verdicts["official=Accepted/nanoda=Accepted/con-leche=Accepted"],
        2
    );
    assert_eq!((summary.totals.admitted, summary.corpus), (1, 2));
    let attempts = lines(&config.output.join("attempts.jsonl"));
    assert_eq!(attempts[1]["admitted"], true);
}

#[test]
fn the_bundled_nanoda_is_rejected_before_calibration() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[one_site()], Arm::Typed, 1, false);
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
    let config = config(root.path(), &[one_site()], Arm::Minimal, 1, true);
    script(
        &root.path().join("bin/leanchecker"),
        &format!("{PROFILE}\necho 'Lean default kernel accepts the solution'"),
    );
    let error = fuzz::run_with_model(
        &config,
        || Ok("stub".into()),
        |_, _| unreachable!("failed calibration must stop generation"),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("oracle control"), "{error}");
    let report = read_json(config.output.join("calibration.json"));
    assert_eq!(report["controls"].as_array().unwrap().len(), 2);
    assert_eq!(report["seeds"], json!([]));
    assert_eq!(config.output.join("inputs").read_dir().unwrap().count(), 0);
    assert!(!config.output.join("attempts.jsonl").exists());
}

#[test]
fn arms_share_parents_sites_and_seeds_when_the_corpus_is_fixed() {
    let visits = |arm| {
        let root = tempfile::tempdir().unwrap();
        let seeds = [one_site(), identity()];
        let mut config = config(root.path(), &seeds, arm, 8, false);
        config.intents = vec![Intent::Same, Intent::Cost, Intent::Cost];
        let summary =
            fuzz::run_with_model(&config, || Ok("stub".into()), |_, _| Ok(reply("Prop"))).unwrap();
        assert_eq!(summary.intents.len(), 2);
        assert_eq!(
            summary.intents[&Intent::Same].requests + summary.intents[&Intent::Cost].requests,
            8
        );
        let attempts = lines(&config.output.join("attempts.jsonl"));
        let visit = |attempt: &Value| {
            (
                attempt["parent"].clone(),
                attempt["site"].clone(),
                attempt["seed"].clone(),
                attempt["intent"].clone(),
            )
        };
        attempts.iter().map(visit).collect::<Vec<_>>()
    };
    let minimal = visits(Arm::Minimal);
    assert_eq!(minimal.len(), 8);
    assert_eq!(minimal, visits(Arm::Typed));
    assert!(
        minimal
            .iter()
            .any(|visit| !visit.1["path"].as_array().unwrap().is_empty())
    );
    assert!(
        minimal.iter().any(|visit| visit.0 != minimal[0].0),
        "both seeds are visited"
    );
    assert!(
        minimal.iter().any(|visit| visit.3 != minimal[0].3),
        "requests draw different intents"
    );
}

#[test]
fn simplified_originals_never_reach_the_model() {
    let root = tempfile::tempdir().unwrap();
    let seed = one_site().replace(r#""meta":{"#, r#""meta":{"simplified":true,"#);
    let config = config(root.path(), &[seed], Arm::Typed, 1, false);
    let err =
        fuzz::run_with_model(&config, || Ok("stub".into()), |_, _| unreachable!()).unwrap_err();
    assert!(err.to_string().contains("no seed"));
    let log = read_json(config.output.join("calibration.json"));
    assert_eq!(log["seeds"][0]["eligible_sites"], 0);
    assert_eq!(log["seeds"][0]["skipped"]["reason"], "no_faithful_sites");
}

#[test]
fn raw_replies_and_frontend_failures_stay_in_the_log() {
    let root = tempfile::tempdir().unwrap();
    let cfg = config(root.path(), &[one_site()], Arm::Minimal, 3, false);
    let mut replies = [r#"{"replacement":"Prop"}"#, "fail frontend", "Prop"].into_iter();
    fuzz::run_with_model(
        &cfg,
        || Ok("stub".into()),
        |_, _| Ok(reply(replies.next().unwrap())),
    )
    .unwrap();
    let log = lines(&cfg.output.join("attempts.jsonl"));
    assert_eq!(log.len(), 3);
    for (r, disposition) in log.iter().zip(["invalid", "failed", "unchanged"]) {
        assert_eq!(r["tokens"], json!([10, 3]));
        assert_eq!(r["disposition"], disposition);
        assert!(r["checked"].is_null());
    }
}
