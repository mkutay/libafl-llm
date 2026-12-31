//! End-to-end campaigns with stub checkers and fixed model replies.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use libafl_llm::{
    Result,
    arms::{Arm, Intent},
    checkers::{Checked, Verdict},
    fuzz::{self, CheckerOptions, Config, Harness, SiteCheckConfig},
    model::{Model, Reply},
    mutator::{Attempt, Disposition, Outcome},
    ollama::Sampling,
    sha256,
    summary::Summary,
};
use serde_json::{Value, json};

// All exports reach region 1. Applications add region 2 and lets or extra declarations add region 3.
// The LLVM stubs pass this JSON through as the decoded profile.
const PROFILE: &str = r#"app=0; grep -q '"app"' input.ndjson && app=1
lete=0; grep -q -e letE -e extra input.ndjson && lete=1
printf '{"data":[{"functions":[{"name":"check","filenames":["/src/kernel/type_checker.cpp"],"regions":[[1,1,1,9,1,0,0,0],[2,1,2,9,%s,0,0,0],[3,1,3,9,%s,0,0,0]]}]}]}' $app $lete > "$LLVM_PROFILE_FILE""#;

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

const CHECKERS: [(&str, &str); 8] = [
    ("official", "kernel/leanchecker"),
    ("assertions", "kernel/leanchecker-assert"),
    ("con-leche", "lean/bin/con-leche"),
    ("con-ron", "lean/bin/con-ron"),
    ("paranoid", "lean/bin/leanchecker-paranoid"),
    ("release", "release/bin/leanchecker"),
    ("sanitizers", "kernel/leanchecker-sanitize"),
    ("sokonanoda", "kernel/sokonanoda"),
];

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const RELEASE_VERSION: &str = "4.38.0";
const RELEASE_COMMIT: &str = "abcdef0123456789abcdef0123456789abcdef01";
const TOOLCHAIN: &str = include_str!("../lean-toolchain");

/// A version that a build of the pinned toolchain reports.
fn pinned_version() -> String {
    let tag = TOOLCHAIN.trim().rsplit_once(':').unwrap().1;
    tag.strip_prefix('v')
        .map_or(format!("4.39.0-{tag}"), String::from)
}

fn lean(bin: &Path, version: &str, commit: &str) {
    script(
        &bin.join("lean"),
        &format!(
            r#"case "$*" in
--short-version) echo '{version}' ;;
--githash) echo '{commit}' ;;
"-s 524288 --run Main.lean") [ "$#" -eq 4 ] || exit 3; exec python3 -u "$0.py" "$0.json" ;;
*) exit 1 ;;
esac"#
        ),
    );
}

// Route JSON commands to the supplied fixtures. No term or export parsing.
fn worker(bin: &Path) {
    fs::write(
        bin.join("lean.py"),
        r#"
import json
import sys
from pathlib import Path

data = json.loads(Path(sys.argv[1]).read_text())
with Path(sys.argv[1]).with_name("starts").open("a") as starts:
    print("worker", file=starts)
retained = {}
current = None
for line in sys.stdin:
    request = json.loads(line)
    # A request without an argument is its name.
    operation, argument = (request, None) if isinstance(request, str) else next(iter(request.items()))
    if operation == "source":
        current = data.get(argument["text"])
        if current is None:
            print(json.dumps({"error": "invalid source"}), flush=True)
            continue
        Path("input.ndjson").write_text(current.get("whole", current["bytes"]))
        answer = "exported"
    elif operation == "whole":
        Path("input.ndjson").write_text(current.get("whole", current["bytes"]))
        answer = "exported"
    elif operation == "part":
        parent = retained[argument["parent"]]
        part = parent.get("parts", {}).get(argument["declaration"], parent["bytes"])
        Path("input.ndjson").write_text(part)
        answer = "exported"
    elif operation == "inspect":
        answer = current.get("inspect", {"sites": current["sites"]})
    elif operation == "remember":
        retained[argument] = current
        answer = "remembered"
    elif operation == "edit":
        parent = retained[argument["parent"]]
        answer = parent["replies"].get(argument["reply"], {"refused": {"invalid": "invalid term"}})
        if "bytes" in answer:
            current = dict(parent, bytes=answer["bytes"], whole=answer.get("whole", answer["bytes"]),
                           parts=answer.get("parts", {}))
            Path("input.ndjson").write_text(current["bytes"])
            answer = "exported"
    else:
        raise ValueError(operation)
    print(json.dumps(answer), flush=True)
"#,
    )
    .unwrap();
}

// The kernel with sanitizers runs only with the options that make a report abort it.
const SANITIZER_OPTIONS: &str = r#"[ "$ASAN_OPTIONS" = abort_on_error=1:detect_leaks=0:use_sigaltstack=0 ] || exit 2
[ "$UBSAN_OPTIONS" = abort_on_error=1:print_stacktrace=1 ] || exit 2"#;

// Only the release accepts a let, so a single let tests disagreement and rechecks.
const LEANCHECKER: &str = r#"[ "$#" -eq 2 ] && [ "$*" = "--from-export input.ndjson" ] || exit 2
if [ "$(tail -n 1 input.ndjson)" = "{" ]; then
    echo "uncaught exception: line 2: expected ',' or '}' (byte 1)" >&2
    exit 1
fi
if grep -Eq "$reject" input.ndjson; then
    printf "Lean default kernel rejects the solution: while replaying declaration 'f':\n(kernel) type mismatch\n"
    exit 1
fi
echo 'Lean default kernel accepts the solution'"#;

