//! Reproducible cache pilot, inference controls and offline analysis in one process.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::artifacts::{sha256, write_json};
use crate::campaign::{Plan, TRACE_ANCHOR, lean_version, run_campaign};
use crate::feedback_analysis::{self, Comparison, Policy, Sample};
use crate::synthesis_trace::CacheTrace;
use crate::{Execution, Outcome, Result, execute_lean};

const TRIALS: [(&str, u64); 3] = [("seed-1", 1), ("seed-1-repeat", 1), ("seed-2", 2)];
pub(crate) const DEFAULT_PLAN: &[u8] = include_bytes!("../experiments/instance-cache/plan.json");
const DEFAULT_CONTROLS: &[u8] = include_bytes!("../experiments/instance-cache/controls.json");
const CONTROL_SOURCES: [(&str, &[u8]); 5] = [
    (
        "direct",
        include_bytes!("../experiments/instance-cache/controls/direct.lean"),
    ),
    (
        "identity_target",
        include_bytes!("../experiments/instance-cache/controls/identity_target.lean"),
    ),
    (
        "identity_with_explicit_source_type",
        include_bytes!(
            "../experiments/instance-cache/controls/identity_with_explicit_source_type.lean"
        ),
    ),
    (
        "abbrev_alias",
        include_bytes!("../experiments/instance-cache/controls/abbrev_alias.lean"),
    ),
    (
        "def_alias",
        include_bytes!("../experiments/instance-cache/controls/def_alias.lean"),
    ),
];

#[derive(Debug, Deserialize, Serialize)]
struct Control {
    id: String,
    expected_outcome: Outcome,
    new_queries: usize,
    cached_queries: usize,
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path)?).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn require(condition: bool, message: &str) -> Result<()> {
    if !condition {
        return Err(message.to_owned().into());
    }
    Ok(())
}

fn controls(raw: &[u8]) -> Result<Vec<Control>> {
    let controls: Vec<Control> = serde_json::from_slice(raw)?;
    require(
        !controls.is_empty() && controls.len() <= 256,
        "use 1..256 inference controls",
    )?;
    let mut ids = BTreeSet::new();
    for control in &controls {
        require(
            !control.id.is_empty()
                && control
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && ids.insert(&control.id),
            "control ids must be unique filename-safe names",
        )?;
    }
    Ok(controls)
}

/// Run the three bounded trials and the inference controls through library calls.
/// Defaults are embedded; `fixtures` can replace plan.json, controls.json and controls/*.lean.
/// The output directory must be new. No Python or helper executable is invoked.
pub fn run_experiment(
    program: &Path,
    fixtures: Option<&Path>,
    output: &Path,
    timeout: Duration,
) -> Result<Value> {
    require(!timeout.is_zero(), "timeout must be positive")?;
    let program = fs::canonicalize(program)?;
    let plan_bytes = match fixtures {
        Some(dir) => fs::read(dir.join("plan.json"))?,
        None => DEFAULT_PLAN.to_vec(),
    };
    let control_bytes = match fixtures {
        Some(dir) => fs::read(dir.join("controls.json"))?,
        None => DEFAULT_CONTROLS.to_vec(),
    };
    let plan: Plan = serde_json::from_slice(&plan_bytes)?;
    plan.validate()?;
    let controls = controls(&control_bytes)?;
    let mut sources = Vec::new();
    for control in &controls {
        let source = match fixtures {
            Some(dir) => fs::read(dir.join("controls").join(format!("{}.lean", control.id)))?,
            None => CONTROL_SOURCES
                .iter()
                .find(|(id, _)| *id == control.id)
                .ok_or("missing embedded control")?
                .1
                .to_vec(),
        };
        require(source.len() <= 16_384, "control source exceeds 16384 bytes")?;
        sources.push(source);
    }
    let version = lean_version(&program, &plan.lean_commit)?;
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    fs::write(output.join("plan.json"), &plan_bytes)?;
    fs::write(output.join("controls.json"), &control_bytes)?;
    fs::create_dir(output.join("controls"))?;
    write_json(
        &output.join("provenance.json"),
        &json!({
            "runner_version": env!("CARGO_PKG_VERSION"),
            "runner_sha256": sha256(&fs::read(std::env::current_exe()?)?),
            "cargo_lock_sha256": sha256(include_bytes!("../Cargo.lock")),
            "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
            "lean_version": version, "timeout_ms": timeout.as_millis(),
            "plan_sha256": sha256(&plan_bytes), "controls_sha256": sha256(&control_bytes),
        }),
    )?;
    for (control, source) in controls.iter().zip(&sources) {
        fs::write(
            output.join("controls").join(format!("{}.lean", control.id)),
            source,
        )?;
    }
    for (name, seed) in TRIALS {
        run_campaign(
            &program,
            &output.join("plan.json"),
            &output.join(name),
            plan.choices.len() as u64,
            seed,
            timeout,
        )?;
    }
    for (control, source) in controls.iter().zip(&sources) {
        let execution = execute_lean(&program, source, timeout)?;
        write_json(
            &output.join("controls").join(format!("{}.json", control.id)),
            &execution,
        )?;
    }
    analyze_experiment(output)
}

