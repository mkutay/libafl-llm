//! LibAFL schedules one model request per visit. Feedback admits new parents,
//! while the objective collects checker disagreements and unexplained outcomes.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Display,
    fs,
    io::Write,
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use libafl::{
    Error,
    corpus::{Corpus, InMemoryCorpus, Testcase},
    events::NopEventManager,
    executors::{Executor, ExitKind, HasObservers},
    feedbacks::{Feedback, StateInitializer},
    fuzzer::{Fuzzer, StdFuzzer},
    inputs::BytesInput,
    observers::Observer,
    schedulers::{QueueScheduler, Scheduler},
    stages::StdMutationalStage,
    state::{HasCorpus, HasExecutions, HasSolutions, StdState},
};
use libafl_bolts::{
    Named,
    rands::StdRand,
    tuples::{RefIndexable, tuple_list},
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

use crate::{
    Result,
    arms::{Arm, Intent},
    checkers::{Checked, Checkers, Comparison, Verdict},
    coverage::Tools,
    lean::{Export, Frontend, Prepared, Root, Site},
    model::Parents,
    mutator::{Attempt, Disposition, Journal, Local, edit},
    ollama::{Ollama, Reply, Sampling},
    seed::{self, Source},
    sha256,
    summary::{Known, Lead, Summary, TrivialFloor},
};

/// The seeds, controls, checkers and run directory that every command
/// calibrates. The run directory is implicit and the tool paths are recorded
/// with the corresponding binary hashes.
#[derive(Clone, Serialize)]
pub struct Harness {
    /// Lean source file, directory or manifest of candidates.
    pub seeds: PathBuf,
    /// Select candidate names starting with this prefix.
    pub group: String,
    /// Independent Lean sources whose exports every checker must refuse.
    pub controls: PathBuf,
    /// `lean` from a `KERNEL_COVERAGE` build; see [`crate::checkers::LEAN_REVISION`].
    #[serde(skip)]
    pub lean: PathBuf,
    /// Executables to compare with the official kernel.
    #[serde(skip)]
    pub comparisons: BTreeMap<Comparison, PathBuf>,
    /// Directory of the LLVM tools matching the Clang that built Lean.
    #[serde(skip)]
    pub llvm: PathBuf,
    /// A new directory for the run.
    #[serde(skip)]
    pub output: PathBuf,
    /// The deadline for each checker process.
    #[serde(rename = "checker_timeout_ms", serialize_with = "milliseconds")]
    pub timeout: Duration,
}

/// Campaign settings serialized into `run.json`.
#[derive(Serialize)]
pub struct Config {
    #[serde(flatten)]
    pub harness: Harness,
    pub arm: Arm,
    /// Repeated intents receive proportionally more weight.
    pub intents: Vec<Intent>,
    pub requests: NonZeroU64,
    pub seed: u64,
    /// Disable growth to pair parents, sites and intents across arms.
    pub grow: bool,
    pub model: String,
    /// The Ollama server's `host:port`.
    pub ollama: String,
    /// The deadline for each Ollama request.
    #[serde(rename = "model_timeout_ms", serialize_with = "milliseconds")]
    pub model_timeout: Duration,
    pub sampling: Sampling,
}

/// Settings for checking eligible sites without a model, serialized into `run.json`.
#[derive(Serialize)]
pub struct SiteCheckConfig {
    #[serde(flatten)]
    pub harness: Harness,
    /// Maximum wrappers per declaration and root.
    pub wrappers: usize,
}

fn milliseconds<S: Serializer>(
    value: &Duration,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_u128(value.as_millis())
}

#[derive(Serialize)]
struct RunRecord<'a, C> {
    schema_version: u32,
    #[serde(flatten)]
    config: &'a C,
    seed_revision: Option<&'a str>,
    control_revision: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_digest: Option<&'a str>,
    frontend: Value,
    checkers: &'a Checkers,
    coverage: Tools,
    version: &'static str,
}

