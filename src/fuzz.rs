//! LibAFL schedules one model request per visit. Feedback admits new parents,
//! while the objective collects checker disagreements and unexplained outcomes.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Display,
    fs,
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
    export::Graph,
    lean::{Export, Frontend},
    model::{Counts, Parents},
    mutator::{Attempt, Disposition, Journal, Local, write_back},
    ollama::{Ollama, Reply, Sampling},
    seed::{self, Source},
    sha256,
    summary::{Known, Lead, Summary},
    typing::{Site, targets},
};

/// Campaign settings serialized into `run.json`. The run directory is implicit
/// and the tool paths are recorded with the corresponding binary hashes.
#[derive(Serialize)]
pub struct Config {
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
    /// The deadline for each checker process.
    #[serde(rename = "checker_timeout_ms", serialize_with = "milliseconds")]
    pub timeout: Duration,
}

fn milliseconds<S: Serializer>(
    value: &Duration,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_u128(value.as_millis())
}

#[derive(Serialize)]
struct RunRecord<'a> {
    schema_version: u32,
    #[serde(flatten)]
    config: &'a Config,
    seed_revision: Option<&'a str>,
    control_revision: Option<&'a str>,
    model_digest: &'a str,
    frontend: Value,
    checkers: &'a Checkers,
    coverage: Tools,
    version: &'static str,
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
    let candidates = seed::load(&config.seeds, &config.group)?;
    let controls = seed::load(&config.controls, "")?;
    let checkers = Checkers::new(
        &config.lean,
        &config.comparisons,
        &config.llvm,
        config.timeout,
    )?;
    let initial_digest = digest()?;

    let mut parents = Parents {
        frontend: Frontend::new(&config.lean, Duration::from_secs(60))?,
        entries: Default::default(),
    };
    let output = &config.output;
    let record = RunRecord {
        schema_version: 3,
        config,
        seed_revision: candidates.revision.as_deref(),
        control_revision: controls.revision.as_deref(),
        model_digest: &initial_digest,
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

    let mut covered = config.grow.then(|| baseline.clone());
    let parents = Rc::new(RefCell::new(parents));
    let admission = parents.clone();
    let prepared = parents.clone();
    let compared = Rc::new(RefCell::new(compared));
    let admitted = compared.clone();
    let journal = Rc::new(RefCell::new(Journal::create(
        &output.join("attempts.jsonl"),
    )?));
    let current = journal.clone();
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
            let mut graph = Graph::parse(input.as_ref())?;
            let mut parents = admission.borrow_mut();
            let journal = current.borrow();
            let parent = journal
                .pending_parent()
                .ok_or("missing parent for admission")?;
            let roots = parents
                .entries
                .get(parent)
                .ok_or("unknown parent for admission")?
                .roots
                .clone();
            let targets = targets(&mut graph, &roots)?;
            let hash = sha256(input.as_ref());
            let eligible = parents.prepare(hash.clone(), roots, graph, targets)?;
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
    for seed in seeds {
        seen.insert(seed.sha256);
        let id = state
            .corpus_mut()
            .add(Testcase::new(BytesInput::new(seed.bytes)))?;
        Scheduler::<BytesInput, _>::on_add(&mut scheduler, &mut state, id)?;
    }
    let mut fuzzer = StdFuzzer::new(scheduler, feedback, objective);

    let mut executor = Kernels {
        checkers,
        work,
        journal: journal.clone(),
        compared,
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
        recheck(bytes.as_ref(), journal.attempts(), &executor, &mut leads)
    });
    write_json(&output.join("leads.json"), &leads)?;
    rechecks?;
    let mut exports = HashMap::new();
    for id in state.corpus().ids() {
        let input = state.corpus().cloned_input_for_id(id)?;
        exports.insert(sha256(input.as_ref()), input.as_ref().to_vec());
    }
    let floor = trivial_floor(
        journal.attempts(),
        &mut prepared.borrow_mut(),
        &exports,
        &executor,
        output,
        &baseline,
    )?;
    fs::remove_dir_all(&executor.work)?;

    let model_unchanged = digest().map(|final_digest| final_digest == initial_digest);
    let known = Known {
        seeds: &baseline,
        floor: &floor,
    };
    let summary = Summary::new(
        journal.attempts(),
        &known,
        executor.checkers.profiler.regions(),
        &leads,
        state.corpus().count(),
        model_unchanged.as_ref().ok().copied(),
        started.elapsed().as_secs_f64(),
    );
    write_json(&output.join("summary.json"), &summary)?;
    model_unchanged.map_err(|error| format!("could not read the final model digest: {error}"))?;
    Ok(summary)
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
    sites: Vec<FloorSite<'a>>,
}

