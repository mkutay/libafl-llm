//! Source-local elaborator observations from Lean's JSON diagnostics.

use std::{io::Write, path::Path, time::Duration};

use libafl::{inputs::BytesInput, state::NopState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Execution, Outcome, Result,
    artifacts::sha256,
    campaign::{Plan, lean_version},
    execute_lean_with_args,
    experiment::DEFAULT_PLAN,
    synthesis_trace::CacheTrace,
};

const CACHE_ONLY: &[&str] = &["--json"];
const INSTANCE_SEARCH: &[&str] = &["--json", "-Dtrace.Meta.synthInstance=true"];
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct Position {
    pub line: usize,
    pub column: Option<usize>,
}

#[derive(Deserialize)]
pub(crate) struct Message<'a> {
    pub kind: &'a str,
    pub severity: &'a str,
    pub pos: Position,
    #[serde(rename = "endPos")]
    pub end_pos: Option<Position>,
    pub data: String,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Events {
    new: usize,
    cached: usize,
    apply: usize,
    answer: usize,
    rejected_answer: usize,
    no_instances: usize,
}

impl Events {
    fn record(&mut self, data: &str) -> Result<()> {
        let cache = CacheTrace::parse(data);
        if cache.unrecognized_events != 0 {
            return Err("unrecognized cache trace event in Lean JSON diagnostics".into());
        }
        self.new += cache.new_queries;
        self.cached += cache.cached_queries;
        for line in data.lines().map(str::trim_start) {
            if line.starts_with("[Meta.synthInstance.apply] ") {
                self.apply += 1;
            } else if let Some(answer) = line.strip_prefix("[Meta.synthInstance.answer] ") {
                if answer.starts_with("❌️ ") {
                    self.rejected_answer += 1;
                } else {
                    self.answer += 1;
                }
            } else if line.starts_with("[Meta.synthInstance] ✅️ no instances for ") {
                self.no_instances += 1;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Observations {
    body: Events,
    outside_body: Events,
}

fn observations(stdout: &str, body_line: usize) -> Result<(Observations, bool)> {
    let mut observations = Observations::default();
    let mut has_errors = false;
    for line in stdout.lines() {
        let message: Message<'_> = serde_json::from_str(line)?;
        has_errors |= message.severity == "error";
        if message.kind == "trace" {
            // Lean attaches all nested trace nodes to the outer message's source reference.
            let region = if message.pos.line == body_line {
                &mut observations.body
            } else {
                &mut observations.outside_body
            };
            region.record(&message.data)?;
        }
    }
    Ok((observations, has_errors))
}

#[derive(Serialize)]
struct Run {
    execution: Execution,
    observations: Option<Observations>,
}

fn run(lean: &Path, source: &str, body_line: usize, flags: &[&'static str]) -> Result<Run> {
    let execution = execute_lean_with_args(
        lean,
        source.as_bytes(),
        TIMEOUT,
        &mut NopState::<BytesInput>::new(),
        flags,
    )?;
    let observations = match execution.outcome {
        Outcome::ExitZero | Outcome::DiagnosticRejection => {
            let (observations, has_errors) = observations(&execution.stdout, body_line)?;
            if has_errors != (execution.outcome == Outcome::DiagnosticRejection) {
                return Err("Lean exit status and JSON diagnostics disagree".into());
            }
            Some(observations)
        }
        _ => None,
    };
    Ok(Run {
        execution,
        observations,
    })
}

fn repeatable(pair: &[Run; 2]) -> bool {
    pair[0].observations.is_some()
        && pair[0].observations == pair[1].observations
        && pair[0].execution.outcome == pair[1].execution.outcome
}

/// Observe the embedded catalog in two modes without changing live corpus feedback.
pub fn observe_elaborator(lean: &Path, output: &Path) -> Result<Value> {
    let lean = lean.canonicalize()?;
    let plan: Plan = serde_json::from_slice(DEFAULT_PLAN)?;
    plan.validate()?;
    if plan.suffix != "\n"
        || !plan
            .prefix
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .trim()
            .is_empty()
        || plan
            .choices
            .iter()
            .any(|choice| choice.body.contains(['\n', '\r']))
    {
        return Err("elaborator observation needs one standalone body line".into());
    }
    let version = lean_version(&lean, &plan.lean_commit)?;
    let body_line = plan.prefix.split('\n').count();
    let mut cases = Vec::new();
    let mut summaries_repeatable = true;
    let mut exit_codes_match = true;
    for choice in &plan.choices {
        let source = plan.source(choice);
        let cache = [
            run(&lean, &source, body_line, CACHE_ONLY)?,
            run(&lean, &source, body_line, CACHE_ONLY)?,
        ];
        let search = [
            run(&lean, &source, body_line, INSTANCE_SEARCH)?,
            run(&lean, &source, body_line, INSTANCE_SEARCH)?,
        ];
        summaries_repeatable &= repeatable(&cache) && repeatable(&search);
        exit_codes_match &= cache[0].execution.exit_code == search[0].execution.exit_code;
        cases.push(json!({"choice": choice.id, "source": source, "runs": {"cache_only": cache, "instance_search": search}}));
    }
    let report = json!({
        "schema_version": 1, "lean_version": version, "lean_commit": plan.lean_commit,
        "plan_sha256": sha256(DEFAULT_PLAN), "body_line": body_line,
        "mode_flags": {"cache_only": CACHE_ONLY, "instance_search": INSTANCE_SEARCH},
        "target_evaluations": cases.len() * 4, "summaries_repeatable": summaries_repeatable,
        "exit_codes_match_across_modes": exit_codes_match,
        "checks_passed": summaries_repeatable && exit_codes_match,
        "cases": cases,
    });
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, &report)?;
    file.flush()?;
    file.persist_noclobber(output)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigns_nested_trace_events_to_the_outer_message_line() {
        let stdout = [
            json!({"kind":"trace", "severity":"information", "pos":{"line":5}, "data":"[Meta.synthInstance.cache] new: C"}),
            json!({"kind":"trace", "severity":"information", "pos":{"line":7}, "data":"[Meta.synthInstance] ❌️ C\n  [Meta.synthInstance.cache] new: C\n  [Meta.synthInstance.apply] ✅️ apply\n  [Meta.synthInstance.answer] ❌️ C"}),
            json!({"kind":"", "severity":"error", "pos":{"line":7}, "data":"[Meta.synthInstance.cache] cached: ignored"}),
        ].map(|row| row.to_string()).join("\n");
        let (observations, has_errors) = observations(&stdout, 7).unwrap();
        assert!(has_errors);
        assert_eq!(
            observations.outside_body,
            Events {
                new: 1,
                ..Events::default()
            }
        );
        assert_eq!(
            observations.body,
            Events {
                new: 1,
                apply: 1,
                rejected_answer: 1,
                ..Events::default()
            }
        );
    }
}