fn checkers(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let pinned = root.join("lean");
    let release = root.join("release");
    let kernel = root.join("kernel");
    let bin = pinned.join("bin");
    let latest = release.join("bin");
    for directory in [&bin, &latest, &kernel] {
        fs::create_dir_all(directory).unwrap();
    }
    lean(&bin, &pinned_version(), COMMIT);
    lean(&latest, RELEASE_VERSION, RELEASE_COMMIT);
    worker(&bin);
    script(
        &bin.join("lake"),
        r#"[ "$*" = build ] && [ -f Worker.lean ]"#,
    );

    let standard = format!("reject='REJECT|letE'\n{LEANCHECKER}");
    script(&bin.join("leanchecker-paranoid"), &standard);
    script(&kernel.join("leanchecker-assert"), &standard);
    script(
        &kernel.join("leanchecker-sanitize"),
        &format!("{SANITIZER_OPTIONS}\n{standard}"),
    );
    script(
        &latest.join("leanchecker"),
        &format!("reject=REJECT\n{LEANCHECKER}"),
    );
    script(
        &kernel.join("leanchecker"),
        &format!("{PROFILE}\n{standard}"),
    );
    for (name, rejection) in [("con-leche", "invalid"), ("con-ron", "rejected")] {
        script(
            &bin.join(name),
            &format!(
                r#"[ "$#" -eq 3 ] && [ "$*" = "--verified --jobs=1 input.ndjson" ] || exit 3
if [ "$(tail -n 1 input.ndjson)" = "{{" ]; then
    echo "{name}: invalid: input.ndjson:2: expected ','" >&2
    exit 1
fi
if grep -q -e REJECT -e letE input.ndjson; then
    echo '{name}: {rejection}: type mismatch' >&2
    exit 1
fi
if [ "{name}" = con-leche ] && grep -q '"axiom"' input.ndjson; then
    echo 'con-leche: not implemented yet: an axiom' >&2
    exit 2
fi
echo '{name}: accepted 1 declarations (--verified)'"#
            ),
        );
    }
    script(
        &kernel.join("sokonanoda"),
        r#"[ "$#" -eq 5 ] && [ "$*" = "--nat-extension --string-extension --axiom-allow-all --threads=1 input.ndjson" ] || exit 3
if [ "$(tail -n 1 input.ndjson)" = "{" ]; then
    printf 'EOF while parsing an object at line 2 column 0\n\nrun with `--help` for command-line options\n' >&2
    exit 1
fi
if grep -q -e REJECT -e letE input.ndjson; then
    echo 'rejected: type mismatch' >&2
    exit 1
fi
echo 'checked 1 declarations in 0.000s'"#,
    );
    script(&kernel.join("llvm-profdata"), r#"cp "$3" "$5""#);
    script(&kernel.join("llvm-cov"), r#"cat "${3#-instr-profile=}""#);
    let record = json!({
        "commit": COMMIT, "clang": "18", "flags": ["-O3"], "assertion_flags": ["-O3"],
        "sanitizer_flags": ["-O3"],
        "sokonanoda": {"repository": "repo", "revision": "abc", "rustc": "rustc 1.98.1"}
    });
    fs::write(kernel.join("kernel.json"), record.to_string()).unwrap();
    (pinned, release, kernel)
}

#[test]
fn check_exports_runs_the_selected_checkers_on_each_path() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let (lean, release, kernel) = checkers(root);
    script(
        &kernel.join("leanchecker"),
        r#"[ ! -e "$LLVM_PROFILE_FILE" ] || exit 2
touch "$LLVM_PROFILE_FILE"
echo 'Lean default kernel accepts the solution'
printf diagnostic >&2"#,
    );
    fs::write(root.join("first export"), HEADER).unwrap();
    fs::write(root.join("second"), "{\n").unwrap();
    let run = |args: &[&str], paths: &str| {
        let input = root.join("paths");
        fs::write(&input, paths).unwrap();
        Command::new(env!("CARGO_BIN_EXE_libafl-llm"))
            .current_dir(root)
            .env("LIBAFL_LLM_LEAN", &lean)
            .env("LIBAFL_LLM_KERNEL", &kernel)
            .env_remove("LIBAFL_LLM_RELEASE")
            .arg("check-exports")
            .args(args)
            .stdin(Stdio::from(fs::File::open(input).unwrap()))
            .output()
            .unwrap()
    };
    let output = run(
        &["--checkers", "con-ron,official"],
        "first export\n\nsecond\n",
    );
    assert!(output.status.success(), "{output:?}");
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(row.as_object().unwrap().len(), 2);
        let official = &row["official"];
        assert_eq!(official["verdict"], "accepted");
        assert!(official["seconds"].is_number());
        assert_eq!(
            official["output"],
            "Lean default kernel accepts the solution\n\ndiagnostic"
        );
    }
    assert_eq!(rows[0]["con-ron"]["verdict"], "accepted");
    assert_eq!(rows[1]["con-ron"]["verdict"], "parse_error");

    let output = run(&["--checkers", "release"], "missing\n");
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("unknown checker 'release'") && error.contains("official"),
        "{error}"
    );
    let output = run(&["--release", release.to_str().unwrap()], "first export\n");
    assert!(output.status.success(), "{output:?}");
    let all: Value = serde_json::from_slice(&output.stdout).unwrap();
    for (name, _) in CHECKERS {
        assert_eq!(all[name]["verdict"], "accepted", "{name}");
    }

    let output = run(&[], "missing\n");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing"));
}

// Fixtures name the worker's canned answers for one source. Their export
// bytes are opaque to the stub worker and the Rust campaign.
const HEADER: &str = "{\"meta\":{\"format\":{\"version\":\"3.2.0\"}}}\n";
/// One declaration with one site.
const ONE_SITE: &str = "Prop";
/// As `ONE_SITE`, but the con-leche stub declines exports that mention axioms.
const AXIOM: &str = "axiom";
/// Two declarations, of which only the first has an eligible site.
const ONE_OF_TWO: &str = "two";
/// Two declarations with eligible sites, two of them under binders.
const TWO_TARGETS: &str = "two targets";
const SITE_SAMPLE: &str = "site sample";
const BAD_EDITS: &str = "bad edits";
/// One declaration with five sites, two of them eligible.
const IDENTITY: &str = "id";
/// One declaration with a universe-level site.
const LEVEL_SITE: &str = "level site";
/// One declaration with a site but no eligible one.
const NO_ELIGIBLE: &str = "no eligible site";
const BETA: &str = "(fun (x : Type) => x) Prop";
const LET: &str = "let x : Type := Prop; x";
const NESTED: &str = "(fun (x : Type) => (fun (y : Type) => y) x) Prop";

fn export_bytes(fixture: &str) -> String {
    format!("{HEADER}{}\n", json!({"fixture": fixture}))
}

fn prepared(
    declaration: &str,
    original: &str,
    root: &str,
    path: &[&str],
    locals: &[&str],
) -> Value {
    json!({
        "site": {"declaration": declaration, "root": root, "path": path, "depth": locals.len()},
        "kind": "term",
        "original": original, "universes": [], "locals": locals, "context": "#check (Type)\n\n",
    })
}