struct Setup {
    parents: Parents,
    kernels: Kernels,
    seeds: Vec<AdmittedSeed>,
    baseline: BTreeSet<u32>,
    model_digest: Option<String>,
}

struct AdmittedSeed {
    name: String,
    export: Export,
}

/// Records the run and calibrates the controls and seeds.
fn setup(
    config: &impl Serialize,
    harness: &Harness,
    digest: Option<&dyn Fn() -> Result<String>>,
) -> Result<Setup> {
    let candidates = seed::load(&harness.seeds, &harness.group)?;
    let controls = seed::load(&harness.controls, "")?;
    let checkers = Checkers::new(
        &harness.lean,
        &harness.comparisons,
        &harness.llvm,
        harness.timeout,
    )?;
    let model_digest = digest.map(|read| read()).transpose()?;

    let mut parents = Parents {
        frontend: Frontend::new(&harness.lean, Duration::from_secs(60))?,
        entries: Default::default(),
    };
    let output = &harness.output;
    let record = RunRecord {
        schema_version: 4,
        config,
        seed_revision: candidates.revision.as_deref(),
        control_revision: controls.revision.as_deref(),
        model_digest: model_digest.as_deref(),
        frontend: parents.frontend.describe()?,
        checkers: &checkers,
        coverage: checkers.profiler.describe()?,
        version: env!("CARGO_PKG_VERSION"),
    };
    create_run_dir(output)?;
    write_json(&output.join("run.json"), &record)?;

    let work = output.join("work");
    let (mut seed_log, mut control_log) = (Vec::new(), Vec::new());
    let mut compared = Compared::new();
    let calibration = validate_checkers(
        &controls.entries,
        &mut parents.frontend,
        &checkers,
        &work,
        &mut control_log,
    )
    .and_then(|()| {
        calibrate_seeds(
            candidates.entries,
            &checkers,
            output,
            &mut seed_log,
            &mut parents,
            &mut compared,
        )
    });
    // Keep the diagnostics even when validation fails or no seeds qualify.
    write_json(
        &output.join("calibration.json"),
        &BTreeMap::from([("seeds", seed_log), ("controls", control_log)]),
    )?;
    write_json(&output.join("regions.json"), checkers.profiler.regions())?;
    let (seeds, baseline) = calibration?;

    Ok(Setup {
        parents,
        kernels: Kernels {
            checkers,
            work,
            compared: Rc::new(RefCell::new(compared)),
        },
        seeds,
        baseline,
        model_digest,
    })
}

/// Runs one campaign using the configured Ollama server for model requests.
pub fn run(config: &Config) -> Result<Summary> {
    let ollama = Ollama::new(
        &config.ollama,
        &config.model,
        config.model_timeout,
        config.sampling,
    );
    run_with_model(
        config,
        || ollama.digest(),
        |prompt, seed| ollama.generate(prompt, seed),
    )
}