/// The wrapper of one visited site, checked as a reply would be.
#[derive(Serialize)]
struct FloorSite<'a> {
    parent: &'a str,
    site: &'a Site,
    reply: String,
    disposition: Disposition,
    error: Option<String>,
    /// The SHA-256 of the wrapped export, saved in `inputs/`.
    mutant: Option<String>,
    checked: Option<Checked>,
}

/// Checks the wrapper of every distinct visited site and writes `floor.json`.
/// Returns the regions beyond `baseline` that accepted wrappers reach, which
/// the measure does not credit to replies at the same visits.
fn trivial_floor(
    attempts: &[Attempt],
    parents: &mut Parents,
    exports: &HashMap<String, Vec<u8>>,
    executor: &Kernels,
    output: &Path,
    baseline: &BTreeSet<u32>,
) -> Result<BTreeSet<u32>> {
    let mut regions = BTreeSet::new();
    let mut sites: Vec<FloorSite> = Vec::new();
    for attempt in attempts {
        if sites
            .iter()
            .any(|done| done.parent == attempt.parent && *done.site == attempt.site)
        {
            continue;
        }
        let parent = exports
            .get(&attempt.parent)
            .ok_or("a visited parent is missing from the corpus")?;
        let original = &parents
            .entries
            .get(&attempt.parent)
            .and_then(|parent| {
                parent
                    .targets
                    .iter()
                    .find(|sites| sites[0].site.declaration == attempt.site.declaration)
            })
            .and_then(|sites| sites.iter().find(|p| p.site == attempt.site))
            .ok_or("a visited site was not prepared")?
            .original;
        let mut site = FloorSite {
            parent: &attempt.parent,
            site: &attempt.site,
            reply: wrapper(original),
            disposition: Disposition::Checked,
            error: None,
            mutant: None,
            checked: None,
        };
        match parents
            .frontend
            .read_for_edit(parent, &attempt.site, &site.reply)
        {
            Err(error) => {
                site.disposition = Disposition::unread(&*error);
                site.error = Some(error.to_string());
            }
            Ok((graph, term)) => match write_back(graph, &term, &attempt.site)? {
                Err(refused) => {
                    site.disposition = refused.disposition;
                    site.error = refused.error;
                }
                Ok(bytes) => {
                    let hash = sha256(&bytes);
                    fs::write(output.join("inputs").join(format!("{hash}.ndjson")), &bytes)?;
                    let checked = executor.check(&bytes, &attempt.parent)?;
                    require_checker_setup(&checked, "while checking the trivial floor")?;
                    if checked.official.verdict == Verdict::Accepted
                        && let Some(profile) = checked.coverage.as_ref().filter(|p| p.complete)
                    {
                        regions.extend(profile.regions.iter().filter(|r| !baseline.contains(*r)));
                    }
                    site.mutant = Some(hash);
                    site.checked = Some(checked);
                }
            },
        }
        sites.push(site);
    }
    let floor = Floor {
        template: wrapper("orig"),
        regions: &regions,
        sites,
    };
    write_json(&output.join("floor.json"), &floor)?;
    Ok(regions)
}