fn fixture(name: &str) -> Value {
    let prop = prepared("first", "Prop", "value", &[], &[]);
    let id = prepared("id", "x2", "value", &["lamBody", "lamBody"], &["x1", "x2"]);
    let domain = prepared("id", "x1", "type", &["forallBody", "forallType"], &["x1"]);
    let (targets, sites, eligible) = match name {
        ONE_SITE | AXIOM => (1, 1, json!([[prop]])),
        ONE_OF_TWO => (2, 2, json!([[prop]])),
        TWO_TARGETS => (2, 4, json!([[id, domain], [prop]])),
        SITE_SAMPLE => {
            let body = prepared("id", "x1", "value", &["lamBody", "lamType"], &["x1"]);
            (2, 4, json!([[id, domain, body], [prop]]))
        }
        BAD_EDITS => {
            let invalid = prepared("bad", "bad term", "type", &[], &[]);
            let error = prepared("bad", "fail frontend", "value", &[], &[]);
            (2, 3, json!([[invalid, error], [prop]]))
        }
        IDENTITY => (1, 5, json!([[id, domain]])),
        LEVEL_SITE => {
            let lvl = json!({
                "site": {
                    "declaration": "poly",
                    "root": "value",
                    "path": ["function", {"constLevel": 0}],
                    "depth": 1,
                },
                "kind": "level",
                "original": "u_1",
                "universes": ["u_1", "u_2"],
                "locals": ["x1"],
                "context": "universe u_1 u_2\nvariable (x1 : Sort u_1)\n\n-- Term whose universe level is being replaced\n#check (@Eq.refl.{u_1})\n\n",
            });
            (1, 2, json!([[lvl]]))
        }
        NO_ELIGIBLE => (1, 1, json!([])),
        "reject" => (0, 0, json!([])),
        _ => panic!("unknown fixture {name}"),
    };
    let bytes = export_bytes(name);
    let app = json!({"bytes": format!("{bytes}{{\"app\":true}}\n")});
    let let_ = json!({"bytes": format!("{bytes}{{\"letE\":true}}\n")});
    let wrapper = json!({"bytes": format!("{bytes}{{\"app\":\"wrapper\"}}\n")});
    let mut fixture = json!({
        "bytes": bytes,
        "sites": {"targets": targets, "sites": sites, "eligible": eligible},
        "replies": {
            "Prop": {"refused": "unchanged"},
            "x1": {"refused": "unchanged"},
            "x2": {"refused": "unchanged"},
            "List.nil": {"refused": {"outOfScope": "Unknown identifier `List.nil`"}},
            "fail frontend": {"error": "worker error"},
            BETA: app,
            "(fun (y : Type) => y) Prop": app,
            LET: let_,
            "Type": let_,
            NESTED: {"bytes": format!("{bytes}{{\"app\":\"nested\"}}\n")},
            "let y := (Prop :); @y": wrapper,
            "u_1": {"refused": "unchanged"},
            "0": let_,
            "1": app,
            "2": let_,
            "u_2": app,
            "max (u_1) 0": wrapper,
        },
    });
    if name == SITE_SAMPLE {
        fixture["replies"]["let y := (x1 :); @y"] = app;
        fixture["replies"]["let y := (x2 :); @y"] = let_;
    }
    fixture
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

fn write_manifest(path: &Path, sources: impl IntoIterator<Item = (String, String)>) {
    let mut files = BTreeMap::new();
    for (file, text) in sources {
        fs::write(path.parent().unwrap().join(&file), &text).unwrap();
        files.insert(file, sha256(text.as_bytes()));
    }
    fs::write(path, json!({"files": files}).to_string()).unwrap();
}

fn config(root: &Path, seeds: &[&str], arm: Arm, requests: u64, grow: bool) -> Config {
    let (lean, release, kernel) = checkers(root);
    let candidates = root.join("seeds.json");
    let mut sources = Vec::new();
    let mut exports = BTreeMap::new();
    for (i, bytes) in seeds.iter().enumerate() {
        let text = format!("def seed{i} : Type := Prop\n");
        sources.push((format!("seed-{i:04}.lean"), text.clone()));
        exports.insert(text, fixture(bytes));
    }
    write_manifest(&candidates, sources);
    let controls = root.join("controls.json");
    let reject = format!("{HEADER}{{\"REJECT\":true}}\n");
    let bad = "def bad : Prop := Type\n";
    write_manifest(&controls, [("bad.lean".into(), bad.into())]);
    let mut control = fixture("reject");
    control["bytes"] = json!(reject);
    exports.insert(bad.to_owned(), control);
    fs::write(
        lean.join("bin/lean.json"),
        serde_json::to_vec(&exports).unwrap(),
    )
    .unwrap();
    Config {
        harness: Harness {
            seeds: candidates,
            group: "seed-".into(),
            controls,
            checkers: CheckerOptions {
                lean,
                release: Some(release),
                kernel,
                checker_timeout_ms: 5_000,
            },
            output: root.join("runs/run"),
            worker_timeout_ms: 60_000,
        },
        arm,
        intents: Intent::ALL.to_vec(),
        requests: requests.try_into().unwrap(),
        seed: 1,
        grow,
        floor: true,
        model: "test-model".into(),
        ollama: "fixture".into(),
        model_timeout_ms: 15_000,
        sampling: Sampling {
            temperature: 0.2,
            top_p: 0.8,
            num_ctx: 4096.try_into().unwrap(),
            num_predict: 256.try_into().unwrap(),
            stop_at_blank_line: false,
        },
    }
}

#[derive(Default)]
struct Replay {
    replies: VecDeque<Result<Reply>>,
    requests: Vec<(String, u32)>,
    offline_after_reply: bool,
}

impl Model for Replay {
    fn digest(&self) -> Result<String> {
        if self.offline_after_reply && !self.requests.is_empty() {
            return Err("model server unavailable".into());
        }
        Ok("stub".into())
    }

    fn generate(&mut self, prompt: &str, seed: u32) -> Result<Reply> {
        self.requests.push((sha256(prompt.as_bytes()), seed));
        self.replies.pop_front().expect("unexpected model request")
    }
}

fn replay(config: &Config, replies: &[&str]) -> Result<Summary> {
    // An empty slice asserts that calibration stops before the first request.
    let mut model = Replay {
        replies: replies.iter().map(|text| Ok(reply(text))).collect(),
        ..Replay::default()
    };
    fuzz::run(config, &mut model)
}

fn attempts(config: &Config) -> Vec<Attempt> {
    fs::read_to_string(config.harness.output.join("attempts.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The mutant of a checked or repeated attempt.
fn mutant(attempt: &Attempt) -> &String {
    match &attempt.outcome {
        Outcome::Checked { mutant, .. } | Outcome::Duplicate { mutant } => mutant,
        outcome => panic!("{outcome:?}"),
    }
}

/// The error and partial results of a mutant whose check failed.
fn failed_check<'a>(config: &Config, attempt: &'a Attempt) -> (&'a String, Option<&'a Checked>) {
    let Outcome::Failed {
        error,
        mutant: Some(mutant),
        checked,
    } = &attempt.outcome
    else {
        panic!("{:?}", attempt.outcome);
    };
    let input = config
        .harness
        .output
        .join(format!("inputs/{mutant}.ndjson"));
    assert!(input.exists());
    (error, checked.as_deref())
}

fn output(config: &Config, name: &str) -> Value {
    serde_json::from_slice(&fs::read(config.harness.output.join(name)).unwrap()).unwrap()
}

fn customize_seed(config: &Config, change: impl FnOnce(&mut Value)) {
    let table = config.harness.checkers.lean.join("bin/lean.json");
    let mut exports: Value = serde_json::from_slice(&fs::read(&table).unwrap()).unwrap();
    change(&mut exports["def seed0 : Type := Prop\n"]);
    fs::write(table, serde_json::to_vec(&exports).unwrap()).unwrap();
}

/// Inject a failure on a particular export check, preserving the stub's usual responses.
fn fail_on_check(path: &Path, check: usize, failure: &str) {
    let stub = fs::read_to_string(path).unwrap();
    let body = stub.strip_prefix("#!/bin/sh\n").unwrap();
    script(
        path,
        &format!(
            r#"count=0
[ ! -f checker-calls ] || read -r count < checker-calls
count=$((count + 1))
printf '%s\n' "$count" > checker-calls
if [ "$count" -eq {check} ]; then
    {failure}
fi
{body}"#
        ),
    );
}

fn checker_calls(config: &Config) -> usize {
    fs::read_to_string(config.harness.output.join("work/checker-calls"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

const CON_LECHE_SETUP_ERROR: &str = r#"echo 'con-leche: unknown option "--fast"' >&2; exit 3"#;

fn site_command(config: &Config) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_libafl-llm"));
    command
        .env_remove("LIBAFL_LLM_LEAN")
        .env_remove("LIBAFL_LLM_RELEASE")
        .env_remove("LIBAFL_LLM_KERNEL")
        .arg("check-sites");
    if let Some(release) = &config.harness.checkers.release {
        command.arg("--release").arg(release);
    }
    for (flag, path) in [
        ("--lean", &config.harness.checkers.lean),
        ("--kernel", &config.harness.checkers.kernel),
        ("--output", &config.harness.output),
        ("--seeds", &config.harness.seeds),
        ("--controls", &config.harness.controls),
    ] {
        command.arg(flag).arg(path);
    }
    command
}

fn rows(config: &Config, file: &str) -> Vec<Value> {
    fs::read_to_string(config.harness.output.join(file))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn sites(config: &Config) -> Vec<Value> {
    rows(config, "sites.jsonl")
}

#[test]
fn check_sites_round_trips_the_corpus_and_samples_each_root() {
    let root = tempfile::tempdir().unwrap();
    let config = config(
        root.path(),
        &[SITE_SAMPLE, SITE_SAMPLE, NO_ELIGIBLE, AXIOM],
        Arm::Typed,
        1,
        false,
    );
    let result = site_command(&config).output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(String::from_utf8(result.stdout).unwrap().lines().count(), 1);
    let run = output(&config, "run.json");
    assert_eq!(run["schema_version"], 9);
    let parts = rows(&config, "parts.jsonl");
    assert_eq!(parts.len(), 1);
    assert_eq!(
        parts[0]["comparisons"]["con-leche"]["verdict"],
        "unsupported"
    );
    assert_eq!(run["wrappers"], 1);
    assert_eq!(run["frontend"]["timeout_ms"], 60_000);
    assert_eq!(run["checker_timeout_ms"], 30_000);
    assert!(run.get("model").is_none() && run.get("model_digest").is_none());
    assert!(config.harness.output.join("regions.json").exists());
    assert_eq!(
        output(&config, "calibration.json")["seeds"][1]["admitted"],
        false
    );

    let rows = sites(&config);
    let expected = [
        (0, "id", "value", Some("x2")),
        (0, "id", "type", Some("x1")),
        (0, "id", "value", None),
        (0, "first", "value", Some("Prop")),
        (3, "first", "value", Some("Prop")),
    ];
    assert_eq!(rows.len(), expected.len());
    for (row, (seed, declaration, root, original)) in rows.iter().zip(expected) {
        let source = if seed == 0 { SITE_SAMPLE } else { AXIOM };
        assert_eq!(row["parent"], sha256(export_bytes(source).as_bytes()));
        assert_eq!(row["seed"], format!("seed-{seed:04}"));
        assert_eq!(row["site"]["declaration"], declaration);
        assert_eq!(row["site"]["root"], root);
        assert_eq!(row["round_trip"], json!({"disposition": "unchanged"}));
        let Some(original) = original else {
            assert!(row.get("wrapper").is_none());
            continue;
        };
        let wrapper = &row["wrapper"];
        assert_eq!(wrapper["reply"], format!("let y := ({original} :); @y"));
        assert_eq!(wrapper["disposition"], "checked");
        let hash = wrapper["mutant"].as_str().unwrap();
        let bytes = fs::read(config.harness.output.join(format!("inputs/{hash}.ndjson"))).unwrap();
        assert_eq!(sha256(&bytes), hash);
        let checked = &wrapper["checked"];
        let verdict = if original == "x2" {
            "rejected"
        } else {
            "accepted"
        };
        assert_eq!(checked["official"]["verdict"], verdict);
        assert_eq!(checked["comparisons"]["assertions"]["verdict"], verdict);
        assert_eq!(checked["comparisons"]["con-ron"]["verdict"], verdict);
        assert_eq!(checked["comparisons"]["release"]["verdict"], "accepted");
        assert_eq!(checked["comparisons"]["paranoid"]["verdict"], verdict);
        assert_eq!(checked["comparisons"]["sanitizers"]["verdict"], verdict);
        assert_eq!(checked["comparisons"]["sokonanoda"]["verdict"], verdict);
        if source == AXIOM {
            assert_eq!(
                checked["comparisons"]["con-leche"]["verdict"],
                "unsupported"
            );
        } else {
            assert_eq!(checked["comparisons"]["con-leche"]["verdict"], verdict);
        }
    }
    let totals = output(&config, "check.json");
    assert_eq!(totals["admitted_seeds"], 2);
    assert_eq!(totals["eligible_sites"], 5);
    assert_eq!(totals["round_trips"], json!({"unchanged": 5}));
    assert_eq!(totals["wrappers_sampled"], 4);
    assert_eq!(totals["wrappers"], json!({"checked": 4}));
    assert_eq!(
        totals["verdicts"],
        json!({
            "official": {"accepted": 3, "rejected": 1},
            "assertions": {"accepted": 3, "rejected": 1},
            "con-leche": {"accepted": 2, "rejected": 1, "unsupported": 1},
            "con-ron": {"accepted": 3, "rejected": 1},
            "paranoid": {"accepted": 3, "rejected": 1},
            "release": {"accepted": 4},
            "sanitizers": {"accepted": 3, "rejected": 1},
            "sokonanoda": {"accepted": 3, "rejected": 1}
        })
    );
    assert_eq!(totals["leads"], 1);
    assert!(totals["seconds"].as_f64().unwrap() > 0.0);
}

#[test]
fn round_trip_errors_are_reported_after_checking_every_site() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[BAD_EDITS], Arm::Typed, 1, false);
    let result = site_command(&config)
        .args(["--wrappers", "0"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("1/3 round trips unchanged"));
    let rows = sites(&config);
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.get("wrapper").is_none()));
    assert_eq!(
        rows[0]["round_trip"],
        json!({"disposition":"invalid", "error":"invalid term"})
    );
    assert_eq!(
        rows[1]["round_trip"],
        json!({"disposition":"failed", "error":"worker error"})
    );
    assert_eq!(rows[2]["round_trip"]["disposition"], "unchanged");
    let totals = output(&config, "check.json");
    assert_eq!(
        totals["round_trips"],
        json!({"invalid":1,"failed":1,"unchanged":1})
    );
    assert_eq!(totals["wrappers_sampled"], 0);
    assert_eq!(totals["wrappers"], json!({}));
    assert_eq!(
        totals["verdicts"],
        json!({
            "official": {}, "assertions": {}, "con-leche": {}, "con-ron": {},
            "paranoid": {}, "release": {}, "sanitizers": {}, "sokonanoda": {}
        })
    );
}

#[test]
fn missing_wrapper_exports_fail_the_check() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[IDENTITY], Arm::Typed, 1, false);
    let result = site_command(&config).output().unwrap();
    assert_eq!(result.status.code(), Some(2));
    let totals = output(&config, "check.json");
    assert_eq!(totals["round_trips"], json!({"unchanged":2}));
    assert_eq!(totals["wrappers"], json!({"invalid":2}));
    for row in sites(&config) {
        assert_eq!(row["wrapper"]["error"], "invalid term");
        assert_eq!(row["wrapper"]["checked"], Value::Null);
    }
}

#[test]
fn wrapper_setup_errors_stop_the_site_check() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[SITE_SAMPLE], Arm::Typed, 1, false);
    fail_on_check(
        &config.harness.checkers.lean.join("bin/con-leche"),
        4,
        CON_LECHE_SETUP_ERROR,
    );
    let error = fuzz::check_sites(&SiteCheckConfig {
        harness: config.harness.clone(),
        wrappers: 1,
    })
    .unwrap_err();
    assert!(error.to_string().contains("con-leche setup error"));
    assert_eq!(checker_calls(&config), 4);
    assert_eq!(sites(&config).len(), 1);
    assert!(!config.harness.output.join("check.json").exists());
}