/// Runs the same campaign with a supplied model, for example to replay saved
/// replies. The digest is read before and after the campaign.
pub fn run_with_model(
    config: &Config,
    digest: impl Fn() -> Result<String>,
    mut generate: impl FnMut(&str, u32) -> Result<Reply>,
) -> Result<Summary> {
    if config.intents.is_empty() {
        return Err("at least one intent is needed".into());
    }
    config.sampling.validate()?;
    let started = Instant::now();
    let Setup {
        parents,
        kernels,
        seeds,
        baseline,
        model_digest,
    } = setup(config, &config.harness, Some(&digest))?;
    let output = &config.harness.output;
    fs::create_dir(output.join("prompts"))?;
    let mut covered = config.grow.then(|| baseline.clone());
    let parents = Rc::new(RefCell::new(parents));
    let admission = parents.clone();
    let prepared = parents.clone();
    let admitted = kernels.compared.clone();
    let journal = Rc::new(RefCell::new(Journal::create(
        &output.join("attempts.jsonl"),
    )?));
    let mut feedback = Judge {
        name: Cow::Borrowed("accepted_new_regions"),
        test: Box::new(move |checked, input| {
            let (Some(covered), Some(profile)) = (&mut covered, &checked.coverage) else {
                return Ok(false);
            };
            if checked.official.verdict != Verdict::Accepted
                || !profile.complete
                || profile.regions.iter().all(|id| covered.contains(id))
            {
                return Ok(false);
            }
            let mut parents = admission.borrow_mut();
            let hash = sha256(input.as_ref());
            let sites = parents.frontend.inspect()?;
            let eligible = parents.admit(&hash, sites.eligible)?;
            if eligible.sites == 0 {
                return Ok(false);
            }
            covered.extend(&profile.regions);
            admitted.borrow_mut().insert(hash, checked.accepted_by());
            Ok(true)
        }),
    };
    let mut objective = Judge {
        name: Cow::Borrowed("lead"),
        test: Box::new(|checked, _| Ok(checked.lead())),
    };
    let mut state = StdState::new(
        StdRand::with_seed(config.seed),
        InMemoryCorpus::<BytesInput>::new(),
        InMemoryCorpus::<BytesInput>::new(),
        &mut feedback,
        &mut objective,
    )?;
    let mut scheduler = QueueScheduler::new();
    let mut seen = HashSet::new();
    for AdmittedSeed { export: seed, .. } in seeds {
        seen.insert(seed.sha256);
        let id = state
            .corpus_mut()
            .add(Testcase::new(BytesInput::new(seed.bytes)))?;
        Scheduler::<BytesInput, _>::on_add(&mut scheduler, &mut state, id)?;
    }
    let mut fuzzer = StdFuzzer::new(scheduler, feedback, objective);

    let mut executor = KernelExecutor {
        kernels,
        journal: journal.clone(),
        observers: (Verdicts::default(), ()),
    };
    let mutator = Local {
        parents,
        arm: config.arm,
        generate: &mut generate,
        output,
        journal: journal.clone(),
        seen,
        intents: &config.intents,
    };
    // One iteration per stage run, so each corpus entry yields one request.
    let mut stages = tuple_list!(StdMutationalStage::with_max_iterations(
        mutator,
        NonZeroUsize::MIN
    ));
    let mut manager = NopEventManager::new();
    if let Err(error) = fuzzer.fuzz_loop_for(
        &mut stages,
        &mut executor,
        &mut state,
        &mut manager,
        config.requests.get(),
    ) {
        journal.borrow_mut().fail_pending(&error)?;
        return Err(error.into());
    }

    let journal = journal.borrow();
    let solutions = state.solutions();
    let mut leads = Vec::new();
    let rechecks = solutions.ids().try_for_each(|id| {
        let bytes = solutions.cloned_input_for_id(id)?;
        recheck(
            bytes.as_ref(),
            journal.attempts(),
            &executor.kernels,
            &mut leads,
        )
    });
    write_json(&output.join("leads.json"), &leads)?;
    rechecks?;
    let floor = trivial_floor(
        journal.attempts(),
        &mut prepared.borrow_mut(),
        &executor.kernels,
        output,
        &baseline,
    )?;
    fs::remove_dir_all(&executor.kernels.work)?;

    let model_unchanged = digest().map(|final_digest| Some(final_digest) == model_digest);
    let known = Known {
        seeds: &baseline,
        floor: &floor,
    };
    let summary = Summary::new(
        journal.attempts(),
        &known,
        executor.kernels.checkers.profiler.regions(),
        &leads,
        state.corpus().count(),
        model_unchanged.as_ref().ok().copied(),
        started.elapsed().as_secs_f64(),
    );
    write_json(&output.join("summary.json"), &summary)?;
    model_unchanged.map_err(|error| format!("could not read the final model digest: {error}"))?;
    Ok(summary)
}

/// Totals for the round trips and sampled wrappers in `sites.jsonl`.
#[derive(Debug, Default, Serialize)]
pub struct SiteCheck {
    pub admitted_seeds: usize,
    pub eligible_sites: usize,
    pub round_trips: BTreeMap<Disposition, usize>,
    pub wrappers_sampled: usize,
    pub wrappers: BTreeMap<Disposition, usize>,
    pub verdicts: BTreeMap<&'static str, BTreeMap<Verdict, usize>>,
    pub leads: usize,
    pub seconds: f64,
}

