//! Shared checker evaluation for calibrated originals and unknown core mutants.
use crate::{
    Outcome, Result,
    artifacts::{sha256, write_json},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Duration,
};

use super::{
    mutations,
    process::{self, ProcessRecord},
};

const LEAN_REVISION: &str = "611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9";
const NANODA_REVISION: &str = "7aa17cf6d5aca6a298db935f5a317076db2d1e25";

#[derive(Clone)]
pub struct Input {
    pub id: String,
    pub family: String,
    pub target: String,
    pub bytes: Vec<u8>,
    pub expected: Option<String>,
    pub origin: Value,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub repeats: u32,
    pub timeout: Duration,
    pub profiles: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Observation {
    pub(crate) case: String,
    pub(crate) checker: String,
    pub(crate) repeat: u32,
    pub(crate) input_sha256: String,
    pub(crate) process: Option<ProcessRecord>,
    pub(crate) runner_error: Option<String>,
    #[serde(default)]
    pub(crate) config_sha256: Option<String>,
    #[serde(default)]
    pub(crate) profile_sha256: Option<String>,
}

pub(crate) fn decision(checker: &str, process: &ProcessRecord) -> &'static str {
    if process.outcome == Outcome::Timeout {
        return "timeout";
    }
    if process.outcome == Outcome::Signal {
        return "signal";
    }
    let output = format!("{}\n{}", process.stdout, process.stderr);
    match checker {
        "official" => match process.exit_code {
            Some(0) if output.contains("Lean default kernel accepts the solution") => "accepted",
            Some(1)
                if output.contains("Lean default kernel rejects the solution:")
                    || output.contains("Quotient post-check rejects the solution:") =>
            {
                "rejected"
            }
            Some(1) => "parse_or_setup_error",
            _ => "unknown_failure",
        },
        "nanoda" => {
            let parsed = process
                .stdout
                .lines()
                .any(|line| line == "NANODA_PROBE parsed");
            match process.exit_code {
                Some(0)
                    if parsed
                        && process
                            .stdout
                            .lines()
                            .any(|line| line == "NANODA_PROBE accepted") =>
                {
                    "accepted"
                }
                Some(20)
                    if parsed
                        && process
                            .stdout
                            .lines()
                            .any(|line| line == "NANODA_PROBE checking_panic") =>
                {
                    "checking_panic"
                }
                Some(11) => "parse_or_setup_error",
                Some(12) => "parser_panic",
                Some(2) if !parsed && process.stderr.contains("not supported by this checker") => {
                    "unsupported_input"
                }
                _ => "unknown_failure",
            }
        }
        "con-leche" => match process.exit_code {
            Some(0) if output.contains("con-leche: accepted ") => "accepted",
            Some(1) if output.contains("con-leche: invalid:") => "rejected",
            Some(2) => "declined",
            Some(3) => "parse_or_setup_error",
            _ => "unknown_failure",
        },
        _ => "unknown_checker",
    }
}

pub(crate) fn expected_matches(expected: &str, observed: &str) -> bool {
    match expected {
        "accept" => observed == "accepted",
        "reject" => matches!(observed, "rejected" | "checking_panic"),
        "parse_failure" => matches!(observed, "parse_or_setup_error" | "parser_panic"),
        _ => false,
    }
}

fn config() -> Value {
    json!({"export_file_path":"input.ndjson","num_threads":1,"stack_size_bytes":33554432,"permitted_axioms":[],"unpermitted_axiom_hard_error":true,"nat_extension":true,"string_extension":true,"print_success_message":false})
}

