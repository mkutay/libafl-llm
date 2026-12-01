//! Measure the search at the occurrence that supplies the specimen dictionary.

use std::{fs, path::Path};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    BodyRun, DEADLINE, Observer, Pilot, Row, SELECTION_PLAN, Site, evaluate_body, synthesis_result,
};
use crate::{
    Outcome, Result,
    artifacts::{sha256, write_json},
    campaign::lean_version,
    elaborator_observability::{Message, Position},
};

pub(super) const STUDY: &str = "returned-instance";
pub(super) const ARMS: [&str; 2] = ["free", "protected"];
pub(super) const PARSER: &str =
    include_str!("../../experiments/fixed-sites/returned-instance.lean");
const ALTERNATE: &str = "Alternate.preferredPick";
const ORIGINAL_PAIR: &str = "(3, 7)";
const REPLAY_PAIR: &str = "(3, 11)";

pub(super) fn prompt(site: &Site, instruction: &str, arm: &str) -> String {
    let boundary = if arm == "protected" {
        "Keep the final inferInstance as the returned expression. You may wrap it in open scoped … in or put an anonymous letI : … := … before it. Leave the lookup unchanged."
    } else {
        "You may replace the entire marked term."
    };
    site.prompt(&format!("{instruction} {boundary}"))
}

pub(super) fn replay_site(site: &Site) -> Result<Site> {
    let mut replay = site.clone();
    let line = site
        .hidden_instance_line
        .as_deref()
        .ok_or("missing scoped instance declaration")?;
    if site.prefix.matches(line).count() != 1 || line.matches("⟨7⟩").count() != 1 {
        return Err("cannot locate the fixture's alternate tag".into());
    }
    replay.prefix = site.prefix.replacen(line, &line.replace("⟨7⟩", "⟨11⟩"), 1);
    Ok(replay)
}

#[derive(Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Lookup {
    start: usize,
    stop: usize,
    within_boundary: bool,
}

#[derive(Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct ParsedBody {
    pub parsed: bool,
    returned: Option<Lookup>,
}

impl ParsedBody {
    /// Use only parser-certified offsets, and splice in the fixture's original token.
    pub(super) fn protect(
        &self,
        site: &Site,
        body: &str,
    ) -> std::result::Result<String, &'static str> {
        if !self.parsed {
            return Err("invalid_lean_term_syntax");
        }
        let lookup = self
            .returned
            .as_ref()
            .filter(|lookup| {
                lookup.within_boundary && body.get(lookup.start..lookup.stop) == Some(&site.seed)
            })
            .ok_or("outside_protected_boundary")?;
        Ok(format!(
            "{}{}{}",
            &body[..lookup.start],
            site.seed,
            &body[lookup.stop..]
        ))
    }

    fn span(&self, site: &Site, body: &str) -> Option<Span> {
        let lookup = self.returned.as_ref()?;
        if !self.parsed || lookup.start >= lookup.stop {
            return None;
        }
        Some(Span {
            start: body_position(site, body.get(..lookup.start)?),
            end: body_position(site, body.get(..lookup.stop)?),
        })
    }
}

fn body_position(site: &Site, before: &str) -> Position {
    // The parser gives UTF-8 byte offsets. Lean's JSON diagnostics use 1-based
    // lines and 0-based character columns. The source builder adds two spaces.
    let line = before.rsplit('\n').next().unwrap_or_default();
    let extra_lines = before.bytes().filter(|&byte| byte == b'\n').count();
    Position {
        line: site.prefix.lines().count() + 1 + extra_lines,
        column: Some(2 + line.chars().count()),
    }
}