impl SiteCheck {
    fn unchanged(&self) -> usize {
        self.round_trips
            .get(&Disposition::Unchanged)
            .copied()
            .unwrap_or_default()
    }

    fn exported(&self) -> usize {
        self.wrappers
            .get(&Disposition::Checked)
            .copied()
            .unwrap_or_default()
    }

    fn record(&mut self, row: &SiteRow) -> Result<()> {
        self.eligible_sites += 1;
        *self
            .round_trips
            .entry(row.round_trip.disposition)
            .or_default() += 1;
        if let Some(wrapper) = &row.wrapper {
            self.wrappers_sampled += 1;
            *self.wrappers.entry(wrapper.disposition).or_default() += 1;
            if let Some(checked) = &wrapper.checked {
                require_checker_setup(checked, "while checking a site wrapper")?;
                self.leads += usize::from(checked.lead());
                for (name, verdict) in checked.verdicts() {
                    let counts = self.verdicts.entry(name).or_default();
                    *counts.entry(verdict).or_default() += 1;
                }
            }
        }
        Ok(())
    }
}

impl Display for SiteCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} admitted seeds, {}/{} round trips unchanged, {}/{} wrappers exported, {} leads",
            self.admitted_seeds,
            self.unchanged(),
            self.eligible_sites,
            self.exported(),
            self.wrappers_sampled,
            self.leads
        )
    }
}

#[derive(Serialize)]
struct SiteRow<'a> {
    parent: &'a str,
    seed: &'a str,
    site: &'a Site,
    round_trip: RoundTrip,
    #[serde(skip_serializing_if = "Option::is_none")]
    wrapper: Option<Wrapper>,
}

#[derive(Serialize)]
struct RoundTrip {
    disposition: Disposition,
    error: Option<String>,
}

fn round_trip(frontend: &mut Frontend, parent: &str, prepared: &Prepared) -> RoundTrip {
    match edit(frontend, parent, &prepared.site, &prepared.original) {
        Err((disposition, error)) => RoundTrip { disposition, error },
        Ok(_) => RoundTrip {
            disposition: Disposition::Failed,
            error: Some("the original term produced an export".into()),
        },
    }
}

fn sample_indices(n: usize, k: usize) -> impl Iterator<Item = usize> {
    let count = k.min(n);
    (0..count).map(move |i| i * n / count)
}

fn sample_wrappers(group: &[Prepared], k: usize) -> Vec<bool> {
    let mut sampled = vec![false; group.len()];
    for root in [Root::Type, Root::Value] {
        let indices: Vec<_> = group
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (p.site.root == root).then_some(i))
            .collect();
        for i in sample_indices(indices.len(), k) {
            sampled[indices[i]] = true;
        }
    }
    sampled
}

/// Checks every admitted site's original term and a sample of trivial wrappers.
pub fn check_sites(config: &SiteCheckConfig) -> Result<SiteCheck> {
    let started = Instant::now();
    let Setup {
        mut parents,
        kernels,
        seeds,
        ..
    } = setup(config, &config.harness, None)?;
    let output = &config.harness.output;
    let mut log = fs::File::create(output.join("sites.jsonl"))?;
    let checkers = std::iter::once("official")
        .chain(config.harness.comparisons.keys().map(|kind| kind.name()));
    let mut totals = SiteCheck {
        admitted_seeds: seeds.len(),
        verdicts: checkers.map(|name| (name, BTreeMap::new())).collect(),
        ..SiteCheck::default()
    };
    for AdmittedSeed { name, export } in seeds {
        let parent = &export.sha256;
        for group in &parents.entries[parent] {
            for (prepared, sampled) in group.iter().zip(sample_wrappers(group, config.wrappers)) {
                let row = SiteRow {
                    parent,
                    seed: &name,
                    site: &prepared.site,
                    round_trip: round_trip(&mut parents.frontend, parent, prepared),
                    wrapper: sampled
                        .then(|| {
                            kernels.check_wrapper(&mut parents.frontend, output, parent, prepared)
                        })
                        .transpose()?,
                };
                let mut line = serde_json::to_vec(&row)?;
                line.push(b'\n');
                log.write_all(&line)?;
                totals.record(&row)?;
            }
        }
    }
    fs::remove_dir_all(&kernels.work)?;
    totals.seconds = started.elapsed().as_secs_f64();
    write_json(&output.join("check.json"), &totals)?;
    if totals.unchanged() != totals.eligible_sites || totals.exported() != totals.wrappers_sampled {
        return Err(format!("site check failed: {totals}. See sites.jsonl").into());
    }
    Ok(totals)
}