pub fn run(
    lean: &Path,
    nanoda: &Path,
    output: &Path,
    cases: &[Input],
    options: Options,
    provenance: Value,
) -> Result<Value> {
    if cases.is_empty() || !(1..=8).contains(&options.repeats) || options.timeout.is_zero() {
        return Err("invalid checker-study budget".into());
    }
    let mut seen = BTreeSet::new();
    for case in cases {
        if case.id.is_empty()
            || !case
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || !seen.insert(&case.id)
        {
            return Err("invalid/duplicate checker-study case id".into());
        }
        if case
            .expected
            .as_deref()
            .is_some_and(|e| !matches!(e, "accept" | "reject" | "parse_failure"))
        {
            return Err("unsupported checker-study expectation".into());
        }
    }
    let lean = fs::canonicalize(lean)?;
    let nanoda = fs::canonicalize(nanoda)?;
    let bin = lean.parent().ok_or("Lean bin directory missing")?;
    let official = bin.join("leanchecker");
    let con_leche = bin.join("con-leche");
    let binaries = json!({"runner":process::binary(&std::env::current_exe()?)?,"lean":process::binary(&lean)?,"official":process::binary(&official)?,"nanoda":process::binary(&nanoda)?,"con-leche":process::binary(&con_leche)?});
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    let output = fs::canonicalize(output)?;
    for name in ["setup", "cases", "observations"] {
        fs::create_dir(output.join(name))?;
    }
    let setup = output.join("setup");
    let version_env = BTreeMap::from([(
        "LLVM_PROFILE_FILE".into(),
        setup
            .join("version-%p.profraw")
            .to_string_lossy()
            .into_owned(),
    )]);
    for (name, program, revision) in [
        ("lean", &lean, LEAN_REVISION),
        ("nanoda", &nanoda, NANODA_REVISION),
    ] {
        let record = process::run(
            program,
            &["--version".into()],
            &setup,
            &version_env,
            options.timeout,
        )?;
        write_json(&setup.join(format!("{name}-version.json")), &record)?;
        if record.exit_code != Some(0) || !record.stdout.contains(revision) {
            return Err(format!("checker study requires pinned {name} revision").into());
        }
    }
    let model_requests = provenance["model_requests"].as_u64().unwrap_or(0);
    let plan = json!({"schema":"kernel-study-v1","repeats":options.repeats,"timeout_ms":options.timeout.as_millis(),"profiles":options.profiles,"binaries":binaries,"provenance":provenance,"model_requests":model_requests,
        "implementation_sha256":sha256(include_bytes!("study.rs")),"cargo_lock_sha256":sha256(include_bytes!("../../Cargo.lock")),
        "coverage_baseline":cases.iter().filter(|c|c.family!="mutation").map(|c|c.id.clone()).collect::<Vec<_>>(),
        "cases":cases.iter().map(|c|json!({"id":c.id,"family":c.family,"target":c.target,"expected":c.expected,"sha256":sha256(&c.bytes),"origin":c.origin})).collect::<Vec<_>>()});
    write_json(&output.join("plan.json"), &plan)?;
    let setup_hashes = ["lean-version.json", "nanoda-version.json"]
        .into_iter()
        .map(|n| Ok((n, sha256(&fs::read(setup.join(n))?))))
        .collect::<Result<BTreeMap<_, _>>>()?;
    write_json(
        &output.join("provenance.json"),
        &json!({"plan_sha256":sha256(&fs::read(output.join("plan.json"))?),"setup_sha256":setup_hashes}),
    )?;
    let mut index = vec![];
    for case in cases {
        let directory = output.join("cases").join(&case.id);
        fs::create_dir(&directory)?;
        fs::write(directory.join("input.ndjson"), &case.bytes)?;
        write_json(&directory.join("nanoda.json"), &config())?;
        for repeat in 1..=options.repeats {
            for (checker, program, args) in [
                (
                    "official",
                    official.as_path(),
                    vec!["--from-export".into(), "input.ndjson".into()],
                ),
                ("nanoda", nanoda.as_path(), vec!["nanoda.json".into()]),
                (
                    "con-leche",
                    con_leche.as_path(),
                    vec![
                        "--verified".into(),
                        "--jobs=1".into(),
                        "input.ndjson".into(),
                    ],
                ),
            ] {
                let env = if checker == "nanoda" {
                    BTreeMap::from([(
                        "LLVM_PROFILE_FILE".into(),
                        directory
                            .join(if options.profiles {
                                format!("profile-{repeat}.profraw")
                            } else {
                                format!("unmeasured-{repeat}.profraw")
                            })
                            .to_string_lossy()
                            .into_owned(),
                    )])
                } else {
                    BTreeMap::new()
                };
                let (process, runner_error) =
                    match process::run(program, &args, &directory, &env, options.timeout) {
                        Ok(p) => (Some(p), None),
                        Err(e) => (None, Some(e.to_string())),
                    };
                let row = Observation {
                    case: case.id.clone(),
                    checker: checker.into(),
                    repeat,
                    input_sha256: sha256(&case.bytes),
                    process,
                    runner_error,
                    config_sha256: (checker == "nanoda")
                        .then(|| fs::read(directory.join("nanoda.json")).map(|b| sha256(&b)))
                        .transpose()?,
                    profile_sha256: if checker == "nanoda" && options.profiles {
                        fs::read(directory.join(format!("profile-{repeat}.profraw")))
                            .ok()
                            .map(|b| sha256(&b))
                    } else {
                        None
                    },
                };
                let path = format!("observations/{}-{checker}-{repeat}.json", case.id);
                write_json(&output.join(&path), &row)?;
                index.push(json!({"path":path,"sha256":sha256(&fs::read(output.join(&path))?)}));
                write_json(&output.join("index.json"), &index)?;
            }
        }
    }
    analyze(&output)
}