fn assert_binary(record: &Value, path: &Path) {
    assert_eq!(record["path"], json!(path.canonicalize().unwrap()));
    assert_eq!(record["sha256"], sha256(&fs::read(path).unwrap()));
}

#[test]
fn run_records_the_configuration_and_toolchain() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Typed, 1, false);
    replay(&config, &["Prop"]).unwrap();
    let run = output(&config, "run.json");
    assert_eq!(run["schema_version"], 9);
    assert_eq!(run["seeds"], json!(config.harness.seeds));
    assert_eq!(run["group"], config.harness.group);
    assert_eq!(run["controls"], json!(config.harness.controls));
    assert_eq!(run["seed_revision"], Value::Null);
    assert_eq!(run["control_revision"], Value::Null);
    assert_eq!(run["model"], config.model);
    assert_eq!(run["model_digest"], "stub");
    assert_eq!(run["ollama"], config.ollama);
    assert_eq!(run["model_timeout_ms"], 15_000);
    assert_eq!(run["checker_timeout_ms"], 5_000);
    assert_eq!(run["requests"], 1);
    assert_eq!(run["arm"], "typed");
    assert_eq!(run["intents"], json!(config.intents));
    assert_eq!(run["grow"], false);
    assert_eq!(run["floor"], true);
    assert_eq!(run["seed"], config.seed);
    assert_eq!(run["frontend"]["timeout_ms"], 60_000);
    assert_binary(
        &run["frontend"]["binary"],
        &config.harness.checkers.lean.join("bin/lean"),
    );
    let release = config.harness.checkers.lean.canonicalize().unwrap();
    assert_eq!(
        run["frontend"]["env"],
        json!({"LEAN_SYSROOT": release, "LEAN_PATH": ".lake/build/lib/lean"})
    );
    for field in [
        "output",
        "lean",
        "release",
        "kernel",
        "comparisons",
        "llvm",
        "timeout",
        "checker_timeout",
        "worker_timeout",
        "model_timeout",
    ] {
        assert!(run.get(field).is_none(), "unexpected config field {field}");
    }
    assert_eq!(
        run["frontend"]["source_sha256"]["Worker.lean"],
        sha256(include_bytes!("../worker/Worker.lean"))
    );
    assert_eq!(
        run["sampling"],
        json!({
            "temperature": 0.2,
            "top_p": 0.8,
            "num_ctx": 4096,
            "num_predict": 256,
            "stop_at_blank_line": false,
        })
    );
    let checkers = &run["checkers"];
    assert_eq!(checkers.as_object().unwrap().len(), CHECKERS.len());
    for (name, path) in CHECKERS {
        let checker = &checkers[name];
        assert_binary(checker, &root.path().join(path));
        if name == "sokonanoda" {
            assert_eq!(checker.as_object().unwrap().len(), 7);
            assert_eq!(checker["repository"], "repo");
            assert_eq!(checker["revision"], "abc");
            assert_eq!(checker["rustc"], "rustc 1.98.1");
            assert!(checker.get("version").is_none() && checker.get("commit").is_none());
        } else {
            assert_eq!(checker.as_object().unwrap().len(), 6, "{name}");
            let (version, commit) = if name == "release" {
                (RELEASE_VERSION.to_owned(), RELEASE_COMMIT)
            } else {
                (pinned_version(), COMMIT)
            };
            assert_eq!(checker["version"], version, "{name}");
            assert_eq!(checker["commit"], commit, "{name}");
        }
        let args = match name {
            "con-leche" | "con-ron" => json!(["--verified", "--jobs=1", "input.ndjson"]),
            "sokonanoda" => json!([
                "--nat-extension",
                "--string-extension",
                "--axiom-allow-all",
                "--threads=1",
                "input.ndjson"
            ]),
            _ => json!(["--from-export", "input.ndjson"]),
        };
        assert_eq!(checker["args"], args, "{name}");
        let env = match name {
            "official" => json!({"LLVM_PROFILE_FILE": "official.profraw"}),
            "sanitizers" => json!({
                "ASAN_OPTIONS": "abort_on_error=1:detect_leaks=0:use_sigaltstack=0",
                "UBSAN_OPTIONS": "abort_on_error=1:print_stacktrace=1"
            }),
            _ => json!({}),
        };
        assert_eq!(checker["env"], env, "{name}");
    }
    for tool in ["llvm-profdata", "llvm-cov"] {
        let field = tool.replace('-', "_");
        assert_binary(
            &run["coverage"][field],
            &config.harness.checkers.kernel.join(tool),
        );
    }
    assert_eq!(
        run["coverage"]["kernel"],
        json!({
            "commit": COMMIT, "clang": "18", "flags": ["-O3"], "assertion_flags": ["-O3"],
            "sanitizer_flags": ["-O3"]
        })
    );

    let calibration = output(&config, "calibration.json");
    assert_eq!(
        fs::read_to_string(config.harness.checkers.lean.join("bin/starts")).unwrap(),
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
    for (index, verdict) in [(0, "rejected"), (1, "parse_error")] {
        let checked = &calibration["controls"][index]["checked"];
        assert_eq!(checked["official"]["verdict"], verdict);
        for (name, _) in &CHECKERS[1..] {
            assert_eq!(checked["comparisons"][name]["verdict"], verdict, "{name}");
        }
    }
    assert_eq!(
        calibration["seeds"][0]["sha256"],
        sha256(export_bytes(ONE_SITE).as_bytes())
    );
    assert!(!config.harness.output.join("work").exists());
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
    let mut model = Replay::default();
    for (reply, outcome) in cases {
        let text = reply.as_ref().ok().map(|r| r.text.clone());
        let tokens = reply.as_ref().ok().and_then(Reply::tokens);
        expected.push((text, outcome, tokens));
        *counts.entry(outcome).or_default() += 1;
        model.replies.push_back(reply);
    }
    let summary = fuzz::run(&config, &mut model).unwrap();

    let log = attempts(&config);
    assert_eq!(log.len(), config.requests.get() as usize);
    assert_eq!(log.len(), expected.len());
    assert_eq!(log.len(), model.requests.len());
    for (i, (attempt, (text, outcome, tokens))) in log.iter().zip(expected).enumerate() {
        let (hash, seed) = &model.requests[i];
        let request = &attempt.request;
        assert_eq!(request.number, i);
        assert_eq!(&request.prompt, hash);
        assert_eq!(request.seed, *seed);
        assert_eq!(request.reply, text);
        assert_eq!(attempt.outcome.disposition(), outcome);
        assert_eq!(request.tokens, tokens);
        assert_eq!(request.parent, log[0].request.parent);
        if outcome == Checked {
            let hash = mutant(attempt);
            let input = config.harness.output.join(format!("inputs/{hash}.ndjson"));
            assert_eq!(sha256(&fs::read(input).unwrap()), *hash);
        }
    }
    let error = |i: usize| match &log[i].outcome {
        Outcome::Failed { error, .. } | Outcome::OutOfScope { error } => error.as_str(),
        outcome => panic!("{outcome:?}"),
    };
    assert_eq!(error(3), "Unknown identifier `List.nil`");
    assert_eq!(error(4), "generation failed");
    assert_eq!(mutant(&log[5]), mutant(&log[0]));
    assert_eq!(error(6), "the reply reached the token limit");
    assert_eq!(error(7), "the model returned an incomplete reply");

    let totals = summary.totals;
    assert_eq!((totals.prompt_tokens, totals.output_tokens), (90, 27));
    assert_eq!(totals.requests_missing_tokens, 2);
    assert_eq!(totals.dispositions, counts);
    assert_eq!(summary.model_unchanged, Some(true));
    let path = config
        .harness
        .output
        .join(format!("prompts/{}.txt", log[0].request.prompt));
    let prompt = fs::read_to_string(path).unwrap();
    assert_eq!(sha256(prompt.as_bytes()), log[0].request.prompt);
    assert!(prompt.contains("#check (Type)\n\nexample :=\n  Prop\n"));
    assert!(!prompt.contains("JSON"));
}