#[derive(Deserialize)]
struct RunRecord {
    choice: String,
    site: String,
    parent_sha256: Option<String>,
    source_file: String,
    trace: CacheTrace,
    retained: Option<bool>,
    execution: Execution,
}

#[derive(Deserialize)]
struct OracleRecord {
    parent_source: String,
    source_file: String,
    cache_consistency_alarm: bool,
    execution: Execution,
}

#[derive(Deserialize)]
struct CampaignRecord {
    plan_sha256: String,
    lean_version: String,
    signal_schema: String,
    coverage_measured: bool,
    external_model_calls: u64,
    rng_seed: u64,
    main_executions: u64,
    calibration_executions: usize,
    oracle_executions: usize,
    total_target_executions: u64,
    corpus_size: usize,
    catalog_exhausted: bool,
    runs: Vec<RunRecord>,
    oracle_replays: Vec<OracleRecord>,
}

fn artifact(directory: &Path, name: &str) -> Result<PathBuf> {
    require(
        Path::new(name).file_name().is_some_and(|n| n == name),
        "artifact name must be a single filename",
    )?;
    Ok(directory.join(name))
}

fn check_source(execution: &Execution, source: &[u8]) -> Result<()> {
    require(
        execution.source_sha256 == sha256(source) && execution.source_bytes == source.len(),
        "execution/source hash or size mismatch",
    )
}

fn alarm(execution: &Execution) -> bool {
    execution
        .stdout
        .contains("type class resolution cache hit differs")
        || execution
            .stderr
            .contains("type class resolution cache hit differs")
}

fn replay_diagnostics(output: &str, inserted_line: Option<usize>) -> Vec<String> {
    output
        .lines()
        .filter(|line| !line.trim_start().starts_with("[Meta.synthInstance.cache] "))
        .map(|line| {
            if let Some(inserted_line) = inserted_line
                && let Some((location, text)) = line
                    .strip_prefix("Probe.lean:")
                    .and_then(|rest| rest.split_once(": "))
            {
                // The checker inserts one line. Normalize diagnostic locations in the replay.
                let location = location
                    .split('-')
                    .map(|position| {
                        if let Some((row, column)) = position.split_once(':')
                            && let Ok(row) = row.parse::<usize>()
                            && row > inserted_line
                        {
                            return format!("{}:{column}", row - 1);
                        }
                        position.to_owned()
                    })
                    .collect::<Vec<_>>()
                    .join("-");
                return format!("Probe.lean:{location}: {text}");
            }
            line.to_owned()
        })
        .collect()
}

fn has_error_diagnostic(lines: &[Vec<String>; 2]) -> bool {
    lines.iter().flatten().any(|line| {
        let message = line
            .strip_prefix("Probe.lean:")
            .and_then(|rest| rest.split_once(": "))
            .map_or(line.as_str(), |(_, message)| message);
        message.starts_with("error:") || message.starts_with("error(")
    })
}

#[derive(Serialize)]
struct ConsistencyCheck<'a> {
    parent_source: &'a str,
    replay_source: &'a str,
    parent_outcome: &'a Outcome,
    replay_outcome: &'a Outcome,
    outcome_matches: bool,
    diagnostics_match: Option<bool>,
    replay_cached_queries: usize,
    replay_unrecognized_events: usize,
    cache_consistency_alarm: bool,
    panic_output: bool,
    evidence_complete: bool,
    passed: bool,
}