pub fn analyze(output: &Path) -> Result<Value> {
    let plan_bytes = fs::read(output.join("plan.json"))?;
    let plan: Value = serde_json::from_slice(&plan_bytes)?;
    let provenance: Value = serde_json::from_slice(&fs::read(output.join("provenance.json"))?)?;
    if plan["schema"] != "kernel-study-v1" || provenance["plan_sha256"] != sha256(&plan_bytes) {
        return Err("changed/unsupported checker-study plan".into());
    }
    for name in ["lean-version.json", "nanoda-version.json"] {
        if provenance["setup_sha256"][name] != sha256(&fs::read(output.join("setup").join(name))?) {
            return Err("changed checker version evidence".into());
        }
    }
    let repeats = plan["repeats"].as_u64().ok_or("missing study repeats")?;
    if !(1..=8).contains(&repeats) {
        return Err("invalid study repeats".into());
    }
    let cases = plan["cases"].as_array().ok_or("missing study cases")?;
    if cases.is_empty() {
        return Err("empty study".into());
    }
    let index: Vec<Value> = serde_json::from_slice(&fs::read(output.join("index.json"))?)?;
    let mut records = BTreeMap::new();
    for entry in &index {
        let path = entry["path"].as_str().ok_or("missing study record path")?;
        if !path.starts_with("observations/") || path.contains("..") {
            return Err("invalid study record path".into());
        }
        let bytes = fs::read(output.join(path))?;
        if entry["sha256"] != sha256(&bytes) {
            return Err("changed study observation".into());
        }
        let row: Observation = serde_json::from_slice(&bytes)?;
        if records
            .insert((row.case.clone(), row.checker.clone(), row.repeat), row)
            .is_some()
        {
            return Err("duplicate study observation".into());
        }
    }
    let mut counts = BTreeMap::<String, BTreeMap<String, usize>>::new();
    let mut rows = vec![];
    let mut all_passed = true;
    let mut all_stable = true;
    let mut ready = vec![];
    let mut distinct = BTreeSet::new();
    let mut missing_profiles = 0;
    for case in cases {
        let id = case["id"].as_str().ok_or("missing case id")?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("invalid case id".into());
        }
        let directory = output.join("cases").join(id);
        let bytes = fs::read(directory.join("input.ndjson"))?;
        let hash = sha256(&bytes);
        distinct.insert(hash.clone());
        if case["sha256"] != hash {
            return Err("changed study input".into());
        }
        let expected = case["expected"].as_str();
        let mut previous = BTreeMap::new();
        let mut accepted_everywhere = true;
        for repeat in 1..=repeats {
            let mut observed = BTreeMap::new();
            let mut predictions = vec![];
            for checker in ["official", "nanoda", "con-leche"] {
                let row = records
                    .remove(&(id.to_owned(), checker.to_owned(), repeat.try_into()?))
                    .ok_or("missing checker-study observation")?;
                if row.input_sha256 != hash {
                    return Err("study observation/input binding mismatch".into());
                }
                if checker == "nanoda" {
                    let bytes = fs::read(directory.join("nanoda.json"))?;
                    if row.config_sha256.as_deref() != Some(sha256(&bytes).as_str())
                        || serde_json::from_slice::<Value>(&bytes)? != config()
                    {
                        return Err("changed study checker configuration".into());
                    }
                    if plan["profiles"] == true {
                        let raw = directory.join(format!("profile-{repeat}.profraw"));
                        match (&row.profile_sha256, fs::read(raw)) {
                            (Some(expected), Ok(bytes)) if expected == &sha256(&bytes) => {}
                            (None, Err(_)) => missing_profiles += 1,
                            _ => return Err("changed/missing bound study profile".into()),
                        }
                    }
                }
                let verdict = row
                    .process
                    .as_ref()
                    .map_or("runner_error", |p| decision(checker, p));
                let stable = previous.get(checker).is_none_or(|old| old == verdict);
                previous.insert(checker, verdict.to_owned());
                all_stable &= stable;
                *counts
                    .entry(checker.into())
                    .or_default()
                    .entry(verdict.into())
                    .or_default() += 1;
                accepted_everywhere &= verdict == "accepted";
                if let Some(expected) = expected {
                    predictions.push(expected_matches(expected, verdict));
                }
                if matches!(
                    verdict,
                    "runner_error" | "unknown_failure" | "timeout" | "signal"
                ) {
                    all_passed = false;
                }
                observed.insert(checker, verdict.to_owned());
            }
            let prediction = expected.map(|_| predictions.iter().all(|p| *p));
            if prediction == Some(false) {
                all_passed = false;
            }
            let accepted = observed.values().any(|v| v == "accepted");
            let refused = observed.values().any(|v| v != "accepted");
            rows.push(json!({"case":id,"repeat":repeat,"family":case["family"],"expected":case["expected"],"observed":observed,"prediction_matches":prediction,"accept_refuse_disagreement":accepted&&refused,"semantic_accept_reject_disagreement":accepted&&observed.values().any(|v|v=="rejected"),"triage_required":accepted&&refused}));
        }
        if accepted_everywhere && case["family"] == "seed" {
            ready.push(json!({"id":id,"sha256":hash,"origin":case["origin"]}));
        }
    }
    if !records.is_empty() {
        return Err("extra checker-study observations".into());
    }
    if plan["provenance"]["study"] == "arena_local_mutations" {
        mutations::verify(output, &plan)?;
    }
    if plan["provenance"]["study"] == "arena_model_mutations" {
        super::model::verify(output, &plan)?;
    }
    let report = json!({"schema":"kernel-study-report-v1","checks_passed":all_passed&&all_stable&&missing_profiles==0,"verdicts_repeatable":all_stable,"cases":cases.len(),"distinct_exports":distinct.len(),"checker_executions":index.len(),"version_queries":2,"model_requests":plan["model_requests"],"unknown_expectation_cases":cases.iter().filter(|c|c["expected"].is_null()).count(),"counts":counts,"comparisons":rows,"accept_refuse_disagreements":rows.iter().filter(|r|r["accept_refuse_disagreement"]==true).count(),"missing_observations":0,"missing_profiles":missing_profiles,"ready_seed_count":ready.len(),"ready_seeds":ready,"native_coverage_measured":false,"panic_interpretation":"Nanoda checking-stage panics remain a separate refusal category and require attribution for unknown inputs."});
    write_json(&output.join("report.json"), &report)?;
    Ok(report)
}