const ALL_ACCEPTED: &str = "official=Accepted/assertions=Accepted/con-leche=Accepted/con-ron=Accepted/paranoid=Accepted/release=Accepted/sanitizers=Accepted/sokonanoda=Accepted";

#[test]
fn the_summary_counts_verdicts_regions_and_leads() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Typed, 2, false);
    replay(&config, &[BETA, LET]).unwrap();
    let summary = output(&config, "summary.json");
    assert_eq!(
        summary["verdicts"],
        json!({
            ALL_ACCEPTED: 1,
            "official=Rejected/assertions=Rejected/con-leche=Rejected/con-ron=Rejected/paranoid=Rejected/release=Accepted/sanitizers=Rejected/sokonanoda=Rejected": 1
        })
    );
    assert_eq!(summary["partial_runs"], 0);
    assert_eq!(summary["admitted"], 0);
    assert_eq!(summary["corpus"], 1);
    assert_eq!(summary["kernel_regions"], 3);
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
    let profile = log[0].outcome.checked().unwrap().coverage.as_ref().unwrap();
    assert_eq!(profile.regions, [0, 1]);
    assert_eq!(profile.executions, 2);
    let disagreement = log[1].outcome.checked().unwrap();
    assert_eq!(
        disagreement.kernel_error.as_deref(),
        Some("(kernel) type mismatch")
    );
    assert!(disagreement.lead());
}

#[test]
fn the_trivial_floor_tries_each_constant_once_at_every_visited_site() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE, IDENTITY], Arm::Minimal, 6, false);
    replay(&config, &[BETA, "Prop", "Prop", "Prop", "Prop", "Prop"]).unwrap();
    let mut visited = Vec::new();
    for Attempt { request, .. } in attempts(&config) {
        let visit = (request.parent, request.site);
        if !visited.contains(&visit) {
            visited.push(visit);
        }
    }
    assert!(visited.len() < 6);
    let mut expected = Vec::new();
    for (parent, site) in &visited {
        let nearest = (site.depth > 0).then(|| format!("x{}", site.depth));
        for reply in ["Prop", "Type", "fun (x : Prop) => x"]
            .map(str::to_owned)
            .into_iter()
            .chain(nearest)
        {
            expected.push(json!({"parent": parent, "site": site, "reply": reply}));
        }
    }
    let floor = output(&config, "floor.json");
    let rows = floor.as_array().unwrap();
    let asked =
        |row: &Value| json!({"parent": row["parent"], "site": row["site"], "reply": row["reply"]});
    assert_eq!(rows.iter().map(asked).collect::<Vec<_>>(), expected);

    // The official stub rejects the export of `Type`. No other checker reads it.
    let rejected = rows.iter().find(|row| row["reply"] == "Type").unwrap();
    assert_eq!(rejected["disposition"], "checked");
    assert_eq!(rejected["checked"]["official"]["verdict"], "rejected");
    assert_eq!(rejected["checked"]["coverage"]["complete"], true);
    assert_eq!(rejected["checked"]["comparisons"], json!({}));
    let unchanged = rows.iter().find(|row| row["reply"] == "Prop").unwrap();
    assert_eq!(unchanged["disposition"], "unchanged");
}