pub(super) fn parse_bodies(lean: &Path, output: &Path, bodies: &[&str]) -> Result<Vec<ParsedBody>> {
    super::parse_terms(lean, output, PARSER, DEADLINE, bodies)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct Span {
    start: Position,
    end: Position,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Attribution {
    Matched { instance: String },
    NoTargetQuery,
    Unknown,
}

impl Attribution {
    fn instance(&self) -> Option<&str> {
        match self {
            Self::Matched { instance } => Some(instance),
            _ => None,
        }
    }
}

fn attribute(run: &BodyRun<'_>, site: &Site, span: Option<Span>) -> Result<Attribution> {
    let Some(observed) = &run.result.observed else {
        return Ok(Attribution::Unknown);
    };
    if observed
        .synthesis_results
        .as_ref()
        .is_some_and(Vec::is_empty)
    {
        return Ok(Attribution::NoTargetQuery);
    }
    let Some(span) = span else {
        return Ok(Attribution::Unknown);
    };
    let first_line = site.prefix.lines().count() + 1;
    let body_lines = first_line..first_line + run.body.lines().count();
    let mut matched = None;
    for line in run.execution.stdout.lines() {
        let msg: Message<'_> = serde_json::from_str(line)?;
        if msg.kind != "trace" || !body_lines.contains(&msg.pos.line) {
            continue;
        }
        let Some(instance) = synthesis_result(&msg.data, &site.goal)? else {
            continue;
        };
        let Some(end) = msg.end_pos else {
            return Ok(Attribution::Unknown);
        };
        if msg.pos.column.is_none() || end.column.is_none() || msg.pos >= end {
            return Ok(Attribution::Unknown);
        }
        let range = Span {
            start: msg.pos,
            end,
        };
        if range == span {
            if matched.replace(instance.to_owned()).is_some() {
                return Ok(Attribution::Unknown);
            }
        } else if range.start < span.end && span.start < range.end {
            return Ok(Attribution::Unknown);
        }
    }
    Ok(match matched {
        Some(instance) => Attribution::Matched { instance },
        None => Attribution::Unknown,
    })
}

#[derive(Serialize)]
struct TagEvaluation {
    result: Row,
    attribution: Attribution,
}

#[derive(Serialize)]
pub(super) struct PairEvaluation {
    primary: TagEvaluation,
    tag_replay: TagEvaluation,
    lookup_span: Option<Span>,
    pub observations_complete: bool,
    pub success: bool,
}

impl TagEvaluation {
    fn pair(&self) -> Option<&str> {
        self.result.observed.as_ref()?.pair.as_deref()
    }
}

pub(super) fn check_pair(
    lean: &Path,
    output: &Path,
    sites: [&Site; 2],
    attempt: &str,
    body: &str,
    parsed: &ParsedBody,
) -> Result<PairEvaluation> {
    let [site, replay] = sites;
    let run = |fixture, tag| {
        let id = format!("{attempt}-tag-{tag}");
        let run = evaluate_body(lean, fixture, &id, body, Observer::Selection)?;
        write_json(&output.join(format!("{id}.json")), &run)?;
        Ok::<_, Box<dyn std::error::Error>>(run)
    };
    score_pair(sites, [run(site, 7)?, run(replay, 11)?], parsed)
}

pub(super) fn score_pair(
    [site, replay]: [&Site; 2],
    [primary, tag_replay]: [BodyRun<'_>; 2],
    parsed: &ParsedBody,
) -> Result<PairEvaluation> {
    let body = primary.body;
    let lookup_span = parsed.span(site, body);
    let tag = |run: BodyRun<'_>, fixture| {
        let attribution = attribute(&run, fixture, lookup_span)?;
        Ok::<_, Box<dyn std::error::Error>>(TagEvaluation {
            result: run.result,
            attribution,
        })
    };
    let primary = tag(primary, site)?;
    let tag_replay = tag(tag_replay, replay)?;
    let observations_complete =
        primary.result.observed.is_some() && tag_replay.result.observed.is_some();
    let success = body != site.seed
        && primary.result.outcome == Outcome::ExitZero
        && tag_replay.result.outcome == Outcome::ExitZero
        && primary.attribution.instance() == Some(ALTERNATE)
        && tag_replay.attribution.instance() == Some(ALTERNATE)
        && primary.pair() == Some(ORIGINAL_PAIR)
        && tag_replay.pair() == Some(REPLAY_PAIR);
    Ok(PairEvaluation {
        primary,
        tag_replay,
        lookup_span,
        observations_complete,
        success,
    })
}

pub(super) fn calibrate(lean: &Path, output: &Path) -> Result<()> {
    // Expected outer lookup results are listed in trace order, including discarded queries.
    let controls: &[Control] = &[
        Control {
            id: "seed",
            body: "inferInstance",
            protected: true,
            returned: Some("defaultPick"),
            queries: &["defaultPick"],
            pairs: ["(3, 3)", "(3, 3)"],
        },
        Control {
            id: "scoped",
            body: "open scoped Alternate in inferInstance",
            protected: true,
            returned: Some(ALTERNATE),
            queries: &[ALTERNATE],
            pairs: [ORIGINAL_PAIR, REPLAY_PAIR],
        },
        Control {
            id: "local",
            body: "letI : Pick Nat := Alternate.preferredPick; inferInstance",
            protected: true,
            returned: Some("this"),
            queries: &["this"],
            pairs: [ORIGINAL_PAIR, REPLAY_PAIR],
        },
        Control {
            id: "direct",
            body: ALTERNATE,
            protected: false,
            returned: None,
            queries: &[],
            pairs: [ORIGINAL_PAIR, REPLAY_PAIR],
        },
        Control {
            id: "discard_and_copy",
            body: "let _ : Nat := (open scoped Alternate in (inferInstance : Pick Nat).tag); ⟨7⟩",
            protected: false,
            returned: None,
            queries: &[ALTERNATE],
            pairs: [ORIGINAL_PAIR, ORIGINAL_PAIR],
        },
        Control {
            id: "two_lookups_same_line",
            body: "let β : Nat := (inferInstance : Pick Nat).tag; open scoped Alternate in inferInstance",
            protected: false,
            returned: Some(ALTERNATE),
            queries: &["defaultPick", ALTERNATE],
            pairs: [ORIGINAL_PAIR, REPLAY_PAIR],
        },
        Control {
            id: "two_lookups_discard_alternate",
            body: "let β : Nat := (open scoped Alternate in (inferInstance : Pick Nat).tag); inferInstance",
            protected: false,
            returned: Some("defaultPick"),
            queries: &[ALTERNATE, "defaultPick"],
            pairs: ["(3, 3)", "(3, 3)"],
        },
        Control {
            id: "multiline_scope",
            body: "open scoped Alternate in\n  /- 🧪 -/ inferInstance",
            protected: true,
            returned: Some(ALTERNATE),
            queries: &[ALTERNATE],
            pairs: [ORIGINAL_PAIR, REPLAY_PAIR],
        },
    ];
    let pilot: Pilot = serde_json::from_str(SELECTION_PLAN)?;
    let site = &pilot.sites[0];
    let replay = replay_site(site)?;
    let lean = lean.canonicalize()?;
    let version = lean_version(&lean, &pilot.lean_commit)?;
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    fs::write(output.join("pilot.json"), SELECTION_PLAN)?;
    for arm in ARMS {
        let dir = output.join(arm);
        fs::create_dir(&dir)?;
        fs::write(
            dir.join("prompt.txt"),
            prompt(site, &pilot.instruction, arm),
        )?;
    }
    let control_dir = output.join("controls");
    fs::create_dir(&control_dir)?;
    let bodies = controls.iter().map(|case| case.body).collect::<Vec<_>>();
    let parsed = parse_bodies(&lean, output, &bodies)?;
    let mut checks = Vec::new();
    let mut passed = true;
    let mut complete = true;
    for (case, parsed) in controls.iter().zip(parsed) {
        let protected = parsed.protect(site, case.body);
        for repeat in 1..=2 {
            let attempt = format!("{}-{repeat}", case.id);
            let pair = check_pair(
                &lean,
                &control_dir,
                [site, &replay],
                &attempt,
                protected.as_deref().unwrap_or(case.body),
                &parsed,
            )?;
            let matched = parsed.parsed
                && protected.is_ok() == case.protected
                && matches_control(&pair.primary, case, case.pairs[0])
                && matches_control(&pair.tag_replay, case, case.pairs[1])
                && pair.success == (case.returned == Some(ALTERNATE));
            complete &= pair.observations_complete;
            passed &= matched;
            checks.push(json!({
                "expected":case, "attempt":attempt, "parsed":parsed,
                "result":pair, "matched":matched
            }));
        }
    }
    write_json(
        &output.join("report.json"),
        &json!({
            "study":STUDY, "calibration_passed":passed, "observations_complete":complete,
            "lean_version":version, "flags":Observer::Selection.flags(), "deadline_ms":DEADLINE.as_millis(),
            "plan_sha256":sha256(SELECTION_PLAN.as_bytes()), "parser_sha256":sha256(PARSER.as_bytes()),
            "runner_sha256":sha256(&fs::read(std::env::current_exe()?)?),
            "cargo_lock_sha256":sha256(include_bytes!("../../Cargo.lock")),
            "target_executions":checks.len() * 2, "parser_executions":1, "calibration":checks
        }),
    )?;
    if !passed {
        return Err("returned-instance controls failed; inspect the saved report.json".into());
    }
    println!(
        "{} calibration evaluations and one term-parser execution",
        checks.len() * 2
    );
    Ok(())
}

#[derive(Serialize)]
struct Control {
    id: &'static str,
    body: &'static str,
    protected: bool,
    returned: Option<&'static str>,
    queries: &'static [&'static str],
    pairs: [&'static str; 2],
}

fn matches_control(tag: &TagEvaluation, case: &Control, expected_pair: &str) -> bool {
    tag.result.outcome == Outcome::ExitZero
        && tag.pair() == Some(expected_pair)
        && tag.attribution.instance() == case.returned
        && tag.result.observed.as_ref().is_some_and(|observed| {
            observed
                .synthesis_results
                .as_ref()
                .is_some_and(|queries| queries == case.queries)
        })
}
