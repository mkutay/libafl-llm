//! A bounded, paired prompt study at retained application arguments.

mod check;
mod observation;
pub use check::{check, summarize};

use std::{collections::BTreeMap, fs, num::NonZeroUsize, path::Path};

use libafl_bolts::rands::{Rand, StdRand};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

use super::{DEADLINE, WITNESS, is_nat_pair, ollama};
use crate::{
    Outcome, Result,
    artifacts::{sha256, write_json},
    campaign::lean_version,
};
use observation::evaluate;

const OPEN: &str = "/-<arg>-/";
const CLOSE: &str = "/-</arg>-/";
const CHECK: &str = "\n-- CHECK\n";
const FLAGS: &[&str] = &[
    "--json",
    "-Dtrace.Meta.synthInstance=true",
    "-Dtrace.Meta.synthInstance.cache=true",
    "-Dpp.fullNames=true",
    "-Dformat.width=1000",
];
const ORDER_SEED: u64 = 20261122;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
enum Arm {
    Baseline,
    Types,
    Worked,
}
const ARMS: [Arm; 3] = [Arm::Baseline, Arm::Types, Arm::Worked];

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum WorkedForm {
    #[default]
    Example,
    Typed,
}

impl Arm {
    fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Types => "types",
            Self::Worked => "worked",
        }
    }
}

#[derive(Deserialize)]
struct Manifest {
    lean_commit: String,
    sites: Vec<Spec>,
}

#[derive(Deserialize, Serialize)]
struct Spec {
    id: String,
    split: String,
    origin: String,
    reference: Option<String>,
    source_type: String,
    parameter_type: String,
    seed_pair: String,
    alternate: String,
    alternate_pair: String,
    bypass: String,
    discard: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Site {
    spec: Spec,
    template_sha256: String,
    before: String,
    seed: String,
    after: String,
    check: String,
    prompts: BTreeMap<Arm, String>,
}

impl Site {
    fn read(dir: &Path, spec: Spec) -> Result<Self> {
        if spec.id.is_empty()
            || !spec
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err("use an alphanumeric fixture id with optional underscores".into());
        }
        let source = fs::read_to_string(dir.join("fixtures").join(format!("{}.lean", spec.id)))?;
        let (visible, check) = unique_split(&source, CHECK)?;
        let (before, tail) = unique_split(visible, OPEN)?;
        let (seed, after) = unique_split(tail, CLOSE)?;
        if !before.ends_with('(')
            || !after.starts_with(')')
            || seed.is_empty()
            || seed.chars().any(char::is_whitespace)
            || check.lines().count() != 1
            || !check.starts_with("#eval ")
            || !is_nat_pair(&spec.seed_pair)
            || !is_nat_pair(&spec.alternate_pair)
            || spec.seed_pair == spec.alternate_pair
        {
            return Err(format!("{}: expected one parenthesized local, a final #eval pair and a changed control pair",spec.id).into());
        }
        Ok(Self {
            spec,
            template_sha256: sha256(source.as_bytes()),
            before: before.into(),
            seed: seed.into(),
            after: after.into(),
            check: check.into(),
            prompts: BTreeMap::new(),
        })
    }

    fn prompt(
        &self,
        arm: Arm,
        source_type: &str,
        parameter_type: &str,
        worked_form: WorkedForm,
    ) -> String {
        let mut prompt = String::from(
            "Replace only the Lean 4 argument between /-<arg>-/ and /-</arg>-/. Change the result of specimen on at least one input while keeping the implicit coercion into this call. Return only one complete replacement expression. The caller and its parentheses are already supplied. Do not use Markdown backticks, placeholders, commands or option changes.",
        );
        if matches!(arm, Arm::Types | Arm::Worked) {
            prompt.push_str(&format!("\nThe marked expression has type {source_type}. The function parameter has type {parameter_type}. Produce a different value of {source_type} and let Lean convert it at the call."));
        }
        if arm == Arm::Worked {
            prompt.push_str("\nIn an unrelated example, q has type Quantity and is coerced to Nat. A complete replacement that changes its value is ({ q with units := q.units + 1 } : Quantity). Use the names and types in the actual program.");
            if worked_form == WorkedForm::Typed {
                prompt.push_str(&format!("\nWrite the outer source-type annotation in your answer, even for a local variable. Enclose the changed expression in parentheses and end your answer with : {source_type}). This gives the expression its source type before Lean converts it at the call."));
            }
        }
        format!(
            "{prompt}\n\n{}{OPEN}{}{CLOSE}{}\n",
            self.before, self.seed, self.after
        )
    }

