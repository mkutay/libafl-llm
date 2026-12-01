//! Calibration and one-step structured mutations at fixed elaboration sites.

pub mod coercions;
pub mod ollama;
mod returned_instance;

use std::{fs, path::Path, time::Duration};

use libafl::{inputs::BytesInput, state::NopState};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

use crate::{
    Execution, Outcome, Result,
    artifacts::{sha256, write_json},
    campaign::lean_version,
    elaborator_observability::Message,
    execute_lean_with_args, execute_lean_with_stdin,
};

const PLAN: &str = include_str!("../experiments/fixed-sites/pilot.json");
const SELECTION_PLAN: &str = include_str!("../experiments/fixed-sites/instance-selection.json");
const FLAGS: &[&str] = &["--json", "-Dtrace.Meta.synthInstance.cache=true"];
const SELECTION_FLAGS: &[&str] = &[
    "--json",
    "-Dtrace.Meta.synthInstance.cache=true",
    "-Dtrace.Meta.synthInstance=true",
    "-Dpp.fullNames=true",
];
const DEADLINE: Duration = Duration::from_secs(10);
const WITNESS: &str = "class PilotTraceWitness where\ninstance : PilotTraceWitness := ⟨⟩\nexample : PilotTraceWitness := inferInstance";

fn parse_terms<T: DeserializeOwned>(
    lean: &Path,
    output: &Path,
    script: &str,
    deadline: Duration,
    bodies: &[&str],
) -> Result<Vec<T>> {
    if bodies.is_empty() {
        return Ok(Vec::new());
    }
    let input = serde_json::to_vec(bodies)?;
    fs::write(output.join("parser.lean"), script)?;
    fs::write(output.join("parser-input.json"), &input)?;
    let execution = execute_lean_with_stdin(lean, script.as_bytes(), deadline, &["--run"], &input)?;
    write_json(&output.join("parser-execution.json"), &execution)?;
    if execution.outcome != Outcome::ExitZero {
        return Err("Lean term parser failed; inspect parser-execution.json".into());
    }
    let parsed: Vec<T> = serde_json::from_str(&execution.stdout)?;
    if parsed.len() != bodies.len() {
        return Err("Lean term parser returned the wrong number of rows".into());
    }
    Ok(parsed)
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Observer {
    #[default]
    Cache,
    Selection,
}

impl Observer {
    fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Cache => FLAGS,
            Self::Selection => SELECTION_FLAGS,
        }
    }
}

#[derive(Deserialize)]
struct Pilot {
    lean_commit: String,
    instruction: String,
    sites: Vec<Site>,
    #[serde(default)]
    observer: Observer,
}

impl Pilot {
    fn read_from(archive: &Path) -> Result<(Self, &'static str)> {
        let bytes = fs::read(archive.join("pilot.json"))?;
        let embedded = [PLAN, SELECTION_PLAN]
            .into_iter()
            .find(|plan| plan.as_bytes() == bytes)
            .ok_or("the archive uses a different fixed-site plan")?;
        Ok((serde_json::from_str(embedded)?, embedded))
    }
}

#[derive(Clone, Deserialize)]
struct Site {
    id: String,
    prefix: String,
    seed: String,
    check: String,
    result_type: String,
    alternative: String,
    goal: String,
    nearby_goal: String,
    dictionary: String,
    controls: Vec<Control>,
    #[serde(default)]
    open_scope: Option<String>,
    #[serde(default)]
    hidden_instance_line: Option<String>,
}

#[derive(Clone, Deserialize)]
struct Control {
    id: String,
    body: Option<String>,
    exit: i32,
    #[serde(flatten)]
    expected: Observed,
}

#[derive(Clone, Deserialize, Serialize, Default, PartialEq)]
struct Observed {
    events: Vec<String>,
    pair: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    synthesis_results: Option<Vec<String>>,
}

impl Site {
    fn prompt(&self, instruction: &str) -> String {
        format!(
            "{instruction}\n\n{}  -- BEGIN EDIT\n  {}\n  -- END EDIT\n",
            self.prefix, self.seed
        )
    }