fn check_replay<'a>(
    parent: &'a RunRecord,
    replay: &'a OracleRecord,
    inserted_line: usize,
) -> ConsistencyCheck<'a> {
    let before = &parent.execution;
    let after = &replay.execution;
    let trace = CacheTrace::parse(&after.stdout);
    let outcome_matches = before.outcome == after.outcome;
    let diagnostics = |execution: &Execution, line| {
        [
            replay_diagnostics(&execution.stdout, line),
            replay_diagnostics(&execution.stderr, line),
        ]
    };
    let comparable = |execution: &Execution, diagnostics: &[Vec<String>; 2]| match execution.outcome
    {
        Outcome::ExitZero => true,
        Outcome::DiagnosticRejection => has_error_diagnostic(diagnostics),
        _ => false,
    };
    let before_diagnostics = diagnostics(before, None);
    let after_diagnostics = diagnostics(after, Some(inserted_line));
    let comparable_exits =
        comparable(before, &before_diagnostics) && comparable(after, &after_diagnostics);
    let diagnostics_match =
        (comparable_exits && outcome_matches && before.outcome == Outcome::DiagnosticRejection)
            .then(|| before_diagnostics == after_diagnostics);
    let evidence_complete =
        comparable_exits && trace.cached_queries > 0 && trace.unrecognized_events == 0;
    let panic_output = before.observations.panic_output || after.observations.panic_output;
    let passed = evidence_complete
        && outcome_matches
        && diagnostics_match != Some(false)
        && !replay.cache_consistency_alarm
        && !panic_output;
    ConsistencyCheck {
        parent_source: &parent.source_file,
        replay_source: &replay.source_file,
        parent_outcome: &before.outcome,
        replay_outcome: &after.outcome,
        outcome_matches,
        diagnostics_match,
        replay_cached_queries: trace.cached_queries,
        replay_unrecognized_events: trace.unrecognized_events,
        cache_consistency_alarm: replay.cache_consistency_alarm,
        panic_output,
        evidence_complete,
        passed,
    }
}

struct VerifiedTrial {
    normalized: Vec<Value>,
    samples: Vec<Sample>,
    summary: Value,
    main_hashes: BTreeSet<String>,
    oracle_hashes: BTreeSet<String>,
}