/// The reply whose regions form the trivial floor: the original subterm,
/// unchanged, bound by a `let`. `@y` stops Lean inserting implicit arguments.
fn wrapper(original: &str) -> String {
    format!("let y := ({original}); @y")
}

/// `floor.json`: the template, the floor's regions and every wrapped site.
#[derive(Serialize)]
struct Floor<'a> {
    template: String,
    /// Regions beyond the seeds that accepted wrappers reach.
    regions: &'a BTreeSet<u32>,
    /// Sites whose wrapper the official kernel did not settle.
    incomplete_sites: usize,
    sites: Vec<FloorSite<'a>>,
}

/// The wrapper of one visited site, checked as a reply would be.
#[derive(Serialize)]
struct FloorSite<'a> {
    parent: &'a str,
    site: &'a Site,
    #[serde(flatten)]
    wrapper: Wrapper,
}

#[derive(Serialize)]
struct Wrapper {
    reply: String,
    disposition: Disposition,
    error: Option<String>,
    /// The SHA-256 of the wrapped export, saved in `inputs/`.
    mutant: Option<String>,
    checked: Option<Checked>,
}

impl Kernels {
    fn check_wrapper(
        &self,
        frontend: &mut Frontend,
        output: &Path,
        parent: &str,
        prepared: &Prepared,
    ) -> Result<Wrapper> {
        let reply = wrapper(&prepared.original);
        match edit(frontend, parent, &prepared.site, &reply) {
            Err((disposition, error)) => Ok(Wrapper {
                reply,
                disposition,
                error,
                mutant: None,
                checked: None,
            }),
            Ok(bytes) => {
                let hash = sha256(&bytes);
                fs::write(output.join("inputs").join(format!("{hash}.ndjson")), &bytes)?;
                let checked = self.check(&bytes, parent)?;
                Ok(Wrapper {
                    reply,
                    disposition: Disposition::Checked,
                    error: None,
                    mutant: Some(hash),
                    checked: Some(checked),
                })
            }
        }
    }
}

/// Checks the wrapper of every distinct visited site and writes `floor.json`.
/// The regions beyond `baseline` that accepted wrappers reach are the ones the
/// measure does not credit to replies at the same visits. A wrapper that the
/// official kernel rejects adds none, as a rejected reply would not. One that
/// it neither accepts with a complete profile nor rejects leaves the floor
/// incomplete at its site.
fn trivial_floor(
    attempts: &[Attempt],
    parents: &mut Parents,
    executor: &Kernels,
    output: &Path,
    baseline: &BTreeSet<u32>,
) -> Result<TrivialFloor> {
    let mut regions = BTreeSet::new();
    let mut incomplete_sites = 0;
    let mut visited = HashSet::new();
    let mut sites = Vec::new();
    for attempt in attempts {
        if !visited.insert((&attempt.parent, &attempt.site)) {
            continue;
        }
        let prepared = parents
            .entries
            .get(&attempt.parent)
            .and_then(|targets| targets.iter().flatten().find(|p| p.site == attempt.site))
            .ok_or("a visited site was not prepared")?;
        let wrapper =
            executor.check_wrapper(&mut parents.frontend, output, &attempt.parent, prepared)?;
        let settled = match &wrapper.checked {
            Some(checked) => {
                require_checker_setup(checked, "while checking the trivial floor")?;
                match (checked.official.verdict, &checked.coverage) {
                    (Verdict::Accepted, Some(profile)) if profile.complete => {
                        regions.extend(profile.regions.iter().filter(|r| !baseline.contains(*r)));
                        true
                    }
                    (verdict, _) => verdict == Verdict::Rejected,
                }
            }
            None => false,
        };
        incomplete_sites += usize::from(!settled);
        sites.push(FloorSite {
            parent: &attempt.parent,
            site: &attempt.site,
            wrapper,
        });
    }
    let floor = Floor {
        template: wrapper("orig"),
        regions: &regions,
        incomplete_sites,
        sites,
    };
    write_json(&output.join("floor.json"), &floor)?;
    Ok(TrivialFloor {
        regions,
        incomplete_sites,
    })
}

