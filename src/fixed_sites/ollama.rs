//! Collect the fixed-site prompts through the installed Ollama CLI.

use std::{
    collections::BTreeMap,
    fs,
    io::{Seek, Write},
    num::NonZeroUsize,
    ops::RangeInclusive,
    path::Path,
    process::{Command, Output, Stdio},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use libafl_bolts::rands::{Rand, StdRand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Pilot, SELECTION_PLAN, Site, returned_instance, run_body};
use crate::{
    Result,
    artifacts::{sha256, write_json},
    campaign::lean_version,
};

mod summary;
pub use summary::summarize;

pub const DEFAULT_MODEL: &str = "12b";
const ORIGINAL_FORMAT: &str = "Return only one replacement term.";
const PLAIN_FORMAT: &str =
    "Return the replacement as plain Lean source with no Markdown backticks.";
const ALIAS_INSTANCE: &str = "instance : CacheProbe Nat := ⟨⟩\n";
const ORDER_SEED: u64 = 20_261_120;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum AliasContext {
    Full,
    NamedConstructor,
    HiddenInstance,
}

impl AliasContext {
    fn sites(self, pilot: &Pilot) -> impl Iterator<Item = &Site> {
        pilot
            .sites
            .iter()
            .filter(move |site| matches!(self, Self::Full) || site.id == "alias")
    }

    fn prompt(self, site: &Site, instruction: &str, hide_instance: bool) -> Result<String> {
        let prompt = site.prompt(instruction);
        let (line, replacement) = match self {
            Self::Full if hide_instance => (
                site.hidden_instance_line
                    .as_deref()
                    .ok_or("this study has no instance declaration to hide")?,
                "",
            ),
            Self::Full => return Ok(prompt),
            Self::NamedConstructor => (
                ALIAS_INSTANCE,
                "instance : CacheProbe Nat := CacheProbe.mk\n",
            ),
            Self::HiddenInstance => (ALIAS_INSTANCE, ""),
        };
        if prompt.matches(line).count() != 1 {
            return Err("expected one visible instance declaration to edit".into());
        }
        Ok(prompt.replacen(line, replacement, 1))
    }
}

#[derive(Clone, Copy)]
struct Design {
    context: AliasContext,
    hide_instance: bool,
    paired: bool,
}

struct Lane<'a> {
    id: &'a str,
    site: &'a Site,
    prompt: String,
}

impl Design {
    fn lanes<'a>(self, pilot: &'a Pilot, plan: &str, instruction: &str) -> Result<Vec<Lane<'a>>> {
        let lanes = if self.paired {
            if plan != SELECTION_PLAN
                || !matches!(self.context, AliasContext::Full)
                || self.hide_instance
            {
                return Err(
                    "the returned-instance study requires the full selection fixture".into(),
                );
            }
            let site = &pilot.sites[0];
            returned_instance::ARMS
                .into_iter()
                .map(|id| Lane {
                    id,
                    site,
                    prompt: returned_instance::prompt(site, instruction, id),
                })
                .collect()
        } else {
            self.context
                .sites(pilot)
                .map(|site| {
                    Ok(Lane {
                        id: &site.id,
                        site,
                        prompt: self.context.prompt(site, instruction, self.hide_instance)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?
        };
        if lanes.is_empty() {
            return Err("the selected prompt context has no sites in this study".into());
        }
        Ok(lanes)
    }

    fn seeds(self) -> RangeInclusive<u32> {
        if self.paired { 11..=20 } else { 1..=10 }
    }

    fn order<'a>(self, lanes: &'a [Lane<'a>]) -> BTreeMap<u32, Vec<&'a Lane<'a>>> {
        let mut protected_first = [
            false, false, false, false, false, true, true, true, true, true,
        ];
        if self.paired {
            let mut rng = StdRand::with_seed(ORDER_SEED);
            for end in (1..protected_first.len()).rev() {
                protected_first.swap(end, rng.below(NonZeroUsize::new(end + 1).unwrap()));
            }
        }
        self.seeds()
            .enumerate()
            .map(|(index, seed)| {
                let mut order = lanes.iter().collect::<Vec<_>>();
                if self.paired && protected_first[index] {
                    order.reverse();
                }
                (seed, order)
            })
            .collect()
    }
}

fn request_order(order: &BTreeMap<u32, Vec<&Lane<'_>>>) -> BTreeMap<u32, Vec<String>> {
    order
        .iter()
        .map(|(&seed, lanes)| (seed, lanes.iter().map(|lane| lane.id.to_owned()).collect()))
        .collect()
}

fn prompt_hashes<'a>(lanes: &[Lane<'a>]) -> BTreeMap<&'a str, String> {
    lanes
        .iter()
        .map(|lane| (lane.id, sha256(lane.prompt.as_bytes())))
        .collect()
}