#[test]
fn universe_level_sites_wrap_with_max_zero_and_use_level_constants_for_the_floor() {
    let root = tempfile::tempdir().unwrap();
    let check_cfg = config(root.path(), &[LEVEL_SITE], Arm::Typed, 1, false);
    let summary = fuzz::check_sites(&SiteCheckConfig {
        harness: check_cfg.harness.clone(),
        wrappers: 1,
    })
    .unwrap();
    assert_eq!(summary.admitted_seeds, 1);
    assert_eq!(summary.eligible_sites, 1);
    assert_eq!(summary.wrappers_sampled, 1);
    let site_rows = sites(&check_cfg);
    assert_eq!(site_rows[0]["wrapper"]["reply"], "max (u_1) 0");
    assert_eq!(site_rows[0]["wrapper"]["disposition"], "checked");

    let run_root = tempfile::tempdir().unwrap();
    let campaign_cfg = config(run_root.path(), &[LEVEL_SITE], Arm::Typed, 2, false);
    replay(&campaign_cfg, &["1", "u_1"]).unwrap();
    let floor = output(&campaign_cfg, "floor.json");
    let replies: Vec<_> = floor
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["reply"].as_str().unwrap())
        .collect();
    assert_eq!(replies, ["0", "1", "2", "u_2"]);
}

#[test]
fn a_campaign_can_finish_without_measuring_the_trivial_floor() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
    config.floor = false;
    replay(&config, &["Prop"]).unwrap();
    let run = output(&config, "run.json");
    assert_eq!(run["schema_version"], 9);
    assert_eq!(run["floor"], false);
    assert!(!config.harness.output.join("floor.json").exists());
    assert!(config.harness.output.join("summary.json").is_file());
}

#[test]
fn a_coverage_error_records_the_failed_attempt() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
    // Controls and seed produce profiles. The first mutant exits without one.
    fail_on_check(
        &config.harness.checkers.kernel.join("leanchecker"),
        4,
        "echo 'Lean default kernel accepts the solution'; exit 0",
    );
    let error = replay(&config, &[BETA]).unwrap_err().to_string();
    assert!(error.contains("wrote no coverage profile"), "{error}");
    let log = attempts(&config);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].request.reply.as_deref(), Some(BETA));
    assert_eq!(log[0].request.tokens, Some([10, 3]));
    let (reason, checked) = failed_check(&config, &log[0]);
    assert_eq!(*reason, error);
    assert!(checked.is_none());
    assert_eq!(output(&config, "regions.json").as_array().unwrap().len(), 3);
}

#[test]
fn a_final_digest_error_keeps_the_summary() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
    let mut model = Replay {
        replies: [Ok(reply("Prop"))].into(),
        offline_after_reply: true,
        ..Replay::default()
    };
    let error = fuzz::run(&config, &mut model).unwrap_err().to_string();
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
            &config.harness.checkers.lean.join("bin/con-leche"),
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
        assert!(config.harness.output.join("regions.json").exists());
    }
}

#[test]
fn setup_errors_stop_model_requests_and_keep_the_failed_attempt() {
    for (comparisons, (name, binary)) in CHECKERS.into_iter().enumerate() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 2, true);
        let failure = match name {
            "con-leche" => CON_LECHE_SETUP_ERROR,
            "con-ron" => "echo 'con-ron: input.ndjson: No such file or directory' >&2; exit 3",
            "sokonanoda" => {
                r#"printf 'Failed to open export file: No such file or directory\n\nrun with `--help` for command-line options\n' >&2; exit 1"#
            }
            _ => "echo 'uncaught exception: permission denied (error code: 13)' >&2; exit 1",
        };
        fail_on_check(&root.path().join(binary), 4, failure);
        let error = replay(&config, &[BETA]).unwrap_err().to_string();
        assert!(error.contains(&format!("{name} setup error")), "{error}");
        let log = attempts(&config);
        assert_eq!(log.len(), 1);
        let attempt = &log[0];
        assert_eq!(attempt.request.tokens, Some([10, 3]));
        assert!(!attempt.admitted);
        let (reason, checked) = failed_check(&config, attempt);
        assert_eq!(*reason, error);
        let checked = checked.unwrap();
        assert_eq!(checked.verdicts().last(), Some((name, Verdict::SetupError)));
        assert_eq!(checked.comparisons.len(), comparisons);
        let names = CHECKERS[..=comparisons].iter().map(|&(name, _)| name);
        assert!(checked.results().map(|(name, _)| name).eq(names));
        assert!(!config.harness.output.join("leads.json").exists());
        assert!(!config.harness.output.join("summary.json").exists());
    }
}

#[test]
fn setup_errors_stop_lead_rechecks_and_keep_the_repeat_results() {
    for repeat in 1..=2 {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
        let check = 4 + repeat;
        fail_on_check(
            &config.harness.checkers.lean.join("bin/con-leche"),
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
        let leads = output(&config, "leads.json");
        let lead = &leads[0];
        assert_eq!(lead["checked"], json!(log[0].outcome.checked().unwrap()));
        assert_eq!(lead["reproduced"], false);
        let repeats = lead["repeats"].as_array().unwrap();
        assert_eq!(repeats.len(), repeat);
        assert_eq!(
            repeats[repeat - 1]["comparisons"]["con-leche"]["verdict"],
            "setup_error"
        );
        assert!(!config.harness.output.join("summary.json").exists());
    }
}

#[test]
fn only_configured_comparisons_participate() {
    for with_release in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut config = config(root.path(), &[ONE_SITE], Arm::Typed, 1, false);
        if !with_release {
            config.harness.checkers.release = None;
        }
        let expected: Vec<_> = CHECKERS[1..]
            .iter()
            .map(|&(name, _)| name)
            .filter(|&name| with_release || name != "release")
            .collect();
        let summary = replay(&config, &[LET]).unwrap();
        let run = output(&config, "run.json");
        let checkers = run["checkers"].as_object().unwrap();
        assert_eq!(checkers.len(), 1 + expected.len());
        assert!(checkers.contains_key("official"));
        assert!(expected.iter().all(|name| checkers.contains_key(*name)));
        let log = attempts(&config);
        let checked = log[0].outcome.checked().unwrap();
        assert_eq!(checked.official.verdict, Verdict::Rejected);
        assert!(checked.comparisons.keys().eq(expected.iter().copied()));
        assert_eq!(summary.reproduced_leads, usize::from(with_release));
        let seconds: f64 = checked.results().map(|(_, result)| result.seconds).sum();
        assert!((summary.totals.checker_seconds - seconds).abs() < 1e-9);
        assert_eq!(summary.intents.len(), 1);
    }
}

#[test]
fn calibration_explains_skips_and_schedules_each_export_once() {
    let root = tempfile::tempdir().unwrap();
    let config = config(
        root.path(),
        &[ONE_SITE, ONE_SITE, NO_ELIGIBLE, IDENTITY],
        Arm::Minimal,
        6,
        false,
    );
    let summary = replay(&config, &["Prop"; 6]).unwrap();
    assert_eq!(summary.corpus, 2);
    let log = attempts(&config);
    let first = sha256(export_bytes(ONE_SITE).as_bytes());
    assert_eq!(log.iter().filter(|a| a.request.parent == first).count(), 3);
    let report = output(&config, "calibration.json");
    let rows = report["seeds"].as_array().unwrap();
    assert_eq!(rows[0]["admitted"], true);
    assert_eq!(rows[1]["skipped"]["reason"], "duplicate");
    assert_eq!(rows[1]["checked"], Value::Null);
    assert_eq!(rows[2]["skipped"]["reason"], "no_eligible_sites");
    assert_eq!(rows[2]["checked"]["official"]["verdict"], "accepted");
    assert_eq!(rows[3]["sites"], 5);
    assert_eq!(rows[3]["eligible_sites"], 2);
}