/// Creates the run's new output directory and its subdirectories.
fn create_run_dir(output: &Path) -> Result<()> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    for directory in ["inputs", "work"] {
        fs::create_dir(output.join(directory))?;
    }
    Ok(())
}

/// Checks a lead twice more, to see whether its verdicts repeat.
fn recheck<'a>(
    bytes: &[u8],
    attempts: &'a [Attempt],
    executor: &Kernels,
    leads: &mut Vec<Lead<'a>>,
) -> Result<()> {
    let mutant = sha256(bytes);
    let attempt = attempts
        .iter()
        .find(|attempt| attempt.mutant.as_deref() == Some(mutant.as_str()))
        .ok_or("a lead has no attempt")?;
    let checked = attempt
        .checked
        .as_ref()
        .ok_or("a lead has no checker results")?;
    let index = leads.len();
    leads.push(Lead {
        request: attempt.request,
        mutant,
        checked,
        repeats: Vec::new(),
        reproduced: false,
    });
    let lead = &mut leads[index];
    for number in 1..=2 {
        let repeat = executor.check(bytes, &attempt.parent)?;
        let setup = require_checker_setup(
            &repeat,
            format_args!("on repeat {number} of request {}", attempt.request),
        );
        lead.repeats.push(repeat);
        setup?;
    }
    lead.reproduced = lead
        .repeats
        .iter()
        .all(|r| r.verdicts().eq(checked.verdicts()));
    Ok(())
}

/// Fills `row` of `calibration.json` with `step`, then logs it, with the error
/// if `step` failed, so that the log shows how far each input got.
fn logged<T>(
    log: &mut Vec<Value>,
    mut row: Value,
    step: impl FnOnce(&mut Value) -> Result<T>,
) -> Result<T> {
    let result = step(&mut row);
    if let Err(error) = &result {
        row["error"] = json!(error.to_string());
    }
    log.push(row);
    result
}

/// Require rejection of the negative controls and a parse error on a broken row.
fn validate_checkers(
    fixtures: &[Source],
    frontend: &mut Frontend,
    checkers: &Checkers,
    work: &Path,
    controls: &mut Vec<Value>,
) -> Result<()> {
    let mut sound = true;
    let all = checkers.comparisons();
    let mut malformed = None;
    for fixture in fixtures {
        let row = json!({"name": fixture.name, "source_sha256": fixture.sha256, "checked": null});
        let export = logged(controls, row, |row| {
            let export = frontend.export(fixture)?;
            row["sha256"] = json!(export.sha256);
            let checked = checkers.check(&export.bytes, work, &all)?;
            row["checked"] = json!(checked);
            require_checker_setup(&checked, format_args!("on control {}", fixture.name))?;
            sound &= checked
                .verdicts()
                .all(|(_, v)| matches!(v, Verdict::Rejected | Verdict::Panic));
            Ok(export)
        })?;
        // A valid header followed by a broken row must be a parse error everywhere.
        if malformed.is_none() {
            let header = export
                .bytes
                .split(|byte| *byte == b'\n')
                .next()
                .unwrap_or_default();
            malformed = Some([header, b"\n{\n".as_slice()].concat());
        }
    }
    let malformed = malformed.ok_or("missing rejection controls")?;
    let row = json!({"name": "malformed", "sha256": sha256(&malformed), "checked": null});
    logged(controls, row, |row| {
        let checked = checkers.check(&malformed, work, &all)?;
        row["checked"] = json!(checked);
        require_checker_setup(&checked, "on the malformed control")?;
        sound &= checked.verdicts().all(|(_, v)| v == Verdict::ParseError);
        Ok(())
    })?;
    if !sound {
        return Err("an oracle control was not refused as expected; see calibration.json".into());
    }
    Ok(())
}