fn verify_prompts(archive: &Path, lanes: &[Lane<'_>]) -> Result<()> {
    for lane in lanes {
        let saved = fs::read(archive.join(lane.id).join("prompt.txt"))?;
        if saved != lane.prompt.as_bytes() {
            return Err(format!(
                "the archived prompt for {} differs from the fixture and condition",
                lane.id
            )
            .into());
        }
    }
    Ok(())
}

fn instruction_for_format(original: &str, format: &str) -> Result<String> {
    if format == "original" {
        return Ok(original.to_owned());
    }
    let (before, after) = original
        .split_once(ORIGINAL_FORMAT)
        .ok_or("missing original format sentence in pilot instruction")?;
    match format {
        "plain-lean" => Ok(format!("{before}{PLAIN_FORMAT}{after}")),
        "no-backticks" => Ok(format!(
            "{before}{ORIGINAL_FORMAT} Do not use Markdown backticks.{after}"
        )),
        _ => Err("expected --prompt-format original, plain-lean or no-backticks".into()),
    }
}

fn checked(output: Output) -> Result<String> {
    if !output.status.success() {
        return Err(format!(
            "ollama exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

pub(super) struct Model {
    name: String,
    tag: String,
    modelfile: String,
    manifest: Option<Vec<u8>>,
    version: String,
    list: String,
}

impl Model {
    pub(super) fn load(size: &str) -> Result<Self> {
        let variant = match size {
            "e4b" => "e4b-it-q4_K_M",
            "12b" => "12b-it-q4_K_M",
            _ => return Err("expected --model e4b or 12b".into()),
        };
        let name = format!("gemma4:{variant}");
        let modelfile = checked(
            Command::new("ollama")
                .args(["show", &name, "--modelfile"])
                .output()?,
        )?;
        let version = checked(Command::new("ollama").arg("--version").output()?)?;
        let list = checked(Command::new("ollama").arg("list").output()?)?;
        let store = std::env::var_os("OLLAMA_MODELS")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| Path::new(&home).join(".ollama/models"))
            });
        let manifest = store.and_then(|dir| {
            fs::read(
                dir.join("manifests/registry.ollama.ai/library/gemma4")
                    .join(variant),
            )
            .ok()
        });
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let tag = format!("lean-pilot-{nonce}-{}", std::process::id());
        Ok(Self {
            name,
            tag,
            modelfile,
            manifest,
            version,
            list,
        })
    }

    pub(super) fn archive(&self, output: &Path) -> Result<Value> {
        fs::write(output.join("base.Modelfile"), &self.modelfile)?;
        if let Some(bytes) = &self.manifest {
            fs::write(output.join("base-manifest.json"), bytes)?;
        }
        Ok(json!({
            "model":self.name, "ollama_version":self.version.trim(), "ollama_list":self.list,
            "local_manifest_sha256":self.manifest.as_deref().map(sha256),
            "base_modelfile_sha256":sha256(self.modelfile.as_bytes()),
            "temperature":0.7, "top_p":0.9, "num_ctx":4096, "num_predict":128, "think":false,
            "os":std::env::consts::OS, "arch":std::env::consts::ARCH
        }))
    }

    pub(super) fn with_seed(
        &self,
        output: &Path,
        seed: u32,
        verify_model: bool,
        collect: impl FnOnce(&str) -> Result<()>,
    ) -> Result<()> {
        if verify_model
            && checked(
                Command::new("ollama")
                    .args(["show", &self.name, "--modelfile"])
                    .output()?,
            )? != self.modelfile
        {
            return Err("the Ollama base model changed during sampling".into());
        }
        let config = output.join(format!("seed-{seed:02}.Modelfile"));
        fs::write(
            &config,
            format!(
                "FROM {}\nPARAMETER temperature 0.7\nPARAMETER top_p 0.9\nPARAMETER num_ctx 4096\nPARAMETER num_predict 128\nPARAMETER seed {seed}\n",
                self.name
            ),
        )?;
        checked(
            Command::new("ollama")
                .args(["create", &self.tag, "-f"])
                .arg(&config)
                .output()?,
        )?;
        let batch = (|| {
            let settings = checked(
                Command::new("ollama")
                    .args(["show", &self.tag, "--parameters"])
                    .output()?,
            )?;
            fs::write(
                output.join(format!("seed-{seed:02}.parameters.txt")),
                settings,
            )?;
            collect(&self.tag)
        })();
        let cleanup = Command::new("ollama").args(["rm", &self.tag]).output();
        batch?;
        checked(cleanup?)?;
        Ok(())
    }
}

pub(super) fn generate(
    tag: &str,
    prompt: &str,
    site: &str,
    seed: u32,
    order: usize,
) -> Result<Reply> {
    let mut input = tempfile::tempfile()?;
    input.write_all(prompt.as_bytes())?;
    input.rewind()?;
    let args = ["run", tag, "--think=false", "--verbose", "--nowordwrap"];
    let start = Instant::now();
    let output = Command::new("ollama")
        .args(args)
        .stdin(Stdio::from(input))
        .output()?;
    Ok(Reply {
        site: site.to_owned(),
        seed,
        command: args.map(str::to_owned).into(),
        exit: output.status.code(),
        seconds: start.elapsed().as_secs_f64(),
        stdout: String::from_utf8(output.stdout)?,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        prompt_sha256: Some(sha256(prompt.as_bytes())),
        order_in_seed: Some(order),
    })
}

/// Use the ordinary local model store. A short-lived tag applies the seed and sampling parameters.
pub fn sample(baseline: &Path, output: &Path) -> Result<()> {
    sample_with_options(baseline, output, DEFAULT_MODEL, "original")
}

/// Sample a local Gemma variant with the selected response-format instruction.
pub fn sample_with_options(
    baseline: &Path,
    output: &Path,
    model_size: &str,
    prompt_format: &str,
) -> Result<()> {
    sample_with_context(baseline, output, model_size, prompt_format, "full")
}

/// Sample the full fixture or one alias-site prompt condition.
pub fn sample_with_context(
    baseline: &Path,
    output: &Path,
    model_size: &str,
    prompt_format: &str,
    alias_context: &str,
) -> Result<()> {
    sample_configured(
        baseline,
        output,
        model_size,
        prompt_format,
        alias_context,
        "full",
    )
}

/// Collect replies for a calibrated study with one choice of visible source context.
pub fn sample_configured(
    baseline: &Path,
    output: &Path,
    model_size: &str,
    prompt_format: &str,
    alias_context: &str,
    instance_context: &str,
) -> Result<()> {
    let context = match alias_context {
        "full" => AliasContext::Full,
        "named-constructor" => AliasContext::NamedConstructor,
        "hidden-instance" => AliasContext::HiddenInstance,
        _ => return Err("invalid --alias-context (see --help)".into()),
    };
    let hide_instance = match instance_context {
        "full" => false,
        "hidden" => true,
        _ => return Err("expected --instance-context full or hidden".into()),
    };
    if hide_instance && !matches!(context, AliasContext::Full) {
        return Err("choose one prompt context change at a time".into());
    }
    let (pilot, plan) = Pilot::read_from(baseline)?;
    let baseline_report = fs::read(baseline.join("report.json"))?;
    let report: Value = serde_json::from_slice(&baseline_report)?;
    if report["calibration_passed"] != true || report["observations_complete"] != true {
        return Err("the baseline has incomplete calibration or observations".into());
    }
    let design = Design {
        context,
        hide_instance,
        paired: report["study"] == returned_instance::STUDY,
    };
    let baseline_design = Design {
        context: AliasContext::Full,
        hide_instance: false,
        ..design
    };
    verify_prompts(
        baseline,
        &baseline_design.lanes(&pilot, plan, &pilot.instruction)?,
    )?;
    let instruction = instruction_for_format(&pilot.instruction, prompt_format)?;
    let lanes = design.lanes(&pilot, plan, &instruction)?;
    let order = design.order(&lanes);
    let model = Model::load(model_size)?;
    fs::create_dir(output)?;
    fs::write(output.join("pilot.json"), plan)?;
    let mut provenance = model.archive(output)?;
    provenance["prompt_format"] = json!(prompt_format);
    provenance["effective_instruction"] = json!(instruction);
    provenance["baseline_report_sha256"] = json!(sha256(&baseline_report));
    provenance["plan_sha256"] = json!(sha256(plan.as_bytes()));
    provenance["prompt_sha256"] = json!(prompt_hashes(&lanes));
    if !matches!(context, AliasContext::Full) {
        provenance["alias_context"] = serde_json::to_value(context)?;
    }
    if hide_instance {
        provenance["instance_context"] = json!("hidden");
    }
    if design.paired {
        provenance["study"] = json!(returned_instance::STUDY);
        provenance["order_seed"] = json!(ORDER_SEED);
        provenance["request_order"] = json!(request_order(&order));
    }
    write_json(&output.join("provenance.json"), &provenance)?;
    for lane in &lanes {
        let dir = output.join(lane.id);
        fs::create_dir(&dir)?;
        fs::write(dir.join("prompt.txt"), &lane.prompt)?;
    }
    let mut review = Vec::new();
    for (seed, lanes) in order {
        model.with_seed(output, seed, design.paired, |tag| {
            collect_seed(&lanes, output, tag, seed, &mut review)
        })?;
        println!("Completed seed {seed}");
    }
    write_json(&output.join("review-template.json"), &review)?;
    Ok(())
}

fn collect_seed(
    lanes: &[&Lane<'_>],
    output: &Path,
    tag: &str,
    seed: u32,
    review: &mut Vec<Review>,
) -> Result<()> {
    for (index, lane) in lanes.iter().enumerate() {
        let dir = output.join(lane.id);
        let reply = generate(tag, &lane.prompt, lane.id, seed, index + 1)?;
        review.push(Review {
            site: lane.id.to_owned(),
            seed,
            stdout_sha256: sha256(reply.stdout.as_bytes()),
            prompt_sha256: reply.prompt_sha256.clone(),
            skip_reason: Some(
                if reply.exit == Some(0) {
                    "unreviewed"
                } else {
                    "request_failure"
                }
                .to_owned(),
            ),
        });
        write_json(&dir.join(format!("reply-{seed:02}.json")), &reply)?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct Review {
    site: String,
    seed: u32,
    stdout_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_sha256: Option<String>,
    /// A reply outside the ordinary-term editing task stays in the denominator.
    skip_reason: Option<String>,
}

pub(super) fn term(raw: &str) -> Option<String> {
    let lines: Vec<_> = raw.lines().collect();
    let start = lines.iter().position(|line| !line.trim().is_empty())?;
    let end = lines.iter().rposition(|line| !line.trim().is_empty())?;
    let mut lines = &lines[start..=end];
    if lines[0].trim().starts_with("```") {
        let language = lines[0].trim().to_ascii_lowercase();
        if !matches!(language.as_str(), "```lean" | "```lean4" | "```")
            || lines.len() < 3
            || lines.last()?.trim() != "```"
        {
            return None;
        }
        lines = &lines[1..lines.len() - 1];
    }
    if lines
        .iter()
        .any(|line| line.trim_start().starts_with("```"))
    {
        return None;
    }
    let margin = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches(' ').len())
        .min()?;
    Some(
        lines
            .iter()
            .map(|line| {
                if line.trim().is_empty() {
                    ""
                } else {
                    &line[margin..]
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

struct Samples {
    pilot: Pilot,
    plan: &'static str,
    provenance: Value,
    provenance_sha256: String,
    design: Design,
}

impl Samples {
    fn read(directory: &Path) -> Result<Self> {
        let (pilot, plan) = Pilot::read_from(directory)?;
        let bytes = fs::read(directory.join("provenance.json"))?;
        let provenance: Value = serde_json::from_slice(&bytes)?;
        if provenance["plan_sha256"] != sha256(plan.as_bytes()) {
            return Err("sample plan does not match the recorded digest".into());
        }
        let context = match provenance.get("alias_context") {
            Some(value) => AliasContext::deserialize(value)?,
            None => AliasContext::Full,
        };
        let hide_instance = match provenance.get("instance_context").and_then(Value::as_str) {
            None | Some("full") => false,
            Some("hidden") => true,
            _ => return Err("unknown instance context in sample provenance".into()),
        };
        let paired = match provenance.get("study").and_then(Value::as_str) {
            None => false,
            Some(returned_instance::STUDY) => true,
            _ => return Err("unknown study in sample provenance".into()),
        };
        Ok(Self {
            pilot,
            plan,
            provenance,
            provenance_sha256: sha256(&bytes),
            design: Design {
                context,
                hide_instance,
                paired,
            },
        })
    }

    fn lanes(&self) -> Result<Vec<Lane<'_>>> {
        let format = self.provenance["prompt_format"]
            .as_str()
            .unwrap_or("original");
        let instruction = instruction_for_format(&self.pilot.instruction, format)?;
        if self
            .provenance
            .get("effective_instruction")
            .is_some_and(|value| value != &instruction)
        {
            return Err("the recorded instruction differs from the fixture and condition".into());
        }
        self.design.lanes(&self.pilot, self.plan, &instruction)
    }

    fn attempts<'a>(
        &self,
        directory: &Path,
        lanes: &'a [Lane<'a>],
        review_bytes: &[u8],
    ) -> Result<Vec<Attempt<'a>>> {
        verify_prompts(directory, lanes)?;
        let prompt_hashes = prompt_hashes(lanes);
        let has_prompt_bindings = self.provenance.get("prompt_sha256").is_some();
        if has_prompt_bindings && self.provenance["prompt_sha256"] != json!(prompt_hashes) {
            return Err("sample prompt digest mismatch".into());
        }
        let order = request_order(&self.design.order(lanes));
        if self.design.paired
            && (!has_prompt_bindings
                || self.provenance["order_seed"] != ORDER_SEED
                || self.provenance["request_order"] != json!(order))
        {
            return Err("paired request order or prompt bindings are missing or invalid".into());
        }
        let review: Vec<Review> = serde_json::from_slice(review_bytes)?;
        let indexed = index_review(&review, lanes.len() * self.design.seeds().count())?;
        let mut attempts = Vec::with_capacity(review.len());
        for lane in lanes {
            for seed in self.design.seeds() {
                let entry = indexed
                    .get(&(lane.id, seed))
                    .ok_or("missing review entry")?;
                let bytes = fs::read(
                    directory
                        .join(lane.id)
                        .join(format!("reply-{seed:02}.json")),
                )?;
                let reply: Reply = serde_json::from_slice(&bytes)?;
                let prompt_sha256 = &prompt_hashes[lane.id];
                if reply.site != lane.id
                    || reply.seed != seed
                    || entry.stdout_sha256 != sha256(reply.stdout.as_bytes())
                    || !binding_matches(
                        reply.prompt_sha256.as_ref(),
                        prompt_sha256,
                        has_prompt_bindings,
                    )
                    || !binding_matches(
                        entry.prompt_sha256.as_ref(),
                        prompt_sha256,
                        has_prompt_bindings,
                    )
                {
                    return Err(format!(
                        "reply or prompt binding mismatch for {} seed {seed}",
                        lane.id
                    )
                    .into());
                }
                if self.design.paired
                    && reply
                        .order_in_seed
                        .and_then(|index| index.checked_sub(1))
                        .and_then(|index| order[&seed].get(index))
                        .map(String::as_str)
                        != Some(lane.id)
                {
                    return Err(
                        format!("request order mismatch for {} seed {seed}", lane.id).into(),
                    );
                }
                let (body, skip_reason) = disposition(&reply, entry);
                attempts.push(Attempt {
                    lane,
                    seed,
                    reply,
                    body,
                    skip_reason,
                    prompt_sha256: prompt_sha256.clone(),
                    reply_sha256: sha256(&bytes),
                });
            }
        }
        Ok(attempts)
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Reply {
    pub site: String,
    pub seed: u32,
    #[serde(default)]
    command: Vec<String>,
    pub exit: Option<i32>,
    pub seconds: f64,
    pub stdout: String,
    pub stderr: String,
    pub prompt_sha256: Option<String>,
    pub order_in_seed: Option<usize>,
}

impl Reply {
    pub(super) fn tokens(&self, label: &str) -> Option<usize> {
        self.stderr.lines().map(str::trim).find_map(|line| {
            line.strip_prefix(label)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
    }
}

struct Attempt<'a> {
    lane: &'a Lane<'a>,
    seed: u32,
    reply: Reply,
    body: Option<String>,
    skip_reason: Option<String>,
    prompt_sha256: String,
    reply_sha256: String,
}

fn binding_matches(binding: Option<&String>, expected: &str, required: bool) -> bool {
    binding.map_or(!required, |digest| digest == expected)
}

fn disposition(reply: &Reply, entry: &Review) -> (Option<String>, Option<String>) {
    if reply.exit != Some(0) {
        return (None, Some("request_failure".into()));
    }
    if let Some(reason) = &entry.skip_reason {
        return (None, Some(reason.clone()));
    }
    match term(&reply.stdout) {
        Some(body) => (Some(body), None),
        None => (None, Some("invalid_response_format".into())),
    }
}

fn index_review(review: &[Review], expected: usize) -> Result<BTreeMap<(&str, u32), &Review>> {
    let mut indexed = BTreeMap::new();
    for entry in review {
        if entry.skip_reason.as_deref() == Some("unreviewed") {
            return Err(
                format!("missing disposition for {} seed {}", entry.site, entry.seed).into(),
            );
        }
        if indexed
            .insert((entry.site.as_str(), entry.seed), entry)
            .is_some()
        {
            return Err("duplicate site/seed in review".into());
        }
    }
    if indexed.len() != expected {
        return Err(format!("expected a review of all {expected} attempts").into());
    }
    Ok(indexed)
}

/// Recheck reviewed, unmodified CLI answers using the same observer as calibration.
pub fn evaluate(lean: &Path, samples: &Path, review_file: &Path, output: &Path) -> Result<()> {
    let archive = Samples::read(samples)?;
    let lanes = archive.lanes()?;
    let review_bytes = fs::read(review_file)?;
    let attempts = archive.attempts(samples, &lanes, &review_bytes)?;
    let lean = lean.canonicalize()?;
    let version = lean_version(&lean, &archive.pilot.lean_commit)?;
    fs::create_dir(output)?;
    fs::write(output.join("review.json"), &review_bytes)?;
    for lane in &lanes {
        fs::create_dir(output.join(lane.id))?;
    }
    let bodies = attempts
        .iter()
        .filter_map(|attempt| attempt.body.as_deref())
        .collect::<Vec<_>>();
    let paired = archive.design.paired;
    let mut parsed = if paired {
        returned_instance::parse_bodies(&lean, output, &bodies)?.into_iter()
    } else {
        Vec::new().into_iter()
    };
    let replay = paired
        .then(|| returned_instance::replay_site(lanes[0].site))
        .transpose()?;
    let mut results = Vec::with_capacity(attempts.len());
    let mut evaluated = 0;
    let mut missing = 0;
    for attempt in &attempts {
        let lane = attempt.lane;
        let mut record = json!({
            "site":lane.id, "seed":attempt.seed, "generation_seconds":attempt.reply.seconds,
            "prompt_sha256":attempt.prompt_sha256, "reply_sha256":attempt.reply_sha256
        });
        let Some(body) = &attempt.body else {
            record["skip_reason"] = json!(attempt.skip_reason);
            results.push(record);
            continue;
        };
        let id = format!("model-{:02}", attempt.seed);
        let complete = if let Some(replay) = &replay {
            let syntax = parsed.next().ok_or("missing result from term parser")?;
            record["syntax"] = json!(syntax);
            let protected;
            let effective_body = if lane.id == "protected" {
                match syntax.protect(lane.site, body) {
                    Ok(term) => protected = term,
                    Err(reason) => {
                        record["skip_reason"] = json!(reason);
                        results.push(record);
                        continue;
                    }
                }
                &protected
            } else {
                body
            };
            let pair = returned_instance::check_pair(
                &lean,
                &output.join(lane.id),
                [lane.site, replay],
                &id,
                effective_body,
                &syntax,
            )?;
            record["result"] = json!(pair);
            pair.observations_complete
        } else {
            let row = run_body(&lean, output, lane.site, &id, body, archive.pilot.observer)?;
            record["result"] = json!(row);
            row.observed.is_some()
        };
        record["body_sha256"] = json!(sha256(body.as_bytes()));
        record["unchanged"] = json!(body == &lane.site.seed);
        evaluated += 1;
        if !complete {
            missing += 1;
        }
        results.push(record);
    }
    let report = json!({
        "lean_version":version, "flags":archive.pilot.observer.flags(), "deadline_ms":super::DEADLINE.as_millis(),
        "plan_sha256":sha256(archive.plan.as_bytes()), "review_sha256":sha256(&review_bytes),
        "sample_provenance":archive.provenance, "sample_provenance_sha256":archive.provenance_sha256,
        "requests":attempts.len(), "evaluated":evaluated, "skipped":attempts.len()-evaluated,
        "missing_observations":missing, "observations_complete":missing == 0,
        "target_executions":evaluated * if paired { 2 } else { 1 },
        "parser_executions":usize::from(paired && !bodies.is_empty()),
        "attempts":results
    });
    write_json(&output.join("report.json"), &report)?;
    if missing > 0 {
        return Err(format!("{missing} evaluated replies have incomplete observations; inspect report.json and raw records").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::fixed_sites::PLAN;

    #[test]
    fn changes_only_the_format_sentence_at_each_site() {
        let pilot: Pilot = serde_json::from_str(PLAN).unwrap();
        let original = instruction_for_format(&pilot.instruction, "original").unwrap();
        let plain = instruction_for_format(&pilot.instruction, "plain-lean").unwrap();
        let additive = instruction_for_format(&pilot.instruction, "no-backticks").unwrap();
        for site in pilot.sites {
            let baseline = site.prompt(&pilot.instruction);
            assert_eq!(site.prompt(&original), baseline);
            assert_eq!(baseline.matches(ORIGINAL_FORMAT).count(), 1);
            assert_eq!(
                site.prompt(&plain),
                baseline.replace(ORIGINAL_FORMAT, PLAIN_FORMAT)
            );
            assert_eq!(
                site.prompt(&additive),
                baseline.replace(
                    ORIGINAL_FORMAT,
                    "Return only one replacement term. Do not use Markdown backticks."
                )
            );
        }
    }

    #[test]
    fn alias_conditions_change_only_the_visible_instance() {
        let pilot: Pilot = serde_json::from_str(PLAN).unwrap();
        let instruction = instruction_for_format(&pilot.instruction, "no-backticks").unwrap();
        let alias = pilot.sites.iter().find(|site| site.id == "alias").unwrap();
        let full = alias.prompt(&instruction);
        assert_eq!(AliasContext::Full.sites(&pilot).count(), pilot.sites.len());
        assert_eq!(full.matches(ALIAS_INSTANCE).count(), 1);
        for (context, replacement) in [
            (
                AliasContext::NamedConstructor,
                "instance : CacheProbe Nat := CacheProbe.mk\n",
            ),
            (AliasContext::HiddenInstance, ""),
        ] {
            let sampled: Vec<_> = context.sites(&pilot).map(|site| site.id.as_str()).collect();
            assert_eq!(sampled, ["alias"]);
            assert_eq!(
                context.prompt(alias, &instruction, false).unwrap(),
                full.replace(ALIAS_INSTANCE, replacement)
            );
        }
    }

    #[test]
    fn selection_context_removes_one_line_only_from_the_prompt() {
        let pilot: Pilot = serde_json::from_str(SELECTION_PLAN).unwrap();
        let site = &pilot.sites[0];
        let line = site.hidden_instance_line.as_deref().unwrap();
        let full = site.prompt(&pilot.instruction);
        assert_eq!(full.matches(line).count(), 1);
        assert_eq!(
            AliasContext::Full
                .prompt(site, &pilot.instruction, true)
                .unwrap(),
            full.replace(line, "")
        );
        assert!(site.source(&site.seed).contains(line));
    }

    #[test]
    fn extracts_one_term_preserving_relative_layout() {
        assert_eq!(
            term("\n```lean\n  by\n    exact ctx\n```\n"),
            Some("by\n  exact ctx".into())
        );
        assert_eq!(term("  ctx\n\n"), Some("ctx".into()));
        assert!(term("```lean\nctx\n```\nMore prose.").is_none());
        assert!(term("```lean\nctx\n```\n```lean\nctx\n```").is_none());
    }

    #[test]
    fn writes_incomplete_observations_before_failing_and_verifies_archived_prompts() {
        let temp = tempfile::tempdir().unwrap();
        let pilot: Pilot = serde_json::from_str(SELECTION_PLAN).unwrap();
        let lean = temp.path().join("lean-fixture");
        fs::write(
            &lean,
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'Lean fixture {}'; fi\nexit 0\n",
                pilot.lean_commit
            ),
        )
        .unwrap();
        fs::set_permissions(&lean, fs::Permissions::from_mode(0o700)).unwrap();
        let samples = temp.path().join("samples");
        let selection = samples.join("selection");
        fs::create_dir_all(&selection).unwrap();
        fs::write(samples.join("pilot.json"), SELECTION_PLAN).unwrap();
        let prompt = pilot.sites[0].prompt(&pilot.instruction);
        let prompt_sha256 = sha256(prompt.as_bytes());
        fs::write(selection.join("prompt.txt"), prompt).unwrap();
        write_json(
            &samples.join("provenance.json"),
            &json!({
                "plan_sha256":sha256(SELECTION_PLAN.as_bytes()),
                "prompt_sha256":{"selection":prompt_sha256}
            }),
        )
        .unwrap();
        let mut review = Vec::new();
        let body = "inferInstance\n";
        for seed in 1..=10 {
            write_json(
                &selection.join(format!("reply-{seed:02}.json")),
                &json!({
                    "site":"selection", "seed":seed, "exit":0, "seconds":0.0, "stdout":body,
                    "stderr":"", "prompt_sha256":prompt_sha256
                }),
            )
            .unwrap();
            review.push(Review {
                site: "selection".into(),
                seed,
                stdout_sha256: sha256(body.as_bytes()),
                prompt_sha256: Some(prompt_sha256.clone()),
                skip_reason: (seed != 1).then(|| "outside_term".into()),
            });
        }
        let review_file = samples.join("review.json");
        write_json(&review_file, &review).unwrap();
        let checked = temp.path().join("checked");
        let error = evaluate(&lean, &samples, &review_file, &checked).unwrap_err();
        assert!(error.to_string().contains("1 evaluated replies"));
        let report: Value =
            serde_json::from_slice(&fs::read(checked.join("report.json")).unwrap()).unwrap();
        assert_eq!(report["evaluated"], 1);
        assert_eq!(report["skipped"], 9);
        assert_eq!(report["missing_observations"], 1);
        assert_eq!(report["observations_complete"], false);
        assert_eq!(
            report["attempts"][0]["result"]["observation_error"],
            "missing trace from the retained witness"
        );
        let summary = summarize(&samples, &checked).unwrap();
        assert_eq!(summary["observations_complete"], false);
        assert!(summary["attempts"][0]["seed_query"].is_null());
        fs::write(selection.join("prompt.txt"), "changed").unwrap();
        let error = summarize(&samples, &checked).unwrap_err();
        assert!(error.to_string().contains("archived prompt"));
    }
}