    fn ascribe(&self, argument: &str) -> String {
        // Both opening parentheses move the first token two columns to the right.
        let argument = argument.replace('\n', "\n  ");
        format!("(({argument}) : {})", self.spec.source_type)
    }
}

fn unique_split<'a>(text: &'a str, marker: &str) -> Result<(&'a str, &'a str)> {
    let (before, after) = text
        .split_once(marker)
        .ok_or_else(|| format!("missing marker {marker:?}"))?;
    if after.contains(marker) {
        return Err(format!("duplicate marker {marker:?}").into());
    }
    Ok((before, after))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Request {
    site: String,
    arm: Arm,
    seed: u32,
    order_in_seed: usize,
}

impl Request {
    fn key(&self) -> String {
        format!("{}-{}-{}", self.site, self.arm.name(), self.seed)
    }
}

#[derive(Deserialize, Serialize)]
struct Plan {
    #[serde(default)]
    worked_form: WorkedForm,
    schema: String,
    lean_commit: String,
    lean_version: String,
    split: String,
    seeds: u32,
    order_seed: u64,
    calibration_sha256: String,
    manifest_sha256: String,
    runner_sha256: String,
    cargo_lock_sha256: String,
    flags: Vec<String>,
    deadline_ms: u128,
    sites: BTreeMap<String, Site>,
    requests: Vec<Request>,
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path)?).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn shuffle<T>(values: &mut [T], rng: &mut StdRand) {
    for end in (1..values.len()).rev() {
        values.swap(end, rng.below(NonZeroUsize::new(end + 1).unwrap()));
    }
}

fn schedule(sites: &BTreeMap<String, Site>, first: u32, seeds: u32) -> Result<Vec<Request>> {
    if seeds == 0 {
        return Err("the number of seeds must be positive".into());
    }
    let end = first.checked_add(seeds).ok_or("too many sampling seeds")?;
    let [a, b, c] = ARMS;
    let permutations = [
        [a, b, c],
        [a, c, b],
        [b, a, c],
        [b, c, a],
        [c, a, b],
        [c, b, a],
    ];
    let mut rng = StdRand::with_seed(ORDER_SEED);
    let mut orders = vec![permutations; sites.len()];
    let names: Vec<_> = sites.keys().collect();
    let mut files: Vec<_> = (0..names.len()).collect();
    let mut requests = Vec::new();
    for seed in first..end {
        let round = (seed - first) as usize % permutations.len();
        if round == 0 {
            for order in &mut orders {
                shuffle(order, &mut rng);
            }
        }
        shuffle(&mut files, &mut rng);
        for (file_index, &i) in files.iter().enumerate() {
            for (j, arm) in orders[i][round].iter().enumerate() {
                requests.push(Request {
                    site: names[i].clone(),
                    arm: *arm,
                    seed,
                    order_in_seed: 3 * file_index + j + 1,
                });
            }
        }
    }
    Ok(requests)
}

fn first_seed(split: &str) -> Result<u32> {
    match split {
        "development" => Ok(21),
        "held-out" => Ok(101),
        _ => Err("expected split development or held-out".into()),
    }
}