/// The comparison checkers that accepted each corpus entry, by SHA-256: the
/// ones that check the entry's mutants.
type Compared = HashMap<String, BTreeSet<Comparison>>;

/// Admit the first copy of each editable export that the official kernel
/// accepts, whatever the comparison checkers say. Those that accept it too
/// check its mutants.
fn calibrate_seeds(
    candidates: Vec<Source>,
    checkers: &Checkers,
    output: &Path,
    log: &mut Vec<Value>,
    parents: &mut Parents,
    compared: &mut Compared,
) -> Result<(Vec<AdmittedSeed>, BTreeSet<u32>)> {
    let work = output.join("work");
    let all = checkers.comparisons();
    let mut seen = HashSet::new();
    let (mut corpus, mut baseline) = (Vec::new(), BTreeSet::new());
    for source in candidates {
        let row = json!({
            "name": source.name, "source_sha256": source.sha256, "checked": null, "admitted": false,
        });
        let admitted = logged(log, row, |row| {
            let seed = parents.frontend.export(&source)?;
            row["sha256"] = json!(seed.sha256);
            if !seen.insert(seed.sha256.clone()) {
                row["skipped"] = json!({"reason": "duplicate"});
                return Ok(None);
            }
            let checked = checkers.check(&seed.bytes, &work, &all)?;
            row["checked"] = json!(checked);
            require_checker_setup(&checked, format_args!("on seed {}", source.name))?;
            if checked.official.verdict != Verdict::Accepted {
                return Ok(None);
            }
            let sites = parents.frontend.inspect()?;
            row["targets"] = json!(sites.targets);
            row["sites"] = json!(sites.sites);
            let eligible = parents.admit(&seed.sha256, sites.eligible)?;
            row["eligible_targets"] = json!(eligible.targets);
            row["eligible_sites"] = json!(eligible.sites);
            if eligible.sites == 0 {
                row["skipped"] = json!({"reason": "no_eligible_sites"});
                return Ok(None);
            }
            row["admitted"] = json!(true);
            Ok(Some((seed, checked)))
        })?;
        let Some((seed, checked)) = admitted else {
            continue;
        };
        compared.insert(seed.sha256.clone(), checked.accepted_by());
        if let Some(coverage) = checked.coverage {
            baseline.extend(coverage.regions);
        }
        fs::write(
            output.join(format!("inputs/{}.ndjson", seed.sha256)),
            &seed.bytes,
        )?;
        corpus.push(AdmittedSeed {
            name: source.name,
            export: seed,
        });
    }
    eprintln!(
        "Seed calibration ({} selected, {} admitted)",
        log.len(),
        corpus.len()
    );
    if corpus.is_empty() {
        return Err(
            "no seed has a site and is accepted by the official kernel, see calibration.json"
                .into(),
        );
    }
    Ok((corpus, baseline))
}

fn require_checker_setup(checked: &Checked, context: impl Display) -> Result<()> {
    if let Some((name, _)) = checked.verdicts().find(|(_, v)| *v == Verdict::SetupError) {
        return Err(format!("{name} setup error {context}").into());
    }
    Ok(())
}