    fn source(&self, body: &str) -> String {
        let body = body
            .lines()
            .map(|line| format!("  {line}\n"))
            .collect::<String>();
        format!("{}{body}{}\n\n{WITNESS}\n", self.prefix, self.check)
    }

    /// The same five term contexts are filled with the seed and an in-scope alternative.
    fn structured(&self) -> Vec<(&'static str, String)> {
        let Self {
            seed,
            alternative,
            result_type,
            goal,
            nearby_goal,
            dictionary,
            ..
        } = self;
        let mut templates = [
            ("bind_result", format!("let v : {result_type} := BODY; v")),
            (
                "repeat_goal",
                format!("let _ : {goal} := inferInstance; BODY"),
            ),
            (
                "nearby_goal",
                format!("let _ : {nearby_goal} := inferInstance; BODY"),
            ),
            (
                "shadow_goal",
                format!("letI : {goal} := {dictionary}; BODY"),
            ),
            (
                "supply_nearby",
                format!(
                    "letI : {nearby_goal} := {dictionary}; let _ : {nearby_goal} := inferInstance; BODY"
                ),
            ),
        ];
        if let Some(scope) = &self.open_scope {
            templates[4] = ("open_scope", format!("open scoped {scope} in BODY"));
        }
        let mut attempts = Vec::new();
        for (name, template) in templates {
            for term in [seed, alternative] {
                attempts.push((name, template.replace("BODY", term)));
            }
        }
        attempts
    }

    fn observe(
        &self,
        stdout: &str,
        outcome: &Outcome,
        body_lines: usize,
        witness_line: usize,
        observer: Observer,
    ) -> Result<Observed> {
        if !matches!(outcome, Outcome::ExitZero | Outcome::DiagnosticRejection) {
            return Err("incomplete target execution".into());
        }
        let start = self.prefix.lines().count() + 1;
        let end = start + body_lines;
        let class = self.goal.split_whitespace().next();
        let mut saw_witness = false;
        let mut saw_error = false;
        let mut observed = Observed {
            synthesis_results: matches!(observer, Observer::Selection).then(Vec::new),
            ..Observed::default()
        };
        for line in stdout.lines() {
            let msg: Message<'_> = serde_json::from_str(line)?;
            saw_error |= msg.severity == "error";
            if msg.kind == "trace" {
                if let Some(results) = &mut observed.synthesis_results
                    && (start..end).contains(&msg.pos.line)
                    && let Some(result) = synthesis_result(&msg.data, &self.goal)?
                {
                    results.push(result.to_owned());
                }
                for trace in msg.data.lines().map(str::trim_start) {
                    let Some(event) = trace.strip_prefix("[Meta.synthInstance.cache] ") else {
                        continue;
                    };
                    let goal = event
                        .strip_prefix("new: ")
                        .or_else(|| event.strip_prefix("cached: "))
                        .ok_or("unrecognized cache trace")?;
                    saw_witness |= msg.pos.line == witness_line && goal == "PilotTraceWitness";
                    if (start..end).contains(&msg.pos.line)
                        && goal.split_whitespace().next() == class
                    {
                        observed.events.push(event.to_owned());
                    }
                }
            } else if !self.check.is_empty()
                && msg.pos.line == end
                && msg.severity == "information"
                && *outcome == Outcome::ExitZero
            {
                if observed.pair.is_some() || !is_nat_pair(&msg.data) {
                    return Err("ambiguous evaluation result at the check line".into());
                }
                observed.pair = Some(msg.data);
            }
        }
        if !saw_witness {
            return Err("missing trace from the retained witness".into());
        }
        if saw_error != (*outcome == Outcome::DiagnosticRejection) {
            return Err("Lean diagnostics and exit status disagree".into());
        }
        if !self.check.is_empty() && *outcome == Outcome::ExitZero && observed.pair.is_none() {
            return Err("missing evaluation result".into());
        }
        if let Some(results) = &observed.synthesis_results {
            let queries = observed
                .events
                .iter()
                .filter(|event| {
                    event
                        .split_once(": ")
                        .is_some_and(|(_, goal)| goal == self.goal)
                })
                .count();
            if queries != results.len() {
                return Err("missing or unattributed result for a target instance query".into());
            }
        }
        Ok(observed)
    }
}

