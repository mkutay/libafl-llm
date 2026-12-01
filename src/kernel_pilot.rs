//! Differential and metamorphic checks over shared, axiom-free Lean exports.

pub mod coverage;
pub(crate) mod process;
mod terms;

use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Outcome, Result,
    artifacts::{sha256, write_json},
};
use process::ProcessRecord;

const SEEDS: &str = include_str!("../experiments/kernel-pilot/Seeds.lean");
pub(crate) const LEAN_REVISION: &str = "611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9";
pub(crate) const NANODA_REVISION: &str = "7aa17cf6d5aca6a298db935f5a317076db2d1e25";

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

pub fn run(
    lean: &Path,
    nanoda: &Path,
    output: &Path,
    depth: u32,
    repeats: u32,
    timeout: Duration,
    profiles: bool,
) -> Result<Value> {
    if !(1..=8).contains(&repeats) {
        return Err("kernel repeats must be 1..8".into());
    }
    if !(1..=64).contains(&depth) {
        return Err("kernel depth must be 1..64".into());
    }
    if timeout.is_zero() {
        return Err("timeout must be positive".into());
    }
    let lean = fs::canonicalize(lean)?;
    let nanoda = fs::canonicalize(nanoda)?;
    let bin = lean.parent().ok_or("Lean bin directory missing")?;
    let exporter = bin.join("leanexport");
    let official = bin.join("leanchecker");
    let con_leche = bin.join("con-leche");
    let binaries = json!({
        "runner":process::binary(&std::env::current_exe()?)?,
        "lean":process::binary(&lean)?,"exporter":process::binary(&exporter)?,
        "official":process::binary(&official)?,"nanoda":process::binary(&nanoda)?,
        "con-leche":process::binary(&con_leche)?
    });
    fs::create_dir(output)?;
    let output = fs::canonicalize(output)?;
    let setup = output.join("setup");
    fs::create_dir(&setup)?;
    fs::create_dir(output.join("cases"))?;
    fs::create_dir(output.join("observations"))?;
    let mut environment = BTreeMap::new();
    environment.insert(
        "LLVM_PROFILE_FILE".into(),
        setup
            .join("setup-%p.profraw")
            .to_string_lossy()
            .into_owned(),
    );
    environment.insert(
        "PATH".into(),
        format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        ),
    );
    environment.insert(
        "LEAN_PATH".into(),
        format!(
            "{}:{}",
            setup.display(),
            std::env::var("LEAN_PATH").unwrap_or_default()
        ),
    );
    let version = process::run(&lean, &["--version".into()], &setup, &environment, timeout)?;
    write_json(&setup.join("lean-version.json"), &version)?;
    if version.exit_code != Some(0) || !version.stdout.contains(LEAN_REVISION) {
        return Err("kernel pilot requires the pinned Lean revision".into());
    }
    let adapter = process::run(
        &nanoda,
        &["--version".into()],
        &setup,
        &environment,
        timeout,
    )?;
    write_json(&setup.join("nanoda-version.json"), &adapter)?;
    if adapter.exit_code != Some(0) || !adapter.stdout.contains(NANODA_REVISION) {
        return Err("expected the shipped, pinned nanoda-probe adapter".into());
    }
    fs::write(setup.join("Seeds.lean"), SEEDS)?;
    let compile = process::run(
        &lean,
        &["-o".into(), "Seeds.olean".into(), "Seeds.lean".into()],
        &setup,
        &environment,
        timeout,
    )?;
    write_json(&setup.join("compile.json"), &compile)?;
    if compile.exit_code != Some(0) {
        return Err("kernel seed compilation failed; inspect setup/compile.json".into());
    }
    let mut args = vec!["Seeds".into(), "--".into()];
    args.extend(
        terms::TARGETS
            .iter()
            .map(|name| format!("KernelPilot.{name}")),
    );
    args.push("KernelPilot.unequalClaim".into());
    let export = process::run(&exporter, &args, &setup, &environment, timeout)?;
    write_json(&setup.join("export.json"), &export)?;
    if export.exit_code != Some(0) {
        return Err("kernel export failed; inspect setup/export.json".into());
    }
    fs::write(output.join("seed.ndjson"), &export.stdout)?;
    let cases = terms::calibrated(&export.stdout, depth)?;
    let manifest = json!({
        "schema":"kernel-pilot-v2","lean_revision":LEAN_REVISION,"nanoda_revision":NANODA_REVISION,
        "binaries":binaries,"depth":depth,"repeats":repeats,"timeout_ms":timeout.as_millis(),
        "profiles":profiles,"seed_sha256":sha256(export.stdout.as_bytes()),
        "implementation_sha256":{
            "kernel_pilot.rs":sha256(include_bytes!("kernel_pilot.rs")),
            "terms.rs":sha256(include_bytes!("kernel_pilot/terms.rs")),
            "process.rs":sha256(include_bytes!("kernel_pilot/process.rs"))
        },
        "source_sha256":sha256(SEEDS.as_bytes()),"cargo_lock_sha256":sha256(include_bytes!("../Cargo.lock")),
        "os":std::env::consts::OS,"arch":std::env::consts::ARCH,
        "model_requests":0,"feedback_admission":false,
        "cases":cases.iter().map(|c|json!({"id":c.id,"family":c.family,"target":c.target,"expected":c.expected,"sha256":sha256(c.ndjson.as_bytes())})).collect::<Vec<_>>()
    });
    write_json(&output.join("plan.json"), &manifest)?;
    let mut index = vec![];
    for case in &cases {
        let directory = output.join("cases").join(&case.id);
        fs::create_dir(&directory)?;
        fs::write(directory.join("input.ndjson"), &case.ndjson)?;
        write_json(
            &directory.join("nanoda.json"),
            &json!({
                "export_file_path":"input.ndjson","num_threads":1,"stack_size_bytes":33554432,
                "permitted_axioms":[],"unpermitted_axiom_hard_error":true,
                "nat_extension":true,"string_extension":true,"print_success_message":false
            }),
        )?;
        for repeat in 1..=repeats {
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
                let mut env = BTreeMap::new();
                if profiles && checker == "nanoda" {
                    env.insert(
                        "LLVM_PROFILE_FILE".into(),
                        directory
                            .join(format!("profile-{repeat}.profraw"))
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
                let execution = process::run(program, &args, &directory, &env, timeout);
                let (process, runner_error) = match execution {
                    Ok(record) => (Some(record), None),
                    Err(error) => (None, Some(error.to_string())),
                };
                let observation = Observation {
                    case: case.id.clone(),
                    checker: checker.into(),
                    repeat,
                    input_sha256: sha256(case.ndjson.as_bytes()),
                    process,
                    runner_error,
                    config_sha256: (checker == "nanoda")
                        .then(|| fs::read(directory.join("nanoda.json")).map(|b| sha256(&b)))
                        .transpose()?,
                    profile_sha256: if profiles && checker == "nanoda" {
                        fs::read(directory.join(format!("profile-{repeat}.profraw")))
                            .ok()
                            .map(|b| sha256(&b))
                    } else {
                        None
                    },
                };
                let path = format!("observations/{}-{checker}-{repeat}.json", case.id);
                write_json(&output.join(&path), &observation)?;
                index.push(json!({"path":path,"sha256":sha256(&fs::read(output.join(&path))?)}));
                write_json(&output.join("index.json"), &index)?;
            }
        }
    }
    analyze(&output)
}

