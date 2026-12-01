//! Rebuild per-condition measurements from the archived prompts, replies and Lean runs.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde::Serialize;
use serde_json::{Value, json};

use super::{Attempt, Samples};
use crate::{
    Execution, Outcome, Result,
    artifacts::sha256,
    fixed_sites::{BodyRun, Observer, Site, observe_body, returned_instance},
};

/// Verify a checked collection and summarize it without running Lean or Ollama.
pub fn summarize(samples: &Path, checked: &Path) -> Result<Value> {
    let archive = Samples::read(samples)?;
    let lanes = archive.lanes()?;
    let review = fs::read(checked.join("review.json"))?;
    let attempts = archive.attempts(samples, &lanes, &review)?;
    let report: Value = serde_json::from_slice(&fs::read(checked.join("report.json"))?)?;
    let modern = report.get("sample_provenance_sha256").is_some();
    if report["plan_sha256"] != sha256(archive.plan.as_bytes())
        || report["review_sha256"] != sha256(&review)
        || report["sample_provenance"] != archive.provenance
        || (modern && report["sample_provenance_sha256"] != archive.provenance_sha256)
    {
        return Err("checked report does not match the sample archive and review".into());
    }
    let rows = report["attempts"]
        .as_array()
        .ok_or("missing checked attempts")?;
    if rows.len() != attempts.len() {
        return Err("checked report has the wrong number of attempts".into());
    }
    let mut indexed = BTreeMap::new();
    for row in rows {
        let key = (row["site"].as_str(), row["seed"].as_u64());
        if indexed.insert(key, row).is_some() {
            return Err("duplicate site/seed in checked report".into());
        }
    }

    let replay = archive
        .design
        .paired
        .then(|| returned_instance::replay_site(lanes[0].site))
        .transpose()?;
    let mut parsed = Vec::new().into_iter();
    let mut parser_seconds = None;
    if replay.is_some() {
        let bodies = attempts
            .iter()
            .filter_map(|attempt| attempt.body.as_deref())
            .collect::<Vec<_>>();
        if !bodies.is_empty() {
            let parser = fs::read(checked.join("parser.lean"))?;
            let input: Vec<String> =
                serde_json::from_slice(&fs::read(checked.join("parser-input.json"))?)?;
            let execution: Execution =
                serde_json::from_slice(&fs::read(checked.join("parser-execution.json"))?)?;
            if parser != returned_instance::PARSER.as_bytes()
                || input != bodies
                || execution.source_sha256 != sha256(&parser)
                || execution.source_bytes != parser.len()
                || execution.outcome != Outcome::ExitZero
            {
                return Err(
                    "saved term-parser input or execution does not match the checks".into(),
                );
            }
            let results: Vec<returned_instance::ParsedBody> =
                serde_json::from_str(&execution.stdout)?;
            if results.len() != bodies.len() {
                return Err("saved term parser returned the wrong number of rows".into());
            }
            parsed = results.into_iter();
            parser_seconds = Some(execution.elapsed_seconds);
        }
    }

    let mut overall = Counts::default();
    let mut by_site: BTreeMap<&str, Counts> = BTreeMap::new();
    let mut summary_rows = Vec::new();
    for attempt in &attempts {
        let site = attempt.lane.id;
        let seed = attempt.seed;
        let row = indexed
            .get(&(Some(site), Some(u64::from(seed))))
            .ok_or("missing checked attempt")?;
        if row["generation_seconds"].as_f64() != Some(attempt.reply.seconds)
            || (modern
                && (row["prompt_sha256"] != attempt.prompt_sha256
                    || row["reply_sha256"] != attempt.reply_sha256))
        {
            return Err(format!(
                "{site} seed {seed}: checked row is not bound to the archived request"
            )
            .into());
        }
        let syntax = if replay.is_some() && attempt.body.is_some() {
            Some(parsed.next().ok_or("missing saved parser output")?)
        } else {
            None
        };
        verify_row(
            checked,
            archive.pilot.observer,
            attempt,
            row,
            replay.as_ref().zip(syntax.as_ref()),
        )
        .map_err(|error| format!("{site} seed {seed}: {error}"))?;
        let measurement = Measurement::new(attempt, row, replay.is_some());
        overall.record(&measurement);
        by_site.entry(site).or_default().record(&measurement);
        summary_rows.push(measurement);
    }
    if modern
        && (report["requests"] != overall.requests
            || report["evaluated"] != overall.evaluated
            || report["skipped"] != overall.requests - overall.evaluated
            || report["missing_observations"] != overall.missing_observations
            || report["observations_complete"] != (overall.missing_observations == 0)
            || report["target_executions"] != overall.target_executions
            || report["parser_executions"] != usize::from(parser_seconds.is_some()))
    {
        return Err("checked report totals disagree with individual attempts".into());
    }
    Ok(json!({
        "sample_provenance":archive.provenance, "review_sha256":sha256(&review),
        "per_reply_prompt_bindings":archive.provenance.get("prompt_sha256").is_some(),
        "observations_complete":overall.missing_observations == 0,
        "overall":overall.summary(archive.design.paired), "parser_seconds":parser_seconds,
        "sites":by_site.into_iter().map(|(site, counts)| (site, counts.summary(archive.design.paired))).collect::<BTreeMap<_, _>>(),
        "attempts":summary_rows
    }))
}