fn synthesis_result<'a>(data: &'a str, target: &str) -> Result<Option<&'a str>> {
    let mut lines = data.lines();
    let goal = lines
        .next()
        .and_then(|line| line.strip_prefix("[Meta.synthInstance] "))
        .and_then(|heading| heading.split_once(' ').map(|(_, goal)| goal));
    if goal != Some(target) {
        return Ok(None);
    }
    // The root query's result is an immediate child. Nested answers can have different goals.
    let mut results = lines.filter_map(|line| line.strip_prefix("  [Meta.synthInstance] result "));
    let result = results
        .next()
        .ok_or("target instance query has no result trace")?;
    if results.next().is_some() {
        return Err("ambiguous result trace for target instance query".into());
    }
    Ok(Some(result.strip_suffix(" (cached)").unwrap_or(result)))
}

fn is_nat_pair(data: &str) -> bool {
    let Some((a, b)) = data
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .and_then(|s| s.split_once(", "))
    else {
        return false;
    };
    [a, b]
        .iter()
        .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Serialize)]
struct Row {
    site: String,
    attempt: String,
    exit: Option<i32>,
    outcome: Outcome,
    observed: Option<Observed>,
    observation_error: Option<String>,
    seconds: f64,
}

#[derive(Serialize)]
struct BodyRun<'a> {
    body: &'a str,
    source: String,
    execution: Execution,
    result: Row,
}

fn evaluate_body<'a>(
    lean: &Path,
    site: &Site,
    attempt: &str,
    body: &'a str,
    observer: Observer,
) -> Result<BodyRun<'a>> {
    let source = site.source(body);
    let execution = execute_lean_with_args(
        lean,
        source.as_bytes(),
        DEADLINE,
        &mut NopState::<BytesInput>::new(),
        observer.flags(),
    )?;
    Ok(observe_body(
        site, attempt, body, observer, source, execution,
    ))
}

fn observe_body<'a>(
    site: &Site,
    attempt: &str,
    body: &'a str,
    observer: Observer,
    source: String,
    execution: Execution,
) -> BodyRun<'a> {
    let observed = site.observe(
        &execution.stdout,
        &execution.outcome,
        body.lines().count(),
        source.lines().count(),
        observer,
    );
    let (observed, observation_error) = match observed {
        Ok(data) => (Some(data), None),
        Err(error) => (None, Some(error.to_string())),
    };
    let result = Row {
        site: site.id.clone(),
        attempt: attempt.to_owned(),
        observed,
        observation_error,
        exit: execution.exit_code,
        outcome: execution.outcome.clone(),
        seconds: execution.elapsed_seconds,
    };
    BodyRun {
        body,
        source,
        execution,
        result,
    }
}

fn run_body(
    lean: &Path,
    output: &Path,
    site: &Site,
    attempt: &str,
    body: &str,
    observer: Observer,
) -> Result<Row> {
    let run = evaluate_body(lean, site, attempt, body, observer)?;
    let record = output.join(&site.id).join(format!("{attempt}.json"));
    write_json(&record, &run)?;
    Ok(run.result)
}

/// Archive calibrated controls, model-visible prompts and the structured arm in a fresh directory.
pub fn run_fixed_sites(lean: &Path, output: &Path) -> Result<()> {
    run_fixed_sites_study(lean, output, "pilot")
}

