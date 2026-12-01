use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    ARMS, Arm, Plan, Request, Site, evaluate, load_plan, new_dir,
    observation::Evaluation,
    ollama::{self, Reply},
    read_json,
};
use crate::{
    Execution, Outcome, Result,
    artifacts::{sha256, write_json},
    campaign::lean_version,
    fixed_sites::parse_terms,
};

const PARSER: &str = include_str!("../../../experiments/coercions/argument-parser.lean");
// The original standalone-only batch parser is embedded in pre-follow-up archives.
const STANDALONE_PARSER_SHA256: &str =
    "5ed5eb4c44e65aaabb7cf1aed9492a5489eb7c71bc876a470360bbfa8a36ae3b";
const PARSER_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum SyntaxMode {
    #[default]
    Standalone,
    RetainedAscription,
}

#[derive(Deserialize)]
struct SampleIndex {
    plan_sha256: String,
    provenance_sha256: String,
    reply_sha256: BTreeMap<String, String>,
}

struct Attempt<'a> {
    request: &'a Request,
    reply: Reply,
    digest: String,
    body: Option<String>,
}

fn read_samples<'a>(
    run: &Path,
    plan: &'a Plan,
    plan_digest: &str,
) -> Result<(Vec<Attempt<'a>>, String)> {
    let dir = run.join("samples");
    let bytes = fs::read(dir.join("index.json"))?;
    let index: SampleIndex = serde_json::from_slice(&bytes)?;
    let provenance = fs::read(dir.join("provenance.json"))?;
    let model: Value = serde_json::from_slice(&provenance)?;
    if index.plan_sha256 != plan_digest
        || model["plan_sha256"] != plan_digest
        || index.provenance_sha256 != sha256(&provenance)
        || index.reply_sha256.len() != plan.requests.len()
        || model["base_modelfile_sha256"] != sha256(&fs::read(dir.join("base.Modelfile"))?)
        || model["local_manifest_sha256"]
            .as_str()
            .is_some_and(|expected| {
                fs::read(dir.join("base-manifest.json"))
                    .map(|b| sha256(&b))
                    .ok()
                    .as_deref()
                    != Some(expected)
            })
    {
        return Err("sample index or model provenance differs from the study plan".into());
    }
    let mut attempts = Vec::new();
    for request in &plan.requests {
        let key = request.key();
        let bytes = fs::read(dir.join(format!("{key}.json")))?;
        let reply: Reply = serde_json::from_slice(&bytes)?;
        let digest = sha256(&bytes);
        let expected = sha256(plan.sites[&request.site].prompts[&request.arm].as_bytes());
        if index.reply_sha256.get(&key) != Some(&digest)
            || reply.site != key
            || reply.seed != request.seed
            || reply.order_in_seed != Some(request.order_in_seed)
            || reply.prompt_sha256.as_ref() != Some(&expected)
        {
            return Err(format!("raw reply or prompt mismatch at {key}").into());
        }
        let body = (reply.exit == Some(0))
            .then(|| ollama::term(&reply.stdout))
            .flatten();
        attempts.push(Attempt {
            request,
            reply,
            digest,
            body,
        });
    }
    Ok((attempts, sha256(&bytes)))
}