/// Creates the run's new output directory and its subdirectories.
fn create_run_dir(output: &Path) -> Result<()> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    for directory in ["inputs", "prompts", "work"] {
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

/// Include the source identity in the calibration log even when the frontend
/// fails before there are any bytes to send to a checker.
fn export_source(frontend: &mut Frontend, source: &Source, log: &mut Vec<Value>) -> Result<Export> {
    frontend.export(source).inspect_err(|error| {
        log.push(json!({
            "name": source.name,
            "source_sha256": source.sha256,
            "frontend_error": error.to_string(),
            "checked": null,
        }));
    })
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
        let export = export_source(frontend, fixture, controls)?;
        let checked = checkers.check(&export.bytes, work, &all)?;
        sound &= checked
            .verdicts()
            .all(|(_, v)| matches!(v, Verdict::Rejected | Verdict::Panic));
        controls.push(json!({
            "name": fixture.name,
            "source_sha256": fixture.sha256,
            "sha256": export.sha256,
            "checked": checked,
        }));
        require_checker_setup(&checked, format_args!("on control {}", fixture.name))?;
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
    let checked = checkers.check(&malformed, work, &all)?;
    sound &= checked.verdicts().all(|(_, v)| v == Verdict::ParseError);
    controls.push(json!({"name": "malformed", "sha256": sha256(&malformed), "checked": checked}));
    require_checker_setup(&checked, "on the malformed control")?;
    if !sound {
        return Err("an oracle control was not refused as expected; see calibration.json".into());
    }
    Ok(())
}

/// Why a candidate was skipped before or after checking.
#[derive(Serialize)]
#[serde(tag = "reason", content = "detail", rename_all = "snake_case")]
enum Skipped {
    Duplicate,
    ParseError(String),
    NoValueDeclaration,
    TraversalError(String),
    NoFaithfulSites,
}

fn inspect_seed(
    seed: &Export,
    seen: &mut HashSet<String>,
) -> std::result::Result<(Graph, Vec<Vec<Site>>), Skipped> {
    if !seen.insert(seed.sha256.clone()) {
        return Err(Skipped::Duplicate);
    }
    let mut graph = Graph::editable(&seed.bytes)
        .map_err(|e| Skipped::ParseError(e.to_string()))?
        .ok_or(Skipped::NoValueDeclaration)?;
    let targets =
        targets(&mut graph, &seed.roots).map_err(|e| Skipped::TraversalError(e.to_string()))?;
    if targets.is_empty() {
        return Err(Skipped::NoValueDeclaration);
    }
    Ok((graph, targets))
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
) -> Result<(Vec<Export>, BTreeSet<u32>)> {
    let work = output.join("work");
    let all = checkers.comparisons();
    let mut seen = HashSet::new();
    let (mut corpus, mut baseline) = (Vec::new(), BTreeSet::new());
    for source in candidates {
        let seed = export_source(&mut parents.frontend, &source, log)?;
        let mut eligible = None;
        let (declarations, walked, checked, skipped) = match inspect_seed(&seed, &mut seen) {
            Ok((graph, targets)) => {
                let declarations = targets.len();
                let counts = Counts::of(&targets);
                let checked = checkers.check(&seed.bytes, &work, &all)?;
                // A setup error stops the run below, so it admits nothing.
                let set_up = checked.verdicts().all(|(_, v)| v != Verdict::SetupError);
                if set_up && checked.official.verdict == Verdict::Accepted {
                    eligible = Some(parents.prepare(
                        seed.sha256.clone(),
                        Rc::new(seed.roots.clone()),
                        graph,
                        targets,
                    )?);
                }
                let skipped = eligible
                    .is_some_and(|n| n.sites == 0)
                    .then_some(Skipped::NoFaithfulSites);
                (Some(declarations), counts, Some(checked), skipped)
            }
            Err(reason) => (None, Counts::default(), None, Some(reason)),
        };
        let admitted = eligible.is_some_and(|n| n.sites > 0);
        log.push(json!({
            "name": source.name,
            "source_sha256": source.sha256,
            "sha256": seed.sha256,
            "value_declarations": declarations,
            "targets": walked.targets,
            "eligible_targets": eligible.map(|n| n.targets),
            "sites": walked.sites,
            "eligible_sites": eligible.map(|n| n.sites),
            "skipped": skipped,
            "checked": checked,
            "admitted": admitted,
        }));
        let Some(checked) = checked else { continue };
        require_checker_setup(&checked, format_args!("on seed {}", source.name))?;
        if admitted {
            compared.insert(seed.sha256.clone(), checked.accepted_by());
            if let Some(coverage) = checked.coverage {
                baseline.extend(coverage.regions);
            }
            fs::write(
                output.join(format!("inputs/{}.ndjson", seed.sha256)),
                &seed.bytes,
            )?;
            corpus.push(seed);
        }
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
    journal: Rc<RefCell<Journal>>,
    compared: Rc<RefCell<Compared>>,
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

impl HasObservers for Kernels {
    type Observers = (Verdicts, ());

    fn observers(&self) -> RefIndexable<&Self::Observers, Self::Observers> {
        RefIndexable::from(&self.observers)
    }

    fn observers_mut(&mut self) -> RefIndexable<&mut Self::Observers, Self::Observers> {
        RefIndexable::from(&mut self.observers)
    }
}

impl<EM, S: HasExecutions, Z> Executor<EM, BytesInput, S, Z> for Kernels {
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
        let checked = self.check(input.as_ref(), &parent).map_err(failure)?;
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