fn verify_row(
    checked: &Path,
    observer: Observer,
    attempt: &Attempt<'_>,
    row: &Value,
    returned: Option<(&Site, &returned_instance::ParsedBody)>,
) -> Result<()> {
    let mut expected_skip = attempt.skip_reason.as_deref();
    let site = attempt.lane.site;
    if let Some((_, syntax)) = returned {
        if row["syntax"] != serde_json::to_value(syntax)? {
            return Err("archived parser result differs".into());
        }
        if attempt.lane.id == "protected"
            && let Err(reason) =
                syntax.protect(site, attempt.body.as_deref().ok_or("missing parsed body")?)
        {
            expected_skip = Some(reason);
        }
    }
    if let Some(reason) = expected_skip {
        if row["skip_reason"] != reason || row.get("result").is_some() {
            return Err("checked skip disposition differs".into());
        }
        return Ok(());
    }
    let body = attempt.body.as_deref().ok_or("missing evaluated body")?;
    if row.get("skip_reason").is_some()
        || row["body_sha256"] != sha256(body.as_bytes())
        || row["unchanged"] != (body == site.seed)
    {
        return Err("checked body does not match the reviewed reply".into());
    }
    let dir = checked.join(attempt.lane.id);
    let id = format!("model-{:02}", attempt.seed);
    let result = if let Some((replay, syntax)) = returned {
        let runs = [
            verified_body_run(&dir, site, &format!("{id}-tag-7"), body, observer)?,
            verified_body_run(&dir, replay, &format!("{id}-tag-11"), body, observer)?,
        ];
        serde_json::to_value(returned_instance::score_pair([site, replay], runs, syntax)?)?
    } else {
        serde_json::to_value(verified_body_run(&dir, site, &id, body, observer)?.result)?
    };
    if row["result"] != result {
        return Err("checked measurements differ from the saved Lean execution".into());
    }
    Ok(())
}

fn verified_body_run<'a>(
    dir: &Path,
    site: &Site,
    id: &str,
    body: &'a str,
    observer: Observer,
) -> Result<BodyRun<'a>> {
    let mut raw: Value = serde_json::from_slice(&fs::read(dir.join(format!("{id}.json")))?)?;
    let source = site.source(body);
    let execution: Execution = serde_json::from_value(raw["execution"].take())?;
    if raw["body"] != body
        || raw["source"] != source
        || execution.source_bytes != source.len()
        || execution.source_sha256 != sha256(source.as_bytes())
    {
        return Err(
            format!("{id}: saved source does not match the reviewed body and fixture").into(),
        );
    }
    let observed = observe_body(site, id, body, observer, source, execution);
    if raw["result"] != serde_json::to_value(&observed.result)? {
        return Err(
            format!("{id}: saved observation differs from the recorded Lean output").into(),
        );
    }
    Ok(observed)
}

#[derive(Serialize)]
struct Measurement<'a> {
    site: &'a str,
    #[serde(skip)]
    fixture: &'a str,
    seed: u32,
    prompt_sha256: &'a str,
    skip_reason: Option<&'a str>,
    body_sha256: Option<&'a str>,
    unchanged: Option<bool>,
    outcome: Option<&'a str>,
    tag_replay_outcome: Option<&'a str>,
    observations_complete: Option<bool>,
    seed_query: Option<bool>,
    returned_lookup_status: Option<&'a str>,
    returned_instance: Option<&'a str>,
    tag_replay_lookup_status: Option<&'a str>,
    tag_replay_returned_instance: Option<&'a str>,
    success: Option<bool>,
    generation_seconds: f64,
    prompt_tokens: Option<usize>,
    reply_tokens: Option<usize>,
    target_seconds: f64,
}

impl<'a> Measurement<'a> {
    fn new(attempt: &'a Attempt<'a>, row: &'a Value, paired: bool) -> Self {
        let site = attempt.lane.site;
        let result = &row["result"];
        let (primary, replay, attribution) = if paired {
            (
                &result["primary"]["result"],
                &result["tag_replay"]["result"],
                &result["primary"]["attribution"],
            )
        } else {
            (result, &Value::Null, &Value::Null)
        };
        let outcome = primary["outcome"].as_str();
        let observations_complete = outcome.map(|_| {
            if paired {
                result["observations_complete"] == true
            } else {
                !primary["observed"].is_null()
            }
        });
        Self {
            site: attempt.lane.id,
            fixture: &site.id,
            seed: attempt.seed,
            prompt_sha256: &attempt.prompt_sha256,
            skip_reason: row["skip_reason"].as_str(),
            body_sha256: row["body_sha256"].as_str(),
            unchanged: row["unchanged"].as_bool(),
            outcome,
            tag_replay_outcome: replay["outcome"].as_str(),
            observations_complete,
            seed_query: primary["observed"]["events"].as_array().map(|events| {
                events.iter().any(|event| {
                    event
                        .as_str()
                        .and_then(|event| event.split_once(": "))
                        .is_some_and(|(_, goal)| goal == site.goal)
                })
            }),
            returned_lookup_status: attribution["status"].as_str(),
            returned_instance: attribution["instance"].as_str(),
            tag_replay_lookup_status: result["tag_replay"]["attribution"]["status"].as_str(),
            tag_replay_returned_instance: result["tag_replay"]["attribution"]["instance"].as_str(),
            success: result["success"].as_bool(),
            generation_seconds: attempt.reply.seconds,
            prompt_tokens: attempt.reply.tokens("prompt eval count:"),
            reply_tokens: attempt.reply.tokens("eval count:"),
            target_seconds: primary["seconds"].as_f64().unwrap_or_default()
                + replay["seconds"].as_f64().unwrap_or_default(),
        }
    }
}