fn load_plan(dir: &Path) -> Result<(Plan, String)> {
    let bytes = fs::read(dir.join("plan.json"))?;
    let plan: Plan = serde_json::from_slice(&bytes)?;
    if plan.schema != "coercion-arguments-v1"
        || plan.flags != FLAGS
        || plan.order_seed != ORDER_SEED
        || plan.deadline_ms != DEADLINE.as_millis()
        || plan.sites.is_empty()
        || plan.calibration_sha256 != sha256(&fs::read(dir.join("calibration.json"))?)
        || plan.requests != schedule(&plan.sites, first_seed(&plan.split)?, plan.seeds)?
    {
        return Err("unsupported or inconsistent coercion study plan".into());
    }
    for (id, site) in &plan.sites {
        let spec = &site.spec;
        let template = format!(
            "{}{OPEN}{}{CLOSE}{}{CHECK}{}",
            site.before, site.seed, site.after, site.check
        );
        if id.is_empty()
            || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || id != &spec.id
            || spec.split != plan.split
            || site.template_sha256 != sha256(template.as_bytes())
            || site.prompts.len() != ARMS.len()
            || ARMS.into_iter().any(|arm| {
                site.prompts.get(&arm)
                    != Some(&site.prompt(
                        arm,
                        &spec.source_type,
                        &spec.parameter_type,
                        plan.worked_form,
                    ))
            })
        {
            return Err(format!("inconsistent fixture or prompt in plan at {id}").into());
        }
    }
    Ok((plan, sha256(&bytes)))
}

#[derive(Deserialize)]
struct ControlRecord {
    site: String,
    record: String,
    control: String,
    repeat: u8,
    sha256: String,
    matched: bool,
    expected_pair: String,
    expected_whole_query: bool,
    expected_local_query: bool,
}

fn verify_calibration(dir: &Path, plan: &Plan) -> Result<()> {
    #[derive(Deserialize)]
    struct Calibration {
        passed: bool,
        executions: usize,
        controls: Vec<ControlRecord>,
    }
    let calibration: Calibration = read_json(&dir.join("calibration.json"))?;
    let expected = plan
        .sites
        .values()
        .map(|s| 8 + 2 * usize::from(s.spec.discard.is_some()))
        .sum::<usize>();
    let mut seen = std::collections::BTreeSet::new();
    if !calibration.passed
        || calibration.executions != expected
        || calibration.controls.len() != expected
    {
        return Err("incomplete coercion calibration".into());
    }
    for row in calibration.controls {
        let site = plan
            .sites
            .get(&row.site)
            .ok_or("unknown calibration site")?;
        let spec = &site.spec;
        let (body, pair, whole, local) = match row.control.as_str() {
            "seed" => (site.seed.clone(), &spec.seed_pair, true, true),
            "alternate" => (spec.alternate.clone(), &spec.alternate_pair, true, true),
            "ascribed-alternate" => (
                site.ascribe(&spec.alternate),
                &spec.alternate_pair,
                true,
                true,
            ),
            "bypass" => (spec.bypass.clone(), &spec.seed_pair, false, false),
            "discard" => (
                spec.discard.clone().ok_or("unexpected discard control")?,
                &spec.alternate_pair,
                false,
                true,
            ),
            _ => return Err("unknown coercion control".into()),
        };
        let name = format!("{}-{}-{}.json", row.site, row.control, row.repeat);
        if !(1..=2).contains(&row.repeat) || row.record != name || !seen.insert(name.clone()) {
            return Err("misidentified calibration control".into());
        }
        let bytes = fs::read(dir.join("controls").join(name))?;
        let ev: observation::Evaluation = serde_json::from_slice(&bytes)?;
        ev.verify(site, &body)?;
        let obs = ev
            .observed
            .as_ref()
            .ok_or("unobserved calibration control")?;
        if !row.matched
            || row.sha256 != sha256(&bytes)
            || row.expected_pair != *pair
            || row.expected_whole_query != whole
            || row.expected_local_query != local
            || ev.execution.outcome != Outcome::ExitZero
            || obs.pair.as_ref() != Some(pair)
            || obs.whole_match() != whole
            || obs.local_match() != local
        {
            return Err("calibrated observation differs from its prediction".into());
        }
        if row.control == "seed"
            && obs.seed_types(&site.seed)
                != Some((spec.source_type.clone(), spec.parameter_type.clone()))
        {
            return Err("seed trace types differ from calibration".into());
        }
    }
    Ok(())
}