pub fn analyze(output: &Path) -> Result<Value> {
    let manifest: Value = serde_json::from_slice(&fs::read(output.join("plan.json"))?)?;
    let legacy = manifest["schema"] == "kernel-pilot-v1";
    if !legacy && manifest["schema"] != "kernel-pilot-v2" {
        return Err("unsupported kernel schema".into());
    }
    let seed = fs::read_to_string(output.join("seed.ndjson"))?;
    if manifest["seed_sha256"] != sha256(seed.as_bytes()) {
        return Err("changed kernel seed export".into());
    }
    let source = fs::read(output.join("setup/Seeds.lean"))?;
    if manifest["source_sha256"] != sha256(&source) {
        return Err("changed kernel seed source".into());
    }
    let export: ProcessRecord =
        serde_json::from_slice(&fs::read(output.join("setup/export.json"))?)?;
    if export.exit_code != Some(0) || export.stdout != seed {
        return Err("seed export does not match exporter output".into());
    }
    let depth = manifest["depth"]
        .as_u64()
        .ok_or("missing depth")?
        .try_into()?;
    let repeats = manifest["repeats"].as_u64().ok_or("missing repeats")?;
    if !(1..=8).contains(&repeats) {
        return Err("kernel repeats must be 1..8".into());
    }
    let cases = if legacy {
        terms::generate(&seed, depth)?
    } else {
        terms::calibrated(&seed, depth)?
    };
    let generated: Vec<_> = cases.iter().map(|c|json!({"id":c.id,"family":c.family,"target":c.target,"expected":c.expected,"sha256":sha256(c.ndjson.as_bytes())})).collect();
    if manifest["cases"] != json!(generated) {
        return Err("case plan differs from regenerated mutations".into());
    }
    let index: Vec<Value> = serde_json::from_slice(&fs::read(output.join("index.json"))?)?;
    let mut records = BTreeMap::new();
    for entry in &index {
        let path = entry["path"].as_str().ok_or("missing record path")?;
        if !path.starts_with("observations/") || path.contains("..") {
            return Err("invalid record path".into());
        }
        let bytes = fs::read(output.join(path))?;
        if entry["sha256"] != sha256(&bytes) {
            return Err(format!("changed kernel observation {path}").into());
        }
        let row: Observation = serde_json::from_slice(&bytes)?;
        if records
            .insert((row.case.clone(), row.checker.clone(), row.repeat), row)
            .is_some()
        {
            return Err("duplicate kernel observation".into());
        }
    }
    let mut counts: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut distinct = std::collections::BTreeSet::new();
    let mut rows = vec![];
    let mut checks_passed = true;
    let mut kernel_calibration_passed = true;
    let mut parser_calibration_passed = true;
    for case in &cases {
        let input = fs::read(output.join("cases").join(&case.id).join("input.ndjson"))?;
        if input != case.ndjson.as_bytes() {
            return Err(format!("changed input {}", case.id).into());
        }
        let hash = sha256(&input);
        distinct.insert(hash.clone());
        let mut previous = BTreeMap::new();
        for repeat in 1..=repeats {
            let mut observed = BTreeMap::new();
            for checker in ["official", "nanoda", "con-leche"] {
                let key = (case.id.clone(), checker.to_string(), repeat.try_into()?);
                let record = records
                    .remove(&key)
                    .ok_or_else(|| format!("missing observation {key:?}"))?;
                if record.input_sha256 != hash {
                    return Err("observation/input binding mismatch".into());
                }
                if !legacy && checker == "nanoda" {
                    let config = fs::read(output.join("cases").join(&case.id).join("nanoda.json"))?;
                    if record.config_sha256.as_deref() != Some(sha256(&config).as_str()) {
                        return Err("changed Nanoda config".into());
                    }
                    if manifest["profiles"] == true {
                        let profile = fs::read(
                            output
                                .join("cases")
                                .join(&case.id)
                                .join(format!("profile-{repeat}.profraw")),
                        )?;
                        if record.profile_sha256.as_deref() != Some(sha256(&profile).as_str()) {
                            return Err("changed or missing Nanoda profile".into());
                        }
                    }
                }
                let verdict = record
                    .process
                    .as_ref()
                    .map_or("runner_error", |process| decision(checker, process));
                *counts
                    .entry(checker.into())
                    .or_default()
                    .entry(verdict.into())
                    .or_default() += 1;
                let matches = expected_matches(&case.expected, verdict);
                let stable = previous.get(checker).is_none_or(|old| old == verdict);
                previous.insert(checker, verdict.to_owned());
                checks_passed &= matches && stable;
                if case.expected == "parse_failure" {
                    parser_calibration_passed &= matches && stable;
                } else {
                    kernel_calibration_passed &= matches && stable;
                }
                observed.insert(checker, verdict.to_owned());
            }
            let acceptance: Vec<_> = observed.values().map(|v| v == "accepted").collect();
            let accept_refuse_disagreement =
                acceptance.iter().any(|v| *v) && acceptance.iter().any(|v| !*v);
            let semantic_accept_reject_disagreement = case.expected != "parse_failure"
                && observed.values().any(|v| v == "accepted")
                && observed.values().any(|v| v == "rejected");
            rows.push(json!({"case":case.id,"family":case.family,"target":case.target,"expected":case.expected,"repeat":repeat,"observed":observed,"accept_refuse_disagreement":accept_refuse_disagreement,"semantic_accept_reject_disagreement":semantic_accept_reject_disagreement}));
        }
    }
    if !records.is_empty() {
        return Err("unexpected extra kernel observations".into());
    }
    let totals = [
        "timeout",
        "signal",
        "runner_error",
        "unknown_failure",
        "unsupported_input",
        "declined",
    ]
    .into_iter()
    .map(|verdict| {
        (
            verdict,
            counts
                .values()
                .map(|c| c.get(verdict).copied().unwrap_or(0))
                .sum::<usize>(),
        )
    })
    .collect::<BTreeMap<_, _>>();
    let report = json!({
        "schema":"kernel-pilot-report-v1","checks_passed":checks_passed,
        "kernel_calibration_passed":kernel_calibration_passed,"parser_calibration_passed":parser_calibration_passed,
        "cases":cases.len(),"distinct_exports":distinct.len(),"checker_executions":index.len(),
        "setup_target_executions":2,"version_queries":2,"model_requests":0,
        "expected_accept":cases.iter().filter(|c|c.expected=="accept").count(),
        "expected_reject":cases.iter().filter(|c|c.expected=="reject").count(),
        "parser_controls":cases.iter().filter(|c|c.expected=="parse_failure").count(),
        "counts":counts,"comparisons":rows,
        "missing_observations":0,"process_and_domain_outcomes":totals,
        "accept_refuse_disagreements":rows.iter().filter(|r|r["accept_refuse_disagreement"]==true).count(),
        "semantic_accept_reject_disagreements":rows.iter().filter(|r|r["semantic_accept_reject_disagreement"]==true).count(),
        "native_coverage_measured":false,
        "nanoda_panic_interpretation":"Checking-stage panics are preserved separately. Nanoda uses assertions for invalid judgments; these are not automatically implementation defects."
    });
    write_json(&output.join("report.json"), &report)?;
    Ok(report)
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

    fn archive() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("setup")).unwrap();
        fs::create_dir(root.join("cases")).unwrap();
        fs::create_dir(root.join("observations")).unwrap();
        let seed = include_str!("../experiments/kernel-pilot/seed.ndjson");
        fs::write(root.join("seed.ndjson"), seed).unwrap();
        fs::write(root.join("setup/Seeds.lean"), SEEDS).unwrap();
        write_json(&root.join("setup/export.json"), &process(0, seed, "")).unwrap();
        let cases = terms::calibrated(seed, 1).unwrap();
        let config = b"{}";
        let profile = b"synthetic profile";
        let mut index = vec![];
        for case in &cases {
            let path = root.join("cases").join(&case.id);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("input.ndjson"), &case.ndjson).unwrap();
            fs::write(path.join("nanoda.json"), config).unwrap();
            fs::write(path.join("profile-1.profraw"), profile).unwrap();
            for checker in ["official", "nanoda", "con-leche"] {
                let p = match (checker, case.expected.as_str()) {
                    ("official", "accept") => {
                        process(0, "Lean default kernel accepts the solution", "")
                    }
                    ("official", "reject") => {
                        process(1, "Lean default kernel rejects the solution:", "")
                    }
                    ("official", _) => process(1, "", "Invalid JSON"),
                    ("nanoda", "accept") => {
                        process(0, "NANODA_PROBE parsed\nNANODA_PROBE accepted\n", "")
                    }
                    ("nanoda", "reject") => {
                        process(20, "NANODA_PROBE parsed\nNANODA_PROBE checking_panic\n", "")
                    }
                    ("nanoda", _) => process(11, "", "invalid JSON"),
                    (_, "accept") => process(0, "con-leche: accepted 12 declarations", ""),
                    (_, "reject") => process(1, "", "con-leche: invalid: type mismatch"),
                    _ => process(3, "", "parse error"),
                };
                let row = Observation {
                    case: case.id.clone(),
                    checker: checker.into(),
                    repeat: 1,
                    input_sha256: sha256(case.ndjson.as_bytes()),
                    process: Some(p),
                    runner_error: None,
                    config_sha256: (checker == "nanoda").then(|| sha256(config)),
                    profile_sha256: (checker == "nanoda").then(|| sha256(profile)),
                };
                let path = format!("observations/{}-{checker}-1.json", case.id);
                write_json(&root.join(&path), &row).unwrap();
                index.push(
                    json!({"path":path,"sha256":sha256(&fs::read(root.join(&path)).unwrap())}),
                );
            }
        }
        write_json(&root.join("plan.json"),&json!({"schema":"kernel-pilot-v2","depth":1,"repeats":1,"profiles":true,
            "seed_sha256":sha256(seed.as_bytes()),"source_sha256":sha256(SEEDS.as_bytes()),
            "cases":cases.iter().map(|c|json!({"id":c.id,"family":c.family,"target":c.target,"expected":c.expected,"sha256":sha256(c.ndjson.as_bytes())})).collect::<Vec<_>>()})).unwrap();
        write_json(&root.join("index.json"), &index).unwrap();
        directory
    }

    #[test]
    fn offline_verification_rejects_changed_profiles_and_configs() {
        let directory = archive();
        let root = directory.path();
        assert_eq!(analyze(root).unwrap()["checks_passed"], true);
        fs::write(root.join("cases/seed/profile-1.profraw"), b"changed").unwrap();
        assert!(analyze(root).unwrap_err().to_string().contains("profile"));
        fs::write(
            root.join("cases/seed/profile-1.profraw"),
            b"synthetic profile",
        )
        .unwrap();
        fs::write(
            root.join("cases/seed/nanoda.json"),
            b"{\"unsafe_permit_all_axioms\":true}",
        )
        .unwrap();
        assert!(analyze(root).unwrap_err().to_string().contains("config"));
    }

    #[test]
    fn offline_verification_requires_complete_unchanged_records() {
        let directory = archive();
        let root = directory.path();
        let bytes = fs::read(root.join("index.json")).unwrap();
        let mut index: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        index.pop();
        write_json(&root.join("index.json"), &index).unwrap();
        assert!(
            analyze(root)
                .unwrap_err()
                .to_string()
                .contains("missing observation")
        );
        fs::write(root.join("index.json"), bytes).unwrap();
        fs::write(root.join("observations/seed-official-1.json"), b"{}").unwrap();
        assert!(
            analyze(root)
                .unwrap_err()
                .to_string()
                .contains("changed kernel observation")
        );
    }
}