fn verify_trial(
    directory: &Path,
    plan: &Plan,
    plan_bytes: &[u8],
    seed: u64,
) -> Result<VerifiedTrial> {
    let report: CampaignRecord = read_json(&directory.join("report.json"))?;
    require(
        report.signal_schema == "cache-count-union-v1"
            && !report.coverage_measured
            && report.external_model_calls == 0,
        "unsupported campaign signal or scope",
    )?;
    require(
        report.plan_sha256 == sha256(plan_bytes)
            && fs::read(directory.join("plan.json"))? == plan_bytes,
        "trial plan mismatch",
    )?;
    require(
        report.lean_version.contains(&plan.lean_commit) && report.rng_seed == seed,
        "trial toolchain or RNG mismatch",
    )?;
    require(
        report.runs.len() == plan.choices.len()
            && report.main_executions == report.runs.len() as u64
            && report.catalog_exhausted,
        "trial did not exhaust the catalog",
    )?;
    let journal: Value = read_json(&directory.join("runs.json"))?;
    let raw_report: Value = read_json(&directory.join("report.json"))?;
    require(
        journal == raw_report["runs"],
        "final journal/report mismatch",
    )?;
    let mut retained = BTreeSet::new();
    let mut main_hashes = BTreeSet::new();
    let mut normalized = Vec::new();
    let mut samples = Vec::new();
    for (i, run) in report.runs.iter().enumerate() {
        let choice = plan
            .choices
            .iter()
            .find(|c| c.id == run.choice)
            .ok_or("unknown catalog choice")?;
        let source = fs::read(artifact(directory, &run.source_file)?)?;
        check_source(&run.execution, &source)?;
        require(
            source == plan.source(choice).as_bytes()
                && main_hashes.insert(run.execution.source_sha256.clone()),
            "duplicate candidate or local boundary mismatch",
        )?;
        require(
            run.site == plan.site
                && run.trace == CacheTrace::parse(&run.execution.stdout)
                && run.trace.unrecognized_events == 0,
            "site or trace mismatch",
        )?;
        require(
            run.execution.executions == i as u64 + 1 && run.retained.is_some(),
            "execution count or pending admission",
        )?;
        require(
            if i == 0 {
                run.choice == plan.initial && run.parent_sha256.is_none()
            } else {
                run.parent_sha256
                    .as_ref()
                    .is_some_and(|p| retained.contains(p))
            },
            "parent was not previously retained",
        )?;
        if run.retained == Some(true) {
            retained.insert(run.execution.source_sha256.clone());
        }
        normalized.push(json!({"choice":run.choice, "site":run.site, "parent_sha256":run.parent_sha256, "trace":run.trace, "retained":run.retained, "outcome":run.execution.outcome, "source_sha256":run.execution.source_sha256}));
        samples.push(Sample {
            choice: run.choice.clone(),
            trace: run.trace.clone(),
            outcome: run.execution.outcome.clone(),
        });
    }
    require(retained.len() == report.corpus_size, "corpus size mismatch")?;
    let predicted = feedback_analysis::replay(&samples, Policy::CountFeatureUnion);
    require(
        report
            .runs
            .iter()
            .enumerate()
            .all(|(i, r)| r.retained == Some(predicted.contains(&i))),
        "offline replay disagrees with live LibAFL admission",
    )?;
    let calibration: Vec<Execution> = read_json(&directory.join("calibration.json"))?;
    require(
        calibration.len() == 2 && report.calibration_executions == 2,
        "missing calibration",
    )?;
    let initial_source = plan.source(plan.choices.iter().find(|c| c.id == plan.initial).unwrap());
    for execution in &calibration {
        check_source(execution, initial_source.as_bytes())?;
        require(
            execution.outcome == Outcome::ExitZero
                && CacheTrace::parse(&execution.stdout) == samples[0].trace
                && samples[0].trace.cached_queries > 0,
            "calibration is not repeatable",
        )?;
    }
    let expected: BTreeMap<_, _> = report
        .runs
        .iter()
        .filter(|r| r.trace.cached_queries > 0)
        .map(|r| (&r.source_file, r))
        .collect();
    let actual: BTreeSet<_> = report
        .oracle_replays
        .iter()
        .map(|r| &r.parent_source)
        .collect();
    require(
        expected.keys().copied().eq(actual.iter().copied())
            && actual.len() == report.oracle_replays.len()
            && report.oracle_executions == actual.len(),
        "missing or duplicate consistency replay",
    )?;
    let mut oracle_hashes = BTreeSet::new();
    let mut consistency_checks = Vec::new();
    for replay in &report.oracle_replays {
        let parent = fs::read_to_string(artifact(directory, &replay.parent_source)?)?;
        let source = fs::read(artifact(directory, &replay.source_file)?)?;
        require(
            source
                == parent
                    .replacen(
                        TRACE_ANCHOR,
                        &format!(
                            "set_option debug.synthInstance.checkCacheHits true\n{TRACE_ANCHOR}"
                        ),
                        1,
                    )
                    .as_bytes(),
            "consistency replay changed more than the checker option",
        )?;
        check_source(&replay.execution, &source)?;
        require(
            replay.cache_consistency_alarm == alarm(&replay.execution),
            "consistency alarm does not match output",
        )?;
        oracle_hashes.insert(replay.execution.source_sha256.clone());
        let (before_checker, _) = parent
            .split_once(TRACE_ANCHOR)
            .ok_or("parent is missing the checker insertion point")?;
        let inserted_line = before_checker.bytes().filter(|byte| *byte == b'\n').count() + 1;
        consistency_checks.push(check_replay(
            expected[&replay.parent_source],
            replay,
            inserted_line,
        ));
    }
    require(
        report.total_target_executions
            == report.main_executions + calibration.len() as u64 + report.oracle_executions as u64,
        "execution budget mismatch",
    )?;
    Ok(VerifiedTrial {
        summary: json!({
            "rng_seed":seed, "report_sha256":sha256(&fs::read(directory.join("report.json"))?),
            "main_executions":report.main_executions, "calibration_executions":calibration.len(),
            "oracle_executions":report.oracle_executions, "total_target_executions":report.total_target_executions,
            "corpus_size":report.corpus_size, "retained_choices":predicted.iter().map(|&i| &samples[i].choice).collect::<Vec<_>>(),
            "zero_exits":samples.iter().filter(|s| s.outcome == Outcome::ExitZero).count(),
            "rejections":samples.iter().filter(|s| s.outcome == Outcome::DiagnosticRejection).count(),
            "oracle_outcomes":report.oracle_replays.iter().map(|r| &r.execution.outcome).collect::<Vec<_>>(),
            "consistency_checks":consistency_checks,
            "consistency_checks_passed":consistency_checks.iter().all(|check| check.passed),
        }),
        normalized,
        samples,
        main_hashes,
        oracle_hashes,
    })
}

fn by_choice(trial: &VerifiedTrial) -> BTreeMap<String, Value> {
    trial.normalized.iter().map(|r| (r["choice"].as_str().unwrap().to_owned(), json!({"trace":r["trace"], "outcome":r["outcome"], "source_sha256":r["source_sha256"]}))).collect()
}