fn new_dir(dir: &Path) -> Result<()> {
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(dir)?;
    Ok(())
}

/// Calibrate all selected files and freeze the exact prompts and request order before sampling.
pub fn prepare(
    lean: &Path,
    fixtures: &Path,
    split: &str,
    seeds: u32,
    worked_form: &str,
    output: &Path,
) -> Result<()> {
    let first = first_seed(split)?;
    let worked_form = match worked_form {
        "example" => WorkedForm::Example,
        "typed" => WorkedForm::Typed,
        _ => return Err("expected worked form example or typed".into()),
    };
    let manifest_bytes = fs::read(fixtures.join("manifest.json"))?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;
    let lean = lean.canonicalize()?;
    let lean_version = lean_version(&lean, &manifest.lean_commit)?;
    let mut sites = BTreeMap::new();
    for spec in manifest.sites.into_iter().filter(|s| s.split == split) {
        let id = spec.id.clone();
        if sites.insert(id, Site::read(fixtures, spec)?).is_some() {
            return Err("duplicate fixture id".into());
        }
    }
    if sites.is_empty() {
        return Err("no fixtures in the requested split".into());
    }
    let requests = schedule(&sites, first, seeds)?;
    new_dir(output)?;
    let controls = output.join("controls");
    fs::create_dir(&controls)?;
    let mut rows = Vec::new();
    let mut passed = true;
    for (id, site) in &mut sites {
        let spec = &site.spec;
        let mut cases = vec![
            ("seed", site.seed.clone(), &spec.seed_pair, true, true),
            (
                "alternate",
                spec.alternate.clone(),
                &spec.alternate_pair,
                true,
                true,
            ),
            (
                "ascribed-alternate",
                site.ascribe(&spec.alternate),
                &spec.alternate_pair,
                true,
                true,
            ),
            ("bypass", spec.bypass.clone(), &spec.seed_pair, false, false),
        ];
        if let Some(discard) = &spec.discard {
            cases.push((
                "discard",
                discard.clone(),
                &spec.alternate_pair,
                false,
                true,
            ));
        }
        let mut seed_types = None;
        for (case, argument, pair, whole, local) in cases {
            for repeat in 1..=2 {
                let run = evaluate(&lean, site, &argument)?;
                let file = format!("{id}-{case}-{repeat}.json");
                write_json(&controls.join(&file), &run)?;
                let mut matched = run.execution.outcome == Outcome::ExitZero
                    && run.observed.as_ref().is_some_and(|obs| {
                        obs.pair.as_ref() == Some(pair)
                            && obs.whole_match() == whole
                            && obs.local_match() == local
                    });
                if case == "seed" {
                    let inferred = run
                        .observed
                        .as_ref()
                        .and_then(|obs| obs.seed_types(&site.seed));
                    matched &= inferred.as_ref().is_some_and(|(from, to)| {
                        from == &spec.source_type && to == &spec.parameter_type
                    });
                    seed_types = inferred;
                }
                passed &= matched;
                rows.push(
                    json!({"site":id,"control":case,"repeat":repeat,"record":file,
                    "sha256":sha256(&fs::read(controls.join(&file))?),
                    "expected_pair":pair,"expected_whole_query":whole,"expected_local_query":local,
                    "matched":matched,"observation_error":run.observation_error}),
                );
            }
        }
        if let Some((source_type, parameter_type)) = seed_types {
            site.prompts = ARMS
                .into_iter()
                .map(|arm| {
                    (
                        arm,
                        site.prompt(arm, &source_type, &parameter_type, worked_form),
                    )
                })
                .collect();
        }
    }
    let calibration = output.join("calibration.json");
    write_json(
        &calibration,
        &json!({"passed":passed,"executions":rows.len(),"controls":rows}),
    )?;
    if !passed {
        return Err("coercion controls failed; inspect calibration.json and controls/".into());
    }
    let plan = Plan {
        worked_form,
        schema: "coercion-arguments-v1".into(),
        lean_commit: manifest.lean_commit,
        lean_version,
        split: split.into(),
        seeds,
        order_seed: ORDER_SEED,
        manifest_sha256: sha256(&manifest_bytes),
        calibration_sha256: sha256(&fs::read(calibration)?),
        runner_sha256: sha256(&fs::read(std::env::current_exe()?)?),
        cargo_lock_sha256: sha256(include_bytes!("../../Cargo.lock")),
        flags: FLAGS.iter().map(|s| s.to_string()).collect(),
        deadline_ms: DEADLINE.as_millis(),
        sites,
        requests,
    };
    write_json(&output.join("plan.json"), &plan)?;
    println!(
        "{} controls passed; {} requests scheduled across {} files",
        rows.len(),
        plan.requests.len(),
        plan.sites.len()
    );
    Ok(())
}