#[test]
fn an_accepted_mutant_joins_when_it_reaches_a_region_its_parent_does_not() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_OF_TWO], Arm::Typed, 3, true);
    // Both applications are accepted, but the second reaches only what its
    // parent, the first, reaches.
    let summary = replay(&config, &[LET, BETA, NESTED]).unwrap();
    assert_eq!(summary.totals.verdicts[ALL_ACCEPTED], 2);
    assert_eq!((summary.totals.admitted, summary.corpus), (1, 2));
    let log = attempts(&config);
    assert!(log[1].admitted);
    assert_eq!(&log[2].request.parent, mutant(&log[1]));
    assert_eq!(log[2].request.site.declaration, "first");
}

#[test]
fn a_way_that_an_admitted_mutant_took_admits_no_other() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_OF_TWO], Arm::Typed, 3, true);
    // The lineage visits the admitted application next and then the seed
    // again, where the nested application takes the same way from it.
    let summary = replay(&config, &[BETA, LET, NESTED]).unwrap();
    assert_eq!(summary.totals.verdicts[ALL_ACCEPTED], 2);
    assert_eq!((summary.totals.admitted, summary.corpus), (1, 2));
    let log = attempts(&config);
    assert_eq!(&log[1].request.parent, mutant(&log[0]));
    assert_eq!(log[2].request.parent, log[0].request.parent);
    assert!(!log[2].admitted);
}

#[test]
fn a_declined_seed_is_admitted_and_its_part_selects_comparisons_once_for_edits_and_repeats() {
    for (part, verdict, selected) in [
        (ONE_SITE, "accepted", true),
        (AXIOM, "unsupported", true),
        ("REJECT", "rejected", false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 2, false);
        customize_seed(&config, |seed| {
            seed["whole"] = json!(export_bytes(AXIOM));
            seed["parts"] = json!({"first": export_bytes(part)});
        });
        let summary = replay(&config, &[BETA, LET]).unwrap();
        let calibration = output(&config, "calibration.json");
        let seed = &calibration["seeds"][0];
        assert_eq!(seed["admitted"], true);
        assert_eq!(
            seed["checked"]["comparisons"]["con-leche"]["verdict"],
            "unsupported"
        );

        let parts = rows(&config, "parts.jsonl");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["parent"], seed["sha256"]);
        assert_eq!(parts[0]["declaration"], "first");
        assert_eq!(parts[0]["part"], sha256(export_bytes(part).as_bytes()));
        let results = parts[0]["comparisons"].as_object().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results["con-leche"]["verdict"], verdict);

        let log = attempts(&config);
        for attempt in &log {
            let checked = attempt.outcome.checked().unwrap();
            assert_eq!(checked.comparisons.contains_key("con-leche"), selected);
            assert_eq!(checked.comparisons.len(), 6 + usize::from(selected));
        }
        // Only the release accepts the let.
        assert_eq!(summary.reproduced_leads, 1);
        let leads = output(&config, "leads.json");
        let repeats = leads[0]["repeats"].as_array().unwrap();
        assert_eq!(repeats.len(), 2);
        let original = log[1].outcome.checked().unwrap();
        for repeat in repeats {
            let repeat: Checked = serde_json::from_value(repeat.clone()).unwrap();
            assert!(repeat.verdicts().eq(original.verdicts()));
        }
    }
}

#[test]
fn sites_cache_parts_by_declaration_across_roots() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[SITE_SAMPLE], Arm::Typed, 1, false);
    customize_seed(&config, |seed| {
        seed["whole"] = json!(export_bytes(AXIOM));
        seed["parts"] = json!({"id": export_bytes("REJECT"), "first": export_bytes(ONE_SITE)});
    });
    fuzz::check_sites(&SiteCheckConfig {
        harness: config.harness.clone(),
        wrappers: 1,
    })
    .unwrap();
    let parts = rows(&config, "parts.jsonl");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["declaration"], "id");
    assert_eq!(parts[1]["declaration"], "first");
    for row in sites(&config) {
        if let Some(wrapper) = row.get("wrapper") {
            assert_eq!(
                wrapper["checked"]["comparisons"].get("con-leche").is_some(),
                row["site"]["declaration"] == "first"
            );
        }
    }
}

#[test]
fn a_part_setup_error_is_logged_and_stops_the_campaign() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[AXIOM], Arm::Minimal, 2, false);
    fail_on_check(
        &config.harness.checkers.lean.join("bin/con-leche"),
        4,
        CON_LECHE_SETUP_ERROR,
    );
    let error = replay(&config, &[BETA]).unwrap_err().to_string();
    assert!(error.contains("con-leche setup error"), "{error}");
    assert_eq!(
        rows(&config, "parts.jsonl")[0]["comparisons"]["con-leche"]["verdict"],
        "setup_error"
    );
    assert!(failed_check(&config, &attempts(&config)[0]).1.is_none());
}

#[test]
fn children_start_from_the_whole_profile_and_comparisons_but_use_the_part_hash() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 2, true);
    customize_seed(&config, |seed| {
        let app = &mut seed["replies"][BETA];
        let bytes = app["bytes"].as_str().unwrap();
        app["whole"] = json!(format!("{bytes}{{\"extra\":\"axiom\"}}\n"));
        app["parts"] = json!({"first": export_bytes("REJECT")});
        seed["replies"][NESTED]["bytes"] = json!(export_bytes("extra"));
    });
    let summary = replay(&config, &[BETA, NESTED]).unwrap();
    assert_eq!(summary.corpus, 2);
    let log = attempts(&config);
    assert!(log[0].admitted);
    let Outcome::Checked {
        mutant,
        checked,
        whole: Some(whole),
    } = &log[0].outcome
    else {
        panic!("missing whole check");
    };
    assert_eq!(checked.coverage.as_ref().unwrap().regions, [0, 1]);
    assert_eq!(whole.coverage.as_ref().unwrap().regions, [0, 1, 2]);
    assert_eq!(checked.comparisons["con-leche"].verdict, Verdict::Accepted);
    assert_eq!(whole.comparisons["con-leche"].verdict, Verdict::Unsupported);
    let bytes = fs::read(
        config
            .harness
            .output
            .join(format!("inputs/{mutant}.ndjson")),
    )
    .unwrap();
    assert_eq!(*mutant, sha256(&bytes));
    assert_eq!(&log[1].request.parent, mutant);
    let parts = rows(&config, "parts.jsonl");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["parent"], *mutant);
    assert_eq!(parts[0]["comparisons"]["con-leche"]["verdict"], "rejected");

    let Outcome::Checked {
        checked: child,
        whole: None,
        ..
    } = &log[1].outcome
    else {
        panic!("the child's regions are already in the whole parent");
    };
    assert!(!log[1].admitted);
    assert_eq!(child.coverage.as_ref().unwrap().regions, [0, 2]);
    assert!(!child.comparisons.contains_key("con-leche"));
    let seconds: f64 = [checked, whole, child]
        .into_iter()
        .flat_map(|c| c.results())
        .map(|(_, r)| r.seconds)
        .sum();
    assert!((summary.totals.checker_seconds - seconds).abs() < 1e-9);
}

