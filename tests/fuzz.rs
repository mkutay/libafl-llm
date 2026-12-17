//! End-to-end campaigns with stub checkers and a stub Ollama server.

use std::{
    env::consts::DLL_SUFFIX,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use libafl_llm::{
    arms::{Arm, Intent},
    fuzz::{self, Config},
    ollama::Sampling,
    sha256,
};
use serde_json::{Value, json};

const CONTROLS: [&str; 6] = [
    "tutorial/002_badDef",
    "tutorial/009_forallSortBad",
    "tutorial/010_nonTypeType",
    "tutorial/012_nonPropThm",
    "tutorial/014_selfProof",
    "tutorial/019_tut06_bad01",
];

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
        "echo 'Lean (version 4.36.0, commit ecf6e526fbab154bce752432c3d71a80f757bacf)'",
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

/// A corpus of the given seeds and the six oracle controls.
fn corpus(root: &Path, seeds: &[String]) -> PathBuf {
    let directory = root.join("corpus");
    fs::create_dir(&directory).unwrap();
    let control = ndjson(&[
        json!({"meta": {"format": {"version": "3.1.0"}}}),
        json!({"REJECT": true}),
    ]);
    let seeds = seeds
        .iter()
        .enumerate()
        .map(|(i, bytes)| (format!("tutorial/seed-{i}"), bytes, true));
    let controls = CONTROLS.map(|name| (name.to_owned(), &control, false));
    let mut tests = Vec::new();
    for (index, (name, bytes, seed)) in seeds.chain(controls).enumerate() {
        let input = format!("{index}.ndjson");
        fs::write(directory.join(&input), bytes).unwrap();
        tests.push(json!({"name": name, "input": input, "seed_candidate": seed, "upstream": {"sha256": sha256(bytes.as_bytes())}}));
    }
    let catalog = json!({"arena_revision": "fixture", "tests": tests});
    fs::write(directory.join("corpus.json"), catalog.to_string()).unwrap();
    directory
}

/// Serves `/api/tags` and answers each `/api/generate` with the next reply;
/// `ERROR` is an HTTP error.
fn ollama(replies: Vec<&'static str>) -> (String, Receiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (sent, requests) = mpsc::channel();
    thread::spawn(move || {
        let mut replies = replies.into_iter();
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let (mut request, mut length) = (String::new(), 0);
            reader.read_line(&mut request).unwrap();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut payload = vec![0; length];
            reader.read_exact(&mut payload).unwrap();
            let (status, body) = if request.starts_with("GET /api/tags") {
                (
                    "200 OK",
                    json!({"models": [{"name": "test-model", "digest": "stub"}]}),
                )
            } else {
                assert!(request.starts_with("POST /api/generate "));
                sent.send(serde_json::from_slice(&payload).unwrap())
                    .unwrap();
                match replies.next().unwrap() {
                    "ERROR" => ("500 Internal Server Error", json!({"error": "stub"})),
                    reply => (
                        "200 OK",
                        json!({"done": true, "done_reason": "stop", "response": reply, "prompt_eval_count": 10, "eval_count": 3}),
                    ),
                }
            };
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            reader.get_mut().write_all(response.as_bytes()).unwrap();
        }
    });
    (address, requests)
}