/// Each response is archived before the next request. Its hash is bound to the frozen plan.
pub fn sample(run: &Path, model_size: &str) -> Result<()> {
    let (plan, plan_sha256) = load_plan(run)?;
    let model = ollama::Model::load(model_size)?;
    let output = run.join("samples");
    fs::create_dir(&output)?;
    let mut provenance = model.archive(&output)?;
    provenance["plan_sha256"] = json!(plan_sha256);
    provenance["collector_sha256"] = json!(sha256(&fs::read(std::env::current_exe()?)?));
    write_json(&output.join("provenance.json"), &provenance)?;
    let mut hashes = BTreeMap::new();
    for block in plan.requests.chunk_by(|a, b| a.seed == b.seed) {
        let seed = block[0].seed;
        model.with_seed(&output, seed, true, |tag| {
            for request in block {
                let prompt = &plan.sites[&request.site].prompts[&request.arm];
                let key = request.key();
                let reply = ollama::generate(tag, prompt, &key, seed, request.order_in_seed)?;
                let file = output.join(format!("{key}.json"));
                write_json(&file, &reply)?;
                hashes.insert(key, sha256(&fs::read(file)?));
            }
            Ok(())
        })?;
        println!(
            "Completed seed {seed} ({} of {} requests)",
            hashes.len(),
            plan.requests.len()
        );
    }
    write_json(
        &output.join("index.json"),
        &json!({"plan_sha256":plan_sha256,
        "provenance_sha256":sha256(&fs::read(output.join("provenance.json"))?),"reply_sha256":hashes}),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn held_out_schedule_uses_every_arm_order_once_per_file() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("experiments/coercions");
        let manifest: Manifest = read_json(&dir.join("manifest.json")).unwrap();
        let sites: BTreeMap<_, _> = manifest
            .sites
            .into_iter()
            .filter(|s| s.split == "held-out")
            .map(|s| (s.id.clone(), Site::read(&dir, s).unwrap()))
            .collect();
        let requests = schedule(&sites, 101, 6).unwrap();
        assert_eq!(requests.len(), sites.len() * 18);
        let mut orders: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for block in requests.as_chunks::<3>().0 {
            assert!(
                block
                    .iter()
                    .all(|r| r.site == block[0].site && r.seed == block[0].seed)
            );
            let order: Vec<_> = block.iter().map(|r| r.arm).collect();
            assert_eq!(order.iter().collect::<BTreeSet<_>>().len(), 3);
            orders.entry(&block[0].site).or_default().insert(order);
        }
        assert!(orders.values().all(|set| set.len() == 6));
        for site in sites.values() {
            for arm in ARMS {
                let prompt = site.prompt(
                    arm,
                    &site.spec.source_type,
                    &site.spec.parameter_type,
                    WorkedForm::Typed,
                );
                assert!(!prompt.contains("#eval") && !prompt.contains("-- CHECK"));
                assert!(prompt.contains(&format!("{OPEN}{}{CLOSE}", site.seed)));
            }
        }
    }
}