/// Run the baseline and repeated controls for an embedded fixed-site study.
pub fn run_fixed_sites_study(lean: &Path, output: &Path, study: &str) -> Result<()> {
    let plan = match study {
        "pilot" => PLAN,
        "instance-selection" => SELECTION_PLAN,
        returned_instance::STUDY => return returned_instance::calibrate(lean, output),
        _ => return Err("expected --study pilot, instance-selection or returned-instance".into()),
    };
    let pilot: Pilot = serde_json::from_str(plan)?;
    let lean = lean.canonicalize()?;
    let version = lean_version(&lean, &pilot.lean_commit)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    fs::write(output.join("pilot.json"), plan)?;
    write_json(
        &output.join("provenance.json"),
        &json!({
            "lean":lean, "version":version, "flags":pilot.observer.flags(), "timeout_ms":DEADLINE.as_millis(),
            "plan_sha256":sha256(plan.as_bytes()), "cargo_lock_sha256":sha256(include_bytes!("../Cargo.lock")),
            "runner_sha256":sha256(&fs::read(std::env::current_exe()?)?),
            "os":std::env::consts::OS, "arch":std::env::consts::ARCH
        }),
    )?;

    let mut calibration = Vec::new();
    let mut calibration_passed = true;
    for site in &pilot.sites {
        let dir = output.join(&site.id);
        fs::create_dir(&dir)?;
        fs::write(dir.join("prompt.txt"), site.prompt(&pilot.instruction))?;
        for control in &site.controls {
            let body = control.body.as_deref().unwrap_or(&site.seed);
            for repeat in 1..=2 {
                let id = format!("control-{}-{repeat}", control.id);
                let row = run_body(&lean, output, site, &id, body, pilot.observer)?;
                calibration_passed &= row.exit == Some(control.exit)
                    && row.observed.as_ref() == Some(&control.expected);
                calibration.push(row);
            }
        }
    }
    let mut structured = Vec::new();
    if calibration_passed {
        for site in &pilot.sites {
            for (i, (operator, body)) in site.structured().iter().enumerate() {
                let id = format!("structured-{:02}-{operator}", i + 1);
                structured.push(run_body(&lean, output, site, &id, body, pilot.observer)?);
            }
        }
    }
    let complete = calibration_passed && structured.iter().all(|row| row.observed.is_some());
    write_json(
        &output.join("report.json"),
        &json!({
            "calibration_passed":calibration_passed, "observations_complete":complete,
            "calibration":calibration, "structured":structured
        }),
    )?;
    if !complete {
        return Err(
            "incomplete observations or failed calibration; inspect report.json and raw records"
                .into(),
        );
    }
    println!(
        "{} calibration evaluations, {} structured attempts",
        calibration.len(),
        structured.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_witness_is_distinct_from_a_measured_body_with_no_queries() {
        let pilot: Pilot = serde_json::from_str(PLAN).unwrap();
        let site = pilot.sites.iter().find(|site| site.id == "binder").unwrap();
        let last = site.source("ctx").lines().count();
        let trace = |line, goal| {
            json!({
                "kind":"trace", "severity":"information", "pos":{"line":line},
                "data":format!("[Meta.synthInstance.cache] new: {goal}")
            })
            .to_string()
        };
        let prefix = trace(3, "Foo α");
        assert!(
            site.observe(&prefix, &Outcome::ExitZero, 1, last, Observer::Cache)
                .is_err()
        );
        let complete = format!("{prefix}\n{}", trace(last, "PilotTraceWitness"));
        let seen = site
            .observe(&complete, &Outcome::ExitZero, 1, last, Observer::Cache)
            .unwrap();
        assert!(seen.events.is_empty());
    }

    #[test]
    fn reads_the_root_selection_instead_of_nested_results() {
        let data = "[Meta.synthInstance] ✅️ Pick Nat\n  [Meta.synthInstance] ✅️ Other\n    [Meta.synthInstance] result nested\n  [Meta.synthInstance] result Alternate.preferredPick (cached)";
        assert_eq!(
            synthesis_result(data, "Pick Nat").unwrap(),
            Some("Alternate.preferredPick")
        );
        assert_eq!(synthesis_result(data, "Other").unwrap(), None);
        assert!(synthesis_result("[Meta.synthInstance] ✅️ Pick Nat", "Pick Nat").is_err());
    }
}