pub fn calibrate(
    corpus: &Path,
    selection: &Path,
    lean: &Path,
    nanoda: &Path,
    output: &Path,
    options: Options,
) -> Result<Value> {
    let selected = super::corpus::verify_selection(corpus, selection)?;
    let catalog: Value = serde_json::from_slice(&fs::read(corpus.join("corpus.json"))?)?;
    let mut cases = vec![];
    for (index, seed) in selected["seeds"]
        .as_array()
        .ok_or("missing selected seeds")?
        .iter()
        .enumerate()
    {
        let name = seed["name"].as_str().ok_or("missing seed name")?;
        let bytes = fs::read(corpus.join(seed["input"].as_str().ok_or("missing seed path")?))?;
        if seed["sha256"] != sha256(&bytes) {
            return Err("changed selected seed bytes".into());
        }
        cases.push(Input{id:if index==0 {"seed".into()} else {format!("seed-{index:04}")},family:"seed".into(),target:name.into(),bytes,expected:Some("accept".into()),origin:json!({"kind":"arena_original","parent_test":name,"parent_sha256":seed["sha256"],"export_metadata":seed["export_metadata"]})});
    }
    for (index, name) in [
        "tutorial/002_badDef",
        "tutorial/009_forallSortBad",
        "tutorial/010_nonTypeType",
        "tutorial/012_nonPropThm",
        "tutorial/014_selfProof",
        "tutorial/019_tut06_bad01",
    ]
    .iter()
    .enumerate()
    {
        let row = catalog["tests"]
            .as_array()
            .ok_or("missing Arena catalog")?
            .iter()
            .find(|r| r["name"] == *name)
            .ok_or("Arena calibration control missing")?;
        if row["expected_original"] != "reject"
            || !row["export"]["axioms"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            return Err("Arena negative control has incompatible assumptions".into());
        }
        let bytes = fs::read(
            corpus.join(
                row["input"]
                    .as_str()
                    .ok_or("negative control unavailable")?,
            ),
        )?;
        cases.push(Input{id:format!("negative-{index:02}"),family:"negative_control".into(),target:(*name).into(),bytes,expected:Some("reject".into()),origin:json!({"kind":"arena_original","parent_test":name,"parent_sha256":row["upstream"]["sha256"]})});
    }
    let first = std::str::from_utf8(&cases[0].bytes)?
        .lines()
        .next()
        .ok_or("missing seed metadata")?;
    cases.push(Input {
        id: "parser-control".into(),
        family: "parser_control".into(),
        target: "malformed_body".into(),
        bytes: format!("{first}\n{{\n").into_bytes(),
        expected: Some("parse_failure".into()),
        origin: json!({"kind":"constructed_parser_control"}),
    });
    run(
        lean,
        nanoda,
        output,
        &cases,
        options,
        json!({"study":"arena_calibration","arena_revision":selected["arena_revision"],"corpus_manifest_sha256":sha256(&fs::read(corpus.join("corpus.json"))?),"selection_sha256":sha256(&fs::read(selection)?),"selection":selected}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(code: i32, stdout: &str, stderr: &str) -> ProcessRecord {
        ProcessRecord {
            program: "/fixture".into(),
            args: vec![],
            environment: BTreeMap::new(),
            directory: "/tmp".into(),
            timeout_ms: 1000,
            outcome: if code == 0 {
                Outcome::ExitZero
            } else {
                Outcome::DiagnosticRejection
            },
            libafl_exit_kind: "Ok".into(),
            exit_code: Some(code),
            signal: None,
            seconds: 0.0,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn zero_exit_without_checker_acceptance_is_not_an_accept() {
        assert_ne!(decision("official", &process(0, "", "")), "accepted");
        assert_ne!(
            decision("nanoda", &process(0, "NANODA_PROBE accepted\n", "")),
            "accepted"
        );
    }

    #[test]
    fn con_leche_invalid_is_a_semantic_rejection() {
        assert_eq!(
            decision(
                "con-leche",
                &process(1, "", "con-leche: invalid: type mismatch")
            ),
            "rejected"
        );
        assert_ne!(
            decision("con-leche", &process(1, "", "unrelated error")),
            "rejected"
        );
    }

    #[test]
    fn parsing_panics_and_unsupported_inputs_do_not_satisfy_negative_controls() {
        assert!(!expected_matches("reject", "parser_panic"));
        assert!(!expected_matches("reject", "declined"));
        assert_eq!(
            decision("nanoda", &process(12, "", "assertion failed")),
            "parser_panic"
        );
        assert_eq!(
            decision(
                "nanoda",
                &process(
                    20,
                    "NANODA_PROBE parsed\nNANODA_PROBE checking_panic\n",
                    "assertion failed"
                )
            ),
            "checking_panic"
        );
    }
}