impl Attempt<'_> {
    fn skip(
        &self,
        parsed: &mut impl Iterator<Item = String>,
        syntax: SyntaxMode,
    ) -> Result<Option<String>> {
        if self.reply.exit != Some(0) {
            return Ok(Some("request_failure".into()));
        }
        if self.body.is_none() {
            return Ok(Some("invalid_response_format".into()));
        }
        match parsed.next().as_deref() {
            Some("term") => Ok(None),
            Some("retained_ascription") if syntax == SyntaxMode::RetainedAscription => Ok(None),
            Some("retained_ascription") => Ok(Some("invalid_term_syntax".into())),
            Some(reason @ ("invalid_term_syntax" | "excluded_syntax")) => Ok(Some(reason.into())),
            _ => Err("missing or unknown parser disposition".into()),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Checked {
    reply_sha256: String,
    skip: Option<String>,
    body: Option<String>,
    primary: Option<Evaluation>,
    confirmation: Option<Evaluation>,
}

fn candidate(site: &Site, body: &str, primary: &Evaluation) -> bool {
    primary.execution.outcome == Outcome::ExitZero
        && body.trim() != site.seed
        && primary.observed.as_ref().is_some_and(|obs| {
            obs.whole_match() && obs.pair.as_ref().is_some_and(|p| p != &site.spec.seed_pair)
        })
}

fn confirmed(primary: &Evaluation, replay: &Evaluation) -> bool {
    replay.execution.outcome == Outcome::ExitZero
        && replay.observed.as_ref().is_some_and(|obs| {
            obs.whole_match()
                && obs.pair.is_some()
                && primary
                    .observed
                    .as_ref()
                    .is_some_and(|p| p.pair == obs.pair)
        })
}

#[derive(Deserialize, Serialize)]
struct CheckIndex {
    #[serde(default)]
    syntax: SyntaxMode,
    #[serde(default)]
    checker_sha256: Option<String>,
    plan_sha256: String,
    samples_sha256: String,
    parser_execution_sha256: Option<String>,
    records: BTreeMap<String, String>,
}

fn parser_bodies<'a>(attempts: &'a [Attempt<'_>]) -> Vec<&'a str> {
    attempts.iter().filter_map(|a| a.body.as_deref()).collect()
}

pub fn check(lean: &Path, run: &Path, output: &Path, syntax: &str) -> Result<()> {
    let syntax = match syntax {
        "standalone" => SyntaxMode::Standalone,
        "retained-ascription" => SyntaxMode::RetainedAscription,
        _ => return Err("expected syntax standalone or retained-ascription".into()),
    };
    let (plan, plan_sha256) = load_plan(run)?;
    let lean = lean.canonicalize()?;
    if lean_version(&lean, &plan.lean_commit)? != plan.lean_version {
        return Err("Lean version differs from calibration".into());
    }
    let (attempts, samples_sha256) = read_samples(run, &plan, &plan_sha256)?;
    new_dir(output)?;
    let dir = output.join("records");
    fs::create_dir(&dir)?;
    let bodies = parser_bodies(&attempts);
    let mut parsed =
        parse_terms::<String>(&lean, output, PARSER, PARSER_LIMIT, &bodies)?.into_iter();
    let parser_execution_sha256 = if bodies.is_empty() {
        None
    } else {
        Some(sha256(&fs::read(output.join("parser-execution.json"))?))
    };
    let mut records = BTreeMap::new();
    for attempt in attempts {
        let site = &plan.sites[&attempt.request.site];
        let key = attempt.request.key();
        let skip = attempt.skip(&mut parsed, syntax)?;
        let mut primary = None;
        let mut confirmation = None;
        if let Some(body) = attempt.body.as_deref().filter(|_| skip.is_none()) {
            let run = evaluate(&lean, site, body)?;
            if candidate(site, body, &run) {
                confirmation = Some(evaluate(&lean, site, &site.ascribe(body))?);
            }
            primary = Some(run);
        }
        let path = dir.join(format!("{key}.json"));
        write_json(
            &path,
            &Checked {
                reply_sha256: attempt.digest,
                skip,
                body: attempt.body,
                primary,
                confirmation,
            },
        )?;
        records.insert(key, sha256(&fs::read(path)?));
    }
    write_json(
        &output.join("index.json"),
        &CheckIndex {
            syntax,
            checker_sha256: Some(sha256(&fs::read(std::env::current_exe()?)?)),
            plan_sha256,
            samples_sha256,
            parser_execution_sha256,
            records,
        },
    )?;
    let report = summarize(run, output)?;
    write_json(&output.join("report.json"), &report)?;
    println!(
        "{} requests checked. {} confirmed changes. {} missing observations.",
        report["total"]["requests"], report["total"]["successes"], report["total"]["missing"]
    );
    if report["total"]["missing"] != 0 {
        return Err("incomplete observations were saved in report.json".into());
    }
    Ok(())
}

fn saved_parser(
    output: &Path,
    bodies: &[&str],
    digest: Option<&str>,
    syntax: SyntaxMode,
) -> Result<Vec<String>> {
    if bodies.is_empty() && digest.is_none() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(output.join("parser-execution.json"))?;
    let execution: Execution = serde_json::from_slice(&bytes)?;
    let input: Vec<String> = read_json(&output.join("parser-input.json"))?;
    let script = fs::read(output.join("parser.lean"))?;
    let script_sha256 = sha256(&script);
    let supported = script == PARSER.as_bytes()
        || (syntax == SyntaxMode::Standalone && script_sha256 == STANDALONE_PARSER_SHA256);
    if digest != Some(sha256(&bytes).as_str())
        || !supported
        || execution.source_sha256 != script_sha256
        || execution.timeout_ms != PARSER_LIMIT.as_millis()
        || execution.outcome != Outcome::ExitZero
        || input != bodies
    {
        return Err("stored parser, input, or execution differs from the sampled terms".into());
    }
    let parsed: Vec<String> = serde_json::from_str(&execution.stdout)?;
    if parsed.len() != bodies.len() {
        return Err("wrong parser output length".into());
    }
    Ok(parsed)
}

#[derive(Default, Serialize)]
struct Counts {
    requests: usize,
    skips: BTreeMap<String, usize>,
    primary_executions: usize,
    accepted: usize,
    rejected: usize,
    unchanged: usize,
    accepted_changed_body: usize,
    changed_output: usize,
    local_target: usize,
    rejected_reached_target: usize,
    whole_target: usize,
    primary_candidates: usize,
    confirmations: usize,
    successes: usize,
    missing: usize,
    duplicate_terms: usize,
    distinct_successful_terms: usize,
    successful_files: usize,
    distinct_changed_pairs: usize,
    model_seconds: f64,
    prompt_tokens: usize,
    output_tokens: usize,
    complete_token_records: usize,
    lean_seconds: f64,
    #[serde(skip)]
    terms: BTreeSet<(String, String)>,
    #[serde(skip)]
    successful_terms: BTreeSet<(String, String)>,
    #[serde(skip)]
    files: BTreeSet<String>,
    #[serde(skip)]
    pairs: BTreeSet<(String, String)>,
}

impl Counts {
    fn add(
        &mut self,
        site: &Site,
        attempt: &Attempt<'_>,
        row: &Checked,
        success: bool,
        missing: bool,
    ) {
        self.requests += 1;
        self.model_seconds += attempt.reply.seconds;
        let prompt = attempt.reply.tokens("prompt eval count:");
        let output = attempt.reply.tokens("eval count:");
        self.complete_token_records += usize::from(prompt.is_some() && output.is_some());
        self.prompt_tokens += prompt.unwrap_or_default();
        self.output_tokens += output.unwrap_or_default();
        self.missing += usize::from(missing);
        if let Some(reason) = &row.skip {
            *self.skips.entry(reason.clone()).or_default() += 1;
            return;
        }
        let (Some(primary), Some(body)) = (&row.primary, &row.body) else {
            return;
        };
        self.primary_executions += 1;
        self.lean_seconds += primary.execution.elapsed_seconds;
        let id = &site.spec.id;
        let term = (id.clone(), body.trim().to_owned());
        self.duplicate_terms += usize::from(!self.terms.insert(term.clone()));
        let unchanged = body.trim() == site.seed;
        self.unchanged += usize::from(unchanged);
        let accepted = primary.execution.outcome == Outcome::ExitZero;
        let rejected = primary.execution.outcome == Outcome::DiagnosticRejection;
        self.accepted += usize::from(accepted);
        self.rejected += usize::from(rejected);
        self.accepted_changed_body += usize::from(accepted && !unchanged);
        if let Some(obs) = &primary.observed {
            self.changed_output +=
                usize::from(obs.pair.as_ref().is_some_and(|p| p != &site.spec.seed_pair));
            self.local_target += usize::from(obs.local_match());
            self.whole_target += usize::from(obs.whole_match());
            self.rejected_reached_target += usize::from(rejected && obs.reached());
        }
        self.primary_candidates += usize::from(candidate(site, body, primary));
        if let Some(replay) = &row.confirmation {
            self.confirmations += 1;
            self.lean_seconds += replay.execution.elapsed_seconds;
        }
        if success {
            self.successes += 1;
            self.successful_terms.insert(term);
            self.files.insert(id.clone());
            self.pairs.insert((
                id.clone(),
                primary.observed.as_ref().unwrap().pair.clone().unwrap(),
            ));
            self.distinct_successful_terms = self.successful_terms.len();
            self.successful_files = self.files.len();
            self.distinct_changed_pairs = self.pairs.len();
        }
    }
}

#[derive(Default, Serialize)]
struct Paired {
    both: usize,
    left_only: usize,
    right_only: usize,
    neither: usize,
    missing: usize,
}

pub fn summarize(run: &Path, output: &Path) -> Result<Value> {
    let (plan, plan_digest) = load_plan(run)?;
    super::verify_calibration(run, &plan)?;
    let (attempts, samples_digest) = read_samples(run, &plan, &plan_digest)?;
    let index: CheckIndex = read_json(&output.join("index.json"))?;
    if index.plan_sha256 != plan_digest
        || index.samples_sha256 != samples_digest
        || index.records.len() != attempts.len()
    {
        return Err("checked index does not match the full sample".into());
    }
    let mut parsed = saved_parser(
        output,
        &parser_bodies(&attempts),
        index.parser_execution_sha256.as_deref(),
        index.syntax,
    )?
    .into_iter();
    let mut total = Counts::default();
    let mut by_arm: BTreeMap<Arm, Counts> = BTreeMap::new();
    let mut by_site: BTreeMap<String, BTreeMap<Arm, Counts>> = BTreeMap::new();
    let mut outcomes: BTreeMap<(&str, u32), BTreeMap<Arm, Option<bool>>> = BTreeMap::new();
    for attempt in &attempts {
        let req = attempt.request;
        let key = req.key();
        let site = &plan.sites[&req.site];
        let bytes = fs::read(output.join("records").join(format!("{key}.json")))?;
        let row: Checked = serde_json::from_slice(&bytes)?;
        if index.records.get(&key) != Some(&sha256(&bytes))
            || row.reply_sha256 != attempt.digest
            || row.body != attempt.body
            || row.skip != attempt.skip(&mut parsed, index.syntax)?
            || row.primary.is_some() != row.skip.is_none()
        {
            return Err(format!("disposition or checked record mismatch at {key}").into());
        }
        let mut needs_replay = false;
        if let Some(primary) = &row.primary {
            let body = row.body.as_deref().ok_or("missing checked argument")?;
            primary.verify(site, body)?;
            needs_replay = candidate(site, body, primary);
        }
        if needs_replay != row.confirmation.is_some() {
            return Err(format!("wrong confirmation disposition at {key}").into());
        }
        let mut success = false;
        if let (Some(primary), Some(replay), Some(body)) =
            (&row.primary, &row.confirmation, &row.body)
        {
            replay.verify(site, &site.ascribe(body))?;
            success = confirmed(primary, replay);
        }
        let missing = [&row.primary, &row.confirmation]
            .into_iter()
            .flatten()
            .any(|e| e.observed.is_none());
        for counts in [
            &mut total,
            by_arm.entry(req.arm).or_default(),
            by_site
                .entry(req.site.clone())
                .or_default()
                .entry(req.arm)
                .or_default(),
        ] {
            counts.add(site, attempt, &row, success, missing);
        }
        outcomes
            .entry((&req.site, req.seed))
            .or_default()
            .insert(req.arm, (!missing).then_some(success));
    }
    let mut comparisons = BTreeMap::new();
    for (i, &left) in ARMS.iter().enumerate() {
        for &right in &ARMS[i + 1..] {
            let mut paired = Paired::default();
            for block in outcomes.values() {
                match (block[&left], block[&right]) {
                    (Some(true), Some(true)) => paired.both += 1,
                    (Some(true), Some(false)) => paired.left_only += 1,
                    (Some(false), Some(true)) => paired.right_only += 1,
                    (Some(false), Some(false)) => paired.neither += 1,
                    _ => paired.missing += 1,
                }
            }
            comparisons.insert(format!("{}-vs-{}", left.name(), right.name()), paired);
        }
    }
    let mut report = json!({"schema":"coercion-arguments-v1","split":plan.split,"files":plan.sites.len(),"seeds":plan.seeds,
        "plan_sha256":plan_digest,"samples_sha256":samples_digest,"by_arm":by_arm,"by_site":by_site,
        "paired":comparisons,"total":total});
    if index.checker_sha256.is_some() {
        report["syntax"] = json!(index.syntax);
    }
    Ok(report)
}