#[test]
fn whole_acceptances_include_checkers_excluded_from_the_edit() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 2, true);
    customize_seed(&config, |seed| {
        seed["whole"] = json!(export_bytes(AXIOM));
        seed["parts"] = json!({"first": export_bytes("REJECT")});
    });
    replay(&config, &[BETA, NESTED]).unwrap();
    let log = attempts(&config);
    assert!(log[0].admitted);
    let Outcome::Checked {
        checked,
        whole: Some(whole),
        ..
    } = &log[0].outcome
    else {
        panic!("missing whole check");
    };
    assert!(!checked.comparisons.contains_key("con-leche"));
    assert_eq!(whole.comparisons["con-leche"].verdict, Verdict::Accepted);
    assert_eq!(&log[1].request.parent, mutant(&log[0]));
    assert!(
        log[1]
            .outcome
            .checked()
            .unwrap()
            .comparisons
            .contains_key("con-leche")
    );
    assert_eq!(rows(&config, "parts.jsonl").len(), 1);
}

#[test]
fn a_whole_rejection_prevents_admission_without_consuming_the_way() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 2, true);
    customize_seed(&config, |seed| {
        seed["replies"][BETA]["whole"] = json!(export_bytes("REJECT"));
    });
    let summary = replay(&config, &[BETA, NESTED]).unwrap();
    assert_eq!(summary.corpus, 2);
    let log = attempts(&config);
    assert!(!log[0].admitted);
    let Outcome::Checked {
        checked,
        whole: Some(whole),
        ..
    } = &log[0].outcome
    else {
        panic!("missing whole check");
    };
    assert_eq!(checked.official.verdict, Verdict::Accepted);
    assert_eq!(whole.official.verdict, Verdict::Rejected);
    assert_eq!(log[1].request.parent, log[0].request.parent);
    assert!(log[1].admitted);
}

#[test]
fn a_different_lean_version_stops_the_run_before_calibration() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Typed, 1, false);
    lean(&config.harness.checkers.lean.join("bin"), "99.0.0", COMMIT);
    let error = replay(&config, &[]).unwrap_err().to_string();
    assert!(error.contains("is Lean 99.0.0"), "{error}");
    assert!(error.contains("lean-toolchain names"), "{error}");
    assert!(error.contains(TOOLCHAIN.trim()), "{error}");
    assert!(!config.harness.output.exists());
}

#[test]
fn a_broken_oracle_stops_the_run_before_fuzzing() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, true);
    script(
        &config.harness.checkers.kernel.join("leanchecker"),
        &format!("{PROFILE}\necho 'Lean default kernel accepts the solution'"),
    );
    let error = replay(&config, &[]).unwrap_err().to_string();
    assert!(error.contains("oracle control"), "{error}");
    let report = output(&config, "calibration.json");
    assert_eq!(report["controls"].as_array().unwrap().len(), 2);
    assert_eq!(report["seeds"], json!([]));
    let inputs = config.harness.output.join("inputs");
    assert_eq!(inputs.read_dir().unwrap().count(), 0);
    assert!(!config.harness.output.join("attempts.jsonl").exists());
}

#[test]
fn a_panic_does_not_count_as_refusing_a_control() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, true);
    fail_on_check(
        &config.harness.checkers.lean.join("bin/con-ron"),
        1,
        r#"echo "thread 'check-0' (7) panicked at src/lib.rs:1:2:" >&2; exit 101"#,
    );
    let error = replay(&config, &[]).unwrap_err().to_string();
    assert!(error.contains("oracle control"), "{error}");
    let control = &output(&config, "calibration.json")["controls"][0]["checked"];
    assert_eq!(control["comparisons"]["con-ron"]["verdict"], "panic");
    assert_eq!(control["comparisons"]["paranoid"]["verdict"], "rejected");
}

#[test]
fn arms_share_parents_sites_and_seeds_when_the_corpus_is_fixed() {
    let visits = |arm| {
        let root = tempfile::tempdir().unwrap();
        let seeds = [ONE_SITE, TWO_TARGETS];
        let mut config = config(root.path(), &seeds, arm, 8, false);
        config.intents = vec![Intent::Same, Intent::Near, Intent::Near];
        // A different number of checker calls must not shift the next random draw.
        let text = if arm == Arm::Minimal {
            "List.nil"
        } else {
            BETA
        };
        let summary = replay(&config, &[text; 8]).unwrap();
        assert_eq!(summary.totals.verdicts.is_empty(), arm == Arm::Minimal);
        assert_eq!(summary.intents.len(), 2);
        assert_eq!(
            summary.intents[&Intent::Same].requests + summary.intents[&Intent::Near].requests,
            8
        );
        attempts(&config)
            .into_iter()
            .map(|Attempt { request: r, .. }| (r.parent, r.site, r.seed, r.intent))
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
fn arms_share_lineages_request_seeds_and_intents_when_the_corpus_grows() {
    let visits = |arm| {
        let root = tempfile::tempdir().unwrap();
        let mut config = config(root.path(), &[ONE_SITE, TWO_TARGETS], arm, 8, true);
        config.intents = vec![Intent::Same, Intent::Near, Intent::Near];
        // Only typed's replies are accepted, so only its corpus grows.
        let text = if arm == Arm::Minimal {
            "List.nil"
        } else {
            BETA
        };
        let summary = replay(&config, &[text; 8]).unwrap();
        assert_eq!(summary.corpus, 2 + usize::from(arm == Arm::Typed));
        let calibration = output(&config, "calibration.json");
        let seeds = calibration["seeds"].as_array().unwrap();
        let mut lineage: HashMap<String, String> = (seeds.iter())
            .map(|seed| seed["sha256"].as_str().unwrap())
            .map(|hash| (hash.to_owned(), hash.to_owned()))
            .collect();
        let mut visits = Vec::new();
        for attempt in attempts(&config) {
            let request = &attempt.request;
            let seed = lineage[&request.parent].clone();
            if attempt.admitted {
                lineage.insert(mutant(&attempt).clone(), seed.clone());
            }
            visits.push(((seed, request.seed, request.intent), request.parent.clone()));
        }
        visits
    };
    let (minimal, typed) = (visits(Arm::Minimal), visits(Arm::Typed));
    let paired = |visits: &[_]| visits.iter().map(|(v, _)| v).cloned().collect::<Vec<_>>();
    assert_eq!(minimal.len(), 8);
    assert_eq!(paired(&minimal), paired(&typed));
    assert!(minimal.iter().zip(&typed).any(|(m, t)| m.1 != t.1));
}

#[test]
fn a_run_without_eligible_sites_stops_before_any_request() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[NO_ELIGIBLE], Arm::Typed, 1, false);
    let err = replay(&config, &[]).unwrap_err();
    assert!(err.to_string().contains("no seed"));
    let log = output(&config, "calibration.json");
    assert_eq!(log["seeds"][0]["eligible_sites"], 0);
    assert_eq!(log["seeds"][0]["skipped"]["reason"], "no_eligible_sites");
}

#[test]
fn a_source_error_stops_before_any_model_request() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
    write_manifest(
        &config.harness.seeds,
        [("seed-0000.lean".into(), "def broken :=".into())],
    );
    let err = replay(&config, &[]).unwrap_err().to_string();
    assert!(err.contains("seed-0000.lean: invalid source"), "{err}");
    let row = &output(&config, "calibration.json")["seeds"][0];
    assert_eq!(row["source_sha256"], sha256(b"def broken :="));
    assert_eq!(row["error"], err);
    assert_eq!(row["checked"], Value::Null);
    assert!(!config.harness.output.join("attempts.jsonl").exists());
}

#[test]
fn a_failed_inspection_keeps_the_checked_seed_in_the_calibration_log() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), &[ONE_SITE], Arm::Minimal, 1, false);
    customize_seed(&config, |seed| {
        seed["inspect"] = json!({"error": "no sites"})
    });
    let err = replay(&config, &[]).unwrap_err().to_string();
    assert_eq!(err, "no sites");
    let row = &output(&config, "calibration.json")["seeds"][0];
    assert_eq!(row["checked"]["official"]["verdict"], "accepted");
    assert_eq!(row["error"], err);
    assert_eq!(row["admitted"], false);
}