fn write_json(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<()> {
    Ok(fs::write(path, serde_json::to_vec_pretty(value)?)?)
}

pub(crate) fn failure(error: impl ToString) -> Error {
    Error::unknown(error.to_string())
}

/// Runs the configured checkers on each input.
struct Kernels {
    checkers: Checkers,
    work: PathBuf,
    compared: Rc<RefCell<Compared>>,
}

struct KernelExecutor {
    kernels: Kernels,
    journal: Rc<RefCell<Journal>>,
    observers: (Verdicts, ()),
}

impl Kernels {
    /// Checks a mutant of the corpus entry `parent` with the official kernel
    /// and the comparison checkers that accepted the parent.
    fn check(&self, export: &[u8], parent: &str) -> Result<Checked> {
        let compared = self.compared.borrow();
        let comparisons = compared
            .get(parent)
            .ok_or("a parent is not in the corpus")?;
        self.checkers.check(export, &self.work, comparisons)
    }
}

impl HasObservers for KernelExecutor {
    type Observers = (Verdicts, ());

    fn observers(&self) -> RefIndexable<&Self::Observers, Self::Observers> {
        RefIndexable::from(&self.observers)
    }

    fn observers_mut(&mut self) -> RefIndexable<&mut Self::Observers, Self::Observers> {
        RefIndexable::from(&mut self.observers)
    }
}

impl<EM, S: HasExecutions, Z> Executor<EM, BytesInput, S, Z> for KernelExecutor {
    fn run_target(
        &mut self,
        _fuzzer: &mut Z,
        state: &mut S,
        _manager: &mut EM,
        input: &BytesInput,
    ) -> std::result::Result<ExitKind, Error> {
        *state.executions_mut() += 1;
        let parent = self.journal.borrow().pending_parent().map(str::to_owned);
        let parent = parent.ok_or_else(|| Error::illegal_state("a mutant has no request"))?;
        let checked = self
            .kernels
            .check(input.as_ref(), &parent)
            .map_err(failure)?;
        self.journal.borrow_mut().checked(&checked);
        require_checker_setup(&checked, "while checking a mutant").map_err(failure)?;
        let exit = if checked.verdicts().any(|(_, v)| v == Verdict::Timeout) {
            ExitKind::Timeout
        } else if checked.verdicts().any(|(_, v)| v == Verdict::Signal) {
            ExitKind::Crash
        } else {
            ExitKind::Ok
        };
        self.observers.0.0 = Some(checked);
        Ok(exit)
    }
}

/// The verdicts of the latest execution, for the feedbacks.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Verdicts(Option<Checked>);

impl Named for Verdicts {
    fn name(&self) -> &Cow<'static, str> {
        static NAME: Cow<'static, str> = Cow::Borrowed("verdicts");
        &NAME
    }
}

impl<I, S> Observer<I, S> for Verdicts {
    fn pre_exec(&mut self, _state: &mut S, _input: &I) -> std::result::Result<(), Error> {
        self.0 = None;
        Ok(())
    }
}

/// Judges an execution by its verdicts, for corpus admission or objectives.
type Decision = dyn FnMut(&Checked, &BytesInput) -> Result<bool>;
struct Judge {
    name: Cow<'static, str>,
    test: Box<Decision>,
}

impl<S> StateInitializer<S> for Judge {}

impl Named for Judge {
    fn name(&self) -> &Cow<'static, str> {
        &self.name
    }
}

impl<EM, S> Feedback<EM, BytesInput, (Verdicts, ()), S> for Judge {
    fn is_interesting(
        &mut self,
        _state: &mut S,
        _manager: &mut EM,
        input: &BytesInput,
        observers: &(Verdicts, ()),
        _exit_kind: &ExitKind,
    ) -> std::result::Result<bool, Error> {
        match &observers.0.0 {
            Some(checked) => (self.test)(checked, input).map_err(failure),
            None => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_evenly_spaced_and_distinct() {
        assert!(sample_indices(8, 3).eq([0, 2, 5]));
        assert!(sample_indices(4, 1).eq([0]));
        assert!(sample_indices(3, usize::MAX).eq([0, 1, 2]));
        assert!(sample_indices(0, 3).next().is_none());
        assert!(sample_indices(3, 0).next().is_none());
    }
}