#[derive(Default)]
struct Counts<'a> {
    requests: usize,
    evaluated: usize,
    missing_observations: usize,
    accepted: usize,
    rejected: usize,
    unchanged: usize,
    accepted_changed: usize,
    accepted_changed_with_seed_query: usize,
    rejected_with_seed_query: usize,
    attribution_unknown: usize,
    successful: usize,
    target_executions: usize,
    generation_seconds: f64,
    target_seconds: f64,
    prompt_tokens: usize,
    reply_tokens: usize,
    requests_with_token_counts: usize,
    skip_reasons: BTreeMap<&'a str, usize>,
    returned_instances: BTreeMap<&'a str, usize>,
    bodies: BTreeSet<(&'a str, &'a str)>,
    accepted_changes: BTreeSet<(&'a str, &'a str)>,
    query_preserving_changes: BTreeSet<(&'a str, &'a str)>,
    successful_changes: BTreeSet<(&'a str, &'a str)>,
}

impl<'a> Counts<'a> {
    fn record(&mut self, row: &Measurement<'a>) {
        self.requests += 1;
        self.generation_seconds += row.generation_seconds;
        if let (Some(prompt), Some(reply)) = (row.prompt_tokens, row.reply_tokens) {
            self.prompt_tokens += prompt;
            self.reply_tokens += reply;
            self.requests_with_token_counts += 1;
        }
        if let Some(reason) = row.skip_reason {
            *self.skip_reasons.entry(reason).or_default() += 1;
            return;
        }
        let body = (row.fixture, row.body_sha256.unwrap());
        let accepted = row.outcome == Some("exit_zero");
        let changed = row.unchanged == Some(false);
        let rejected = row.outcome == Some("diagnostic_rejection");
        let seed_query = row.seed_query == Some(true);
        self.evaluated += 1;
        self.target_executions += 1 + usize::from(row.tag_replay_outcome.is_some());
        self.target_seconds += row.target_seconds;
        self.bodies.insert(body);
        self.accepted += usize::from(accepted);
        self.rejected += usize::from(rejected);
        self.unchanged += usize::from(!changed);
        self.missing_observations += usize::from(row.observations_complete == Some(false));
        self.rejected_with_seed_query += usize::from(rejected && seed_query);
        self.attribution_unknown += usize::from(
            row.returned_lookup_status == Some("unknown")
                || row.tag_replay_lookup_status == Some("unknown"),
        );
        if let Some(instance) = row.returned_instance {
            *self.returned_instances.entry(instance).or_default() += 1;
        }
        if accepted && changed {
            self.accepted_changed += 1;
            self.accepted_changes.insert(body);
            if seed_query {
                self.accepted_changed_with_seed_query += 1;
                self.query_preserving_changes.insert(body);
            }
        }
        if row.success == Some(true) {
            self.successful += 1;
            self.successful_changes.insert(body);
        }
    }

    fn summary(&self, paired: bool) -> Value {
        json!({
            "requests":self.requests, "evaluated":self.evaluated, "skipped":self.requests-self.evaluated,
            "skip_reasons":self.skip_reasons, "missing_observations":self.missing_observations,
            "accepted":self.accepted, "diagnostic_rejections":self.rejected,
            "distinct_evaluated":self.bodies.len(), "duplicate_evaluations":self.evaluated-self.bodies.len(),
            "unchanged":self.unchanged, "accepted_changed":self.accepted_changed,
            "distinct_accepted_changes":self.accepted_changes.len(),
            "accepted_changed_with_seed_query":self.accepted_changed_with_seed_query,
            "distinct_accepted_changes_with_seed_query":self.query_preserving_changes.len(),
            "rejected_with_seed_query":self.rejected_with_seed_query,
            "returned_instances":paired.then_some(&self.returned_instances),
            "attribution_unknown":paired.then_some(self.attribution_unknown),
            "successful":paired.then_some(self.successful),
            "distinct_successes":paired.then_some(self.successful_changes.len()),
            "target_executions":self.target_executions, "target_seconds":self.target_seconds,
            "generation_seconds":self.generation_seconds, "prompt_tokens":self.prompt_tokens,
            "reply_tokens":self.reply_tokens, "requests_with_token_counts":self.requests_with_token_counts
        })
    }
}