fn config(
    root: &Path,
    seeds: &[String],
    arm: Arm,
    requests: u64,
    grow: bool,
    address: String,
) -> Config {
    let (lean, nanoda, con_leche, llvm) = checkers(root);
    Config {
        corpus: corpus(root, seeds),
        group: "tutorial/".into(),
        lean,
        nanoda,
        con_leche,
        llvm,
        output: root.join("runs/run"),
        arm,
        intents: Intent::ALL.to_vec(),
        requests: requests.try_into().unwrap(),
        seed: 1,
        grow,
        model: "test-model".into(),
        ollama: address,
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

#[test]
fn every_model_request_is_accounted_for() {
    let root = tempfile::tempdir().unwrap();
    let replies = vec![
        r#"{"replacement": "(fun (x : Type) => x) Prop"}"#,
        r#"{"replacement": "let x : Type := Prop; x"}"#,
        r#"{"replacement": "Prop"}"#,
        r#"{"replacement": "fun x => x"}"#,
        r#"{"replacement": "List.nil"}"#,
        "ERROR",
        r#"{"replacement": "(fun (y : Type) => y) Prop"}"#,
    ];
    let (address, requests) = ollama(replies);
    let config = config(root.path(), &[one_site()], Arm::Typed, 7, false, address);
    let summary = serde_json::to_value(fuzz::run(&config).unwrap()).unwrap();
    let dispositions = json!({"checked": 2, "duplicate": 1, "failed": 1, "invalid": 1, "out_of_scope": 1, "unchanged": 1});
    assert_eq!(summary["dispositions"], dispositions);
    assert_eq!(
        summary["verdicts"],
        json!({"Accepted/Accepted/Accepted": 1, "Rejected/Accepted/Rejected": 1})
    );
    assert_eq!(
        summary["kernel_errors"],
        json!({"(kernel) type mismatch": 1})
    );
    assert_eq!(
        (summary["admitted"].as_u64(), summary["corpus"].as_u64()),
        (Some(0), Some(1))
    );
    // The seed reaches one region; the accepted wrapper adds `app` and the
    // rejected let `letE`. The last reply differs from the first only in a
    // binder name, so it makes the same mutant.
    let coverage = json!({"kernel_regions": 3, "reporting_regions": 0, "seed_regions": 1, "new_regions": 1, "new_checking_regions": 2, "partial_runs": 0});
    assert_eq!(summary["coverage"], coverage);
    assert_eq!(summary["cost"]["official_timeouts"], 0);
    assert!(summary["cost"]["official_seconds_max"].as_f64().unwrap() >= 0.0);
    // Every run executes the first region once; `app` and `letE` add one each.
    assert_eq!(summary["cost"]["kernel_executions_max"], 2);
    assert_eq!(
        (
            summary["leads"].as_u64(),
            summary["reproduced_leads"].as_u64()
        ),
        (Some(1), Some(1))
    );
    assert_eq!(
        (
            summary["prompt_tokens"].as_u64(),
            summary["model_unchanged"].as_bool()
        ),
        (Some(60), Some(true))
    );

    let attempts = lines(&config.output.join("attempts.jsonl"));
    assert_eq!(attempts.len(), 7);
    let run: Value =
        serde_json::from_slice(&fs::read(config.output.join("run.json")).unwrap()).unwrap();
    assert_eq!(run["model_digest"], "stub");
    assert_eq!(run["ollama"], config.ollama);
    assert_eq!(run["model_timeout_ms"], 15_000);
    assert_eq!(run["checker_timeout_ms"], 5_000);
    assert_eq!(run["requests"], 7);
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
    let requests: Vec<_> = requests.try_iter().collect();
    assert_eq!(requests.len(), attempts.len());
    for (request, attempt) in requests.iter().zip(&attempts) {
        let mut options = run["sampling"].clone();
        options["seed"] = attempt["seed"].clone();
        assert_eq!(request["options"], options);
        assert_eq!(request["model"], config.model);
        assert_eq!(request["stream"], false);
        assert_eq!(request["think"], false);
        assert_eq!(
            request["format"],
            json!({
                "type": "object", "properties": {"replacement": {"type": "string"}}, "required": ["replacement"],
            })
        );
        let prompt = request["prompt"].as_str().unwrap();
        assert_eq!(sha256(prompt.as_bytes()), attempt["prompt"]);
    }
    assert_eq!(attempts[6]["mutant"], attempts[0]["mutant"]);
    assert_eq!(attempts[0]["replacement"], "(fun (x : Type) => x) Prop");
    assert_eq!(attempts[4]["error"], "unknown constant List.nil");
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
    assert!(prompt.contains("local context"));
    let calibration: Value =
        serde_json::from_slice(&fs::read(config.output.join("calibration.json")).unwrap()).unwrap();
    assert_eq!(calibration["seeds"][0]["admitted"], true);
    assert_eq!(calibration["controls"].as_array().unwrap().len(), 7);
    let regions: Value =
        serde_json::from_slice(&fs::read(config.output.join("regions.json")).unwrap()).unwrap();
    assert_eq!(
        regions[1],
        json!(["type_checker.cpp", "check", [2, 1, 2, 9]])
    );
    assert_eq!(attempts[0]["checked"]["coverage"]["regions"], json!([0, 1]));
    assert!(!config.output.join("work").exists());
}

#[test]
fn only_accepted_mutants_with_new_kernel_regions_grow_the_corpus() {
    let root = tempfile::tempdir().unwrap();
    let config = config(
        root.path(),
        &[one_site()],
        Arm::Random,
        12,
        true,
        String::new(),
    );
    let summary = serde_json::to_value(fuzz::run(&config).unwrap()).unwrap();
    assert_eq!(summary["requests"], 12);
    // Every accepted mutant reaches the `app` region, so only the first is new.
    let accepted = summary["verdicts"]["Accepted/Accepted/Accepted"].as_u64();
    assert!(accepted.unwrap() > 1, "{summary}");
    assert_eq!(
        (summary["admitted"].as_u64(), summary["corpus"].as_u64()),
        (Some(1), Some(2))
    );
    assert_eq!(summary["prompt_tokens"], 0);
    assert_eq!(
        fs::read_dir(config.output.join("prompts")).unwrap().count(),
        0
    );
}

#[test]
fn the_bundled_nanoda_is_rejected_before_calibration() {
    let root = tempfile::tempdir().unwrap();
    let config = config(
        root.path(),
        &[one_site()],
        Arm::Structured,
        1,
        false,
        String::new(),
    );
    script(
        &config.nanoda,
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
    let config = config(
        root.path(),
        &[one_site()],
        Arm::Random,
        1,
        true,
        String::new(),
    );
    script(
        &root.path().join("bin/leanchecker"),
        &format!("{PROFILE}\necho 'Lean default kernel accepts the solution'"),
    );
    let error = fuzz::run(&config).unwrap_err().to_string();
    assert!(error.contains("oracle control"), "{error}");
    assert!(!config.output.join("attempts.jsonl").exists());
}

#[test]
fn arms_share_parents_sites_and_seeds_when_the_corpus_is_fixed() {
    let visits = |arm, address: String| {
        let root = tempfile::tempdir().unwrap();
        let seeds = [one_site(), identity()];
        let config = config(root.path(), &seeds, arm, 8, false, address);
        fuzz::run(&config).unwrap();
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
    let random = visits(Arm::Random, String::new());
    assert_eq!(random.len(), 8);
    assert_eq!(random, visits(Arm::Structured, String::new()));
    for arm in [Arm::Minimal, Arm::Typed] {
        let (address, _requests) = ollama(vec![r#"{"replacement": "Prop"}"#; 8]);
        assert_eq!(random, visits(arm, address));
    }
    assert!(
        random
            .iter()
            .any(|visit| !visit.1["path"].as_array().unwrap().is_empty())
    );
    assert!(
        random.iter().any(|visit| visit.0 != random[0].0),
        "both seeds are visited"
    );
    assert!(
        random.iter().any(|visit| visit.3 != random[0].3),
        "requests draw different intents"
    );
}

#[test]
fn the_structured_arm_follows_each_request_intent() {
    let root = tempfile::tempdir().unwrap();
    let seeds = [identity()];
    let mut config = config(
        root.path(),
        &seeds,
        Arm::Structured,
        24,
        false,
        String::new(),
    );
    config.intents = vec![Intent::Same, Intent::Cost];
    let summary = serde_json::to_value(fuzz::run(&config).unwrap()).unwrap();
    let attempts = lines(&config.output.join("attempts.jsonl"));
    assert_eq!(attempts.len(), 24);
    for attempt in &attempts {
        let family = attempt["edit"].as_str().unwrap();
        let families: &[&str] = match attempt["intent"].as_str().unwrap() {
            "same" => &["beta", "zeta", "eta"],
            "cost" => &["beta_ladder", "let_ladder"],
            intent => panic!("unexpected intent {intent}"),
        };
        assert!(families.contains(&family), "{attempt}");
        assert!(attempt["prompt"].is_null() && attempt["tokens"].is_null());
    }
    let requests = |intent: &str| summary["intents"][intent]["requests"].as_u64().unwrap();
    assert_eq!(requests("same") + requests("cost"), 24);
    assert!(summary["intents"].get("near").is_none());
}
