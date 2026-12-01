use libafl::{inputs::BytesInput, state::NopState};
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::{CHECK, DEADLINE, FLAGS, Site, WITNESS, is_nat_pair};
use crate::{
    Execution, Outcome, Result,
    artifacts::sha256,
    elaborator_observability::{Message, Position},
    execute_lean_with_args,
};

struct Rendered {
    source: String,
    start: Position,
    end: Position,
    check_line: usize,
    witness_line: usize,
}

fn position(prefix: &str) -> Position {
    let column = prefix.rsplit('\n').next().unwrap_or("").chars().count();
    Position {
        line: 1 + prefix.bytes().filter(|&b| b == b'\n').count(),
        column: Some(column),
    }
}

impl Rendered {
    fn new(site: &Site, argument: &str) -> Self {
        let start = position(&site.before[..site.before.len() - 1]);
        let indent = " ".repeat(position(&site.before).column.unwrap());
        let argument = argument.replace('\n', &format!("\n{indent}"));
        let mut source = format!("{}{argument}", site.before);
        let end_byte = source.len() + 1;
        source.push_str(&site.after);
        let end = position(&source[..end_byte]);
        source.push_str(CHECK);
        let check_line = position(&source).line;
        source.push_str(site.check.trim_end());
        source.push_str(&format!("\n\n{WITNESS}\n"));
        let witness_line = source.lines().count();
        Self {
            source,
            start,
            end,
            check_line,
            witness_line,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Search {
    start: Position,
    end: Position,
    goal: String,
    result: Option<String>,
    whole: bool,
    target: bool,
}

#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
pub(super) struct Observation {
    pub pair: Option<String>,
    searches: Vec<Search>,
}

impl Observation {
    pub fn whole_match(&self) -> bool {
        let mut matches = self.searches.iter().filter(|s| s.whole && s.target);
        matches.next().is_some_and(|s| s.result.is_some()) && matches.next().is_none()
    }
    pub fn local_match(&self) -> bool {
        self.searches.iter().any(|s| s.target && s.result.is_some())
    }
    pub fn reached(&self) -> bool {
        self.searches.iter().any(|s| s.target)
    }

    pub fn seed_types(&self, seed: &str) -> Option<(String, String)> {
        let mut roots = self
            .searches
            .iter()
            .filter(|s| s.whole && s.result.is_some());
        let (from, to) = roots
            .next()?
            .goal
            .strip_prefix("CoeT ")?
            .split_once(&format!(" {seed} "))?;
        (roots.next().is_none() && !from.is_empty() && !to.is_empty())
            .then(|| (from.into(), to.into()))
    }
}

// A trace message is attached to its outer syntax node. Only an immediate result
// belongs to that root. Nested instance results are different elaboration events.
fn search_root(data: &str) -> Result<Option<(String, Option<String>)>> {
    let mut lines = data.lines();
    let Some((status, first)) = lines
        .next()
        .and_then(|l| l.strip_prefix("[Meta.synthInstance] "))
        .and_then(|l| l.split_once(' '))
    else {
        return Ok(None);
    };
    if first != "PilotTraceWitness" && !first.starts_with("CoeT ") {
        return Ok(None);
    }
    let mut goal = first.to_owned();
    let mut result = None;
    let mut heading = true;
    for line in lines {
        if line.trim_start().starts_with("[Meta.") {
            heading = false;
        }
        if heading && !line.trim().is_empty() {
            goal.push(' ');
            goal.push_str(line.trim());
        }
        if let Some(value) = line.strip_prefix("  [Meta.synthInstance] result ") {
            if result.is_some() {
                return Err("ambiguous root synthesis result".into());
            }
            result = Some(value.to_owned());
        }
    }
    let result = result.filter(|s| s.trim_end_matches(" (cached)") != "<not-available>");
    if !(status.starts_with('✅') && result.is_some()
        || status.starts_with('❌') && result.is_none())
    {
        return Err(format!("inconsistent root synthesis trace for {goal}").into());
    }
    Ok(Some((goal, result)))
}

// Lean batches top-level traces that have the same source reference into one message.
fn trace_blocks(data: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    data.match_indices("\n[")
        .map(|(index, _)| index + 1)
        .chain(std::iter::once(data.len()))
        .map(move |end| {
            let block = &data[start..end];
            start = end;
            block
        })
}

fn observe(rendered: &Rendered, site: &Site, execution: &Execution) -> Result<Observation> {
    if !matches!(
        execution.outcome,
        Outcome::ExitZero | Outcome::DiagnosticRejection
    ) || execution.observations.panic_output
    {
        return Err("incomplete Lean execution".into());
    }
    let accepted = execution.outcome == Outcome::ExitZero;
    let mut witness = 0;
    let mut has_error = false;
    let mut obs = Observation::default();
    let prefix = format!("CoeT {} ", site.spec.source_type);
    let suffix = format!(" {}", site.spec.parameter_type);
    for line in execution.stdout.lines() {
        let msg: Message<'_> = serde_json::from_str(line)?;
        has_error |= msg.severity == "error";
        if msg.kind != "trace" {
            if accepted && msg.pos.line == rendered.check_line && msg.severity == "information" {
                if obs.pair.is_some() || !is_nat_pair(&msg.data) {
                    return Err("ambiguous check output".into());
                }
                obs.pair = Some(msg.data);
            }
            continue;
        }
        let in_lines = (rendered.start.line..=rendered.end.line).contains(&msg.pos.line);
        if !in_lines && msg.pos.line != rendered.witness_line {
            continue;
        }
        for block in trace_blocks(&msg.data) {
            let Some((goal, result)) = search_root(block)? else {
                continue;
            };
            if msg.pos.line == rendered.witness_line {
                witness += usize::from(goal == "PilotTraceWitness" && result.is_some());
                continue;
            }
            let end = msg.end_pos.ok_or("missing trace end position")?;
            if msg.pos.column.is_none() || end.column.is_none() {
                return Err("missing trace column".into());
            }
            if msg.pos < rendered.start || end > rendered.end || !goal.starts_with("CoeT ") {
                continue;
            }
            let target = goal
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(&suffix))
                .is_some_and(|middle| !middle.is_empty());
            obs.searches.push(Search {
                start: msg.pos,
                end,
                goal,
                result,
                whole: msg.pos == rendered.start && end == rendered.end,
                target,
            });
        }
    }
    if witness != 1 || has_error == accepted || (accepted && obs.pair.is_none()) {
        return Err(format!(
            "incomplete observation (witnesses {witness}, error {has_error}, output {:?})",
            obs.pair
        )
        .into());
    }
    Ok(obs)
}

#[derive(Deserialize, Serialize)]
pub(super) struct Evaluation {
    argument: String,
    source: String,
    pub execution: Execution,
    pub observed: Option<Observation>,
    pub observation_error: Option<String>,
}

impl Evaluation {
    pub fn verify(&self, site: &Site, argument: &str) -> Result<()> {
        let rendered = Rendered::new(site, argument);
        let observed = observe(&rendered, site, &self.execution).map_err(|e| e.to_string());
        if self.argument != argument
            || self.source != rendered.source
            || self.execution.source_sha256 != sha256(self.source.as_bytes())
            || self.execution.source_bytes != self.source.len()
            || self.execution.timeout_ms != DEADLINE.as_millis()
            || self.observed.as_ref() != observed.as_ref().ok()
            || self.observation_error.as_ref() != observed.as_ref().err()
        {
            return Err(
                "archived source, execution or coercion observation disagrees with replay".into(),
            );
        }
        Ok(())
    }
}

pub(super) fn evaluate(lean: &Path, site: &Site, argument: &str) -> Result<Evaluation> {
    let rendered = Rendered::new(site, argument);
    let execution = execute_lean_with_args(
        lean,
        rendered.source.as_bytes(),
        DEADLINE,
        &mut NopState::<BytesInput>::new(),
        FLAGS,
    )?;
    let observed = observe(&rendered, site, &execution).map_err(|e| e.to_string());
    let (observed, observation_error) = match observed {
        Ok(obs) => (Some(obs), None),
        Err(e) => (None, Some(e)),
    };
    Ok(Evaluation {
        argument: argument.to_owned(),
        source: rendered.source,
        execution,
        observed,
        observation_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_batched_searches_and_recognises_unavailable_results() {
        let data = "[Meta.synthInstance] ✅️ HAdd Nat Nat Nat\n  [Meta.synthInstance] result instHAdd\n[Meta.synthInstance] ❌️ CoeT S x T\n  [Meta.synthInstance] result <not-available>\n[Meta.synthInstance] ✅️ CoeT S y T\n  [Meta.synthInstance] result conversion";
        let results: Vec<_> = trace_blocks(data)
            .filter_map(|block| search_root(block).unwrap())
            .collect();
        assert_eq!(
            results,
            vec![
                ("CoeT S x T".to_owned(), None),
                ("CoeT S y T".to_owned(), Some("conversion".to_owned()))
            ]
        );
    }

    #[test]
    fn nested_results_and_unicode_positions_belong_to_their_source_nodes() {
        assert_eq!(position("λ項\n  éα").column, Some(4));
        assert_eq!(position("λ項\n  éα").line, 2);
        let data = "[Meta.synthInstance] ✅️ CoeT S x T\n    [Meta.synthInstance] result nested\n  [Meta.synthInstance] result outer";
        assert_eq!(
            search_root(data).unwrap(),
            Some(("CoeT S x T".into(), Some("outer".into())))
        );
        let pos = |n| Position {
            line: 1,
            column: Some(n),
        };
        let mut obs = Observation {
            pair: None,
            searches: vec![Search {
                start: pos(3),
                end: pos(5),
                goal: "CoeT S x T".into(),
                result: Some("outer".into()),
                target: true,
                whole: false,
            }],
        };
        assert!(obs.local_match() && !obs.whole_match());
        obs.searches[0].whole = true;
        assert!(obs.whole_match());
        assert_eq!(obs.seed_types("x"), Some(("S".into(), "T".into())));
    }
}