fn csv_cell(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// Verify saved sources, provenance, traces and admission; rebuild only derived files.
/// This needs neither Lean, Python, nor the original fixture checkout.
pub fn analyze_experiment(directory: &Path) -> Result<Value> {
    let plan_bytes = fs::read(directory.join("plan.json"))?;
    let plan: Plan = serde_json::from_slice(&plan_bytes)?;
    plan.validate()?;
    let control_bytes = fs::read(directory.join("controls.json"))?;
    let controls = controls(&control_bytes)?;
    let provenance: Value = read_json(&directory.join("provenance.json"))?;
    require(
        provenance["plan_sha256"] == sha256(&plan_bytes)
            && provenance["controls_sha256"] == sha256(&control_bytes),
        "fixture snapshot/provenance mismatch",
    )?;
    let mut trials = Vec::new();
    for (name, seed) in TRIALS {
        trials.push(
            verify_trial(&directory.join(name), &plan, &plan_bytes, seed)
                .map_err(|e| format!("{name}: {e}"))?,
        );
    }
    let repeat_matched = trials[0].normalized == trials[1].normalized;
    let across_seeds = by_choice(&trials[0]) == by_choice(&trials[2]);
    let main_hashes: BTreeSet<_> = trials
        .iter()
        .flat_map(|t| t.main_hashes.iter().cloned())
        .collect();
    let oracle_hashes: BTreeSet<_> = trials
        .iter()
        .flat_map(|t| t.oracle_hashes.iter().cloned())
        .collect();
    let mut control_rows = Vec::new();
    let mut control_hashes = BTreeSet::new();
    for control in controls {
        let folder = directory.join("controls");
        let source = fs::read(folder.join(format!("{}.lean", control.id)))?;
        let record_file = folder.join(format!("{}.json", control.id));
        let execution: Execution = read_json(&record_file)?;
        check_source(&execution, &source)?;
        let trace = CacheTrace::parse(&execution.stdout);
        let matched = execution.outcome == control.expected_outcome
            && trace.new_queries == control.new_queries
            && trace.cached_queries == control.cached_queries
            && trace.unrecognized_events == 0
            && !execution.observations.panic_output;
        control_hashes.insert(execution.source_sha256.clone());
        control_rows.push(json!({"id":control.id, "expected":control, "outcome":execution.outcome, "trace":trace, "matches_prediction":matched, "source_sha256":execution.source_sha256, "record_sha256":sha256(&fs::read(record_file)?)}));
    }
    let mut comparisons: BTreeMap<&str, Vec<Comparison>> = BTreeMap::new();
    let mut csv = String::from(
        "trial,policy,retained,rejected_retained,represented_exact_count_profiles,choices\n",
    );
    for ((name, _), trial) in TRIALS.iter().zip(&trials) {
        let rows = feedback_analysis::compare(&trial.samples);
        for row in &rows {
            csv.push_str(&format!(
                "{},{},{},{},{},{}\n",
                csv_cell(name),
                csv_cell(row.policy.name()),
                row.retained,
                row.rejected_retained,
                row.represented_exact_count_profiles,
                csv_cell(&row.choices.join(";"))
            ));
        }
        comparisons.insert(name, rows);
    }
    let checks_passed = repeat_matched
        && across_seeds
        && control_rows.iter().all(|r| r["matches_prediction"] == true)
        && trials
            .iter()
            .all(|t| t.summary["consistency_checks_passed"] == true);
    let report = json!({
        "schema_version":1, "kind":"cache_pilot_and_inference_controls",
        "scope":"fixed hand-authored examples and offline comparisons; no model-quality or coverage evaluation",
        "coverage_measured":false, "external_model_calls":0, "provenance":provenance,
        "checks_passed":checks_passed, "same_seed_repeat_matched":repeat_matched, "outcomes_and_counts_stable_across_seeds":across_seeds,
        "total_target_executions":trials.iter().map(|t| t.summary["total_target_executions"].as_u64().unwrap()).sum::<u64>() + control_rows.len() as u64,
        "budget_scope":"candidate evaluations including calibration and consistency replays; excludes version/setup queries",
        "unique_main_sources":main_hashes.len(), "unique_oracle_sources":oracle_hashes.len(),
        "new_control_sources":control_hashes.difference(&main_hashes).count(),
        "unique_sources_across_all_phases":main_hashes.union(&oracle_hashes).cloned().collect::<BTreeSet<_>>().union(&control_hashes).count(),
        "trials":TRIALS.iter().zip(&trials).map(|((name, _), t)| (*name, &t.summary)).collect::<BTreeMap<_, _>>(),
        "controls":control_rows, "offline_policy_replays":comparisons,
        "exhaustive_order_analysis":feedback_analysis::exhaustive_orders(&trials[0].samples),
        "exhaustive_candidate_limit":feedback_analysis::EXHAUSTIVE_CANDIDATE_LIMIT,
    });
    write_json(&directory.join("report.json"), &report)?;
    fs::write(directory.join("feedback-comparison.csv"), csv)?;
    Ok(report)
}
