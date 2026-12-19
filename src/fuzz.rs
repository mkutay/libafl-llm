//! The LibAFL fuzzing loop.
//!
//! Each iteration takes the next corpus entry, picks one of its sites and an
//! intent, asks the model for one replacement and checks a new export with the
//! configured checkers, recording the official kernel's region coverage. When the
//! corpus grows, exports that every checker accepts and that reach a kernel
//! region no corpus entry reached join it. Acceptance disagreements and
//! unexplained outcomes are objectives ("leads") and are checked twice more
//! at the end. Every request is one line of `attempts.jsonl`.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashSet},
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
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Result,
    arms::{Arm, Intent},
    canonical,
    checkers::{Checked, Checkers, Comparison, Verdict},
    coverage::Tools,
    export::Graph,
    lean::Frontend,
    model::Parents,
    mutator::{Attempt, Journal, Local},
    ollama::{Ollama, Reply, Sampling},
    seed::{self, Seed},
    sha256,
    summary::{Lead, Summary},
    typing::{Site, sites},
};

pub struct Config {
    /// Directory or manifest of candidate exports.
    pub seeds: PathBuf,
    /// Select candidate names starting with this prefix.
    pub group: String,
    /// Independent exports that every checker must refuse.
    pub controls: PathBuf,
    /// `lean` from a `KERNEL_COVERAGE` build; see [`crate::checkers::LEAN_REVISION`].
    pub lean: PathBuf,
    /// Executables to compare with the official kernel.
    pub comparisons: BTreeMap<Comparison, PathBuf>,
    /// The directory of the `llvm-profdata` and `llvm-cov` that match the
    /// Clang that built Lean.
    pub llvm: PathBuf,
    /// A new directory for the run.
    pub output: PathBuf,
    pub arm: Arm,
    /// The intents that requests draw from uniformly; a repeated intent is
    /// drawn more often.
    pub intents: Vec<Intent>,
    /// The number of model requests.
    pub requests: NonZeroU64,
    pub seed: u64,
    /// Whether accepted mutants that reach new kernel regions join the corpus.
    /// Without growth, every arm with the same seed mutates the same parents
    /// at the same sites with the same intents.
    pub grow: bool,
    pub model: String,
    /// The Ollama server's `host:port`.
    pub ollama: String,
    /// The deadline for each Ollama request.
    pub model_timeout: Duration,
    pub sampling: Sampling,
    /// The deadline for each checker process.
    pub timeout: Duration,
}

/// `run.json`: the configuration and every program the run used.
#[derive(Serialize)]
struct RunRecord<'a> {
    schema_version: u32,
    arm: Arm,
    intents: &'a [Intent],
    requests: NonZeroU64,
    seed: u64,
    grow: bool,
    seeds: &'a Path,
    seed_revision: Option<&'a str>,
    group: &'a str,
    controls: &'a Path,
    control_revision: Option<&'a str>,
    model: &'a str,
    model_digest: &'a str,
    ollama: &'a str,
    model_timeout_ms: u128,
    sampling: Sampling,
    frontend: Value,
    checkers: &'a Checkers,
    coverage: Tools,
    checker_timeout_ms: u128,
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

    let frontend_timeout = Duration::from_secs(60);
    let mut parents = Parents {
        frontend: Frontend::new(&config.lean, frontend_timeout)?,
        sites: Default::default(),
    };
    let output = &config.output;
    let record = RunRecord {
        schema_version: 3,
        frontend: json!({
            "binary":crate::checkers::Binary::of(&canonical(&config.lean)?)?,
            "source_sha256":sha256(include_bytes!("Bridge.lean")),
            "timeout_ms":frontend_timeout.as_millis(),
        }),
        arm: config.arm,
        intents: &config.intents,
        requests: config.requests,
        seed: config.seed,
        grow: config.grow,
        seeds: &config.seeds,
        seed_revision: candidates.revision.as_deref(),
        group: &config.group,
        controls: &config.controls,
        control_revision: controls.revision.as_deref(),
        model: &config.model,
        model_digest: &initial_digest,
        ollama: &config.ollama,
        model_timeout_ms: config.model_timeout.as_millis(),
        sampling: config.sampling,
        checkers: &checkers,
        coverage: checkers.profiler.describe()?,
        checker_timeout_ms: config.timeout.as_millis(),
        version: env!("CARGO_PKG_VERSION"),
    };
    create_run_dir(output)?;
    write_json(&output.join("run.json"), &record)?;

    let work = output.join("work");
    let (mut seed_log, mut control_log) = (Vec::new(), Vec::new());
    let calibration = validate_checkers(&controls.entries, &checkers, &work, &mut control_log)
        .and_then(|()| {
            calibrate_seeds(
                candidates.entries,
                &checkers,
                output,
                &mut seed_log,
                &mut parents,
            )
        });
    // Keep the diagnostics even when validation fails or no seeds qualify.
    write_json(
        &output.join("calibration.json"),
        &BTreeMap::from([("seeds", seed_log), ("controls", control_log)]),
    )?;
    write_json(&output.join("regions.json"), checkers.profiler.regions())?;
    let (seeds, baseline) = calibration?;

    // Accepted mutants that reach new kernel regions join the corpus; leads are solutions.
    let (grow, mut covered) = (config.grow, baseline.clone());
    let parents = Rc::new(RefCell::new(parents));
    let admission = parents.clone();
    let mut feedback = Judge {
        name: Cow::Borrowed("accepted_new_regions"),
        test: Box::new(move |checked, input| {
            if !grow || !checked.accepted() {
                return Ok(false);
            }
            let Some(profile) = &checked.coverage else {
                return Ok(false);
            };
            if !profile.complete || profile.regions.iter().all(|id| covered.contains(id)) {
                return Ok(false);
            }
            let graph = Graph::parse(input.as_ref())?;
            let sites = sites(&graph)?;
            let hash = sha256(input.as_ref());
            if admission.borrow_mut().prepare(hash, &graph, sites)? == 0 {
                return Ok(false);
            }
            covered.extend(&profile.regions);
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

    let journal = Rc::new(RefCell::new(Journal::create(
        &output.join("attempts.jsonl"),
    )?));
    let mut executor = Kernels {
        checkers,
        work,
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
        recheck(bytes.as_ref(), journal.attempts(), &executor, &mut leads)
    });
    write_json(&output.join("leads.json"), &leads)?;
    rechecks?;
    fs::remove_dir_all(&executor.work)?;

    let model_unchanged = digest().map(|final_digest| final_digest == initial_digest);
    let summary = Summary::new(
        journal.attempts(),
        &baseline,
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
        let repeat = executor.checkers.check(bytes, &executor.work)?;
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

/// Require rejection of the negative controls and a parse error on a broken row.
fn validate_checkers(
    fixtures: &[Seed],
    checkers: &Checkers,
    work: &Path,
    controls: &mut Vec<Value>,
) -> Result<()> {
    let mut sound = true;
    for fixture in fixtures {
        let checked = checkers.check(&fixture.bytes, work)?;
        sound &= checked
            .verdicts()
            .all(|(_, v)| matches!(v, Verdict::Rejected | Verdict::Panic));
        controls.push(json!({"name": fixture.name, "sha256": fixture.sha256, "checked": checked}));
        require_checker_setup(&checked, format_args!("on control {}", fixture.name))?;
    }
    // A valid header followed by a broken row must be a parse error everywhere.
    let header = fixtures
        .first()
        .ok_or("missing rejection controls")?
        .bytes
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let malformed = [header, b"\n{\n".as_slice()].concat();
    let checked = checkers.check(&malformed, work)?;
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
    UnsupportedDeclaration,
    TraversalError(String),
    NoSites,
    NoFaithfulSites,
}

fn inspect_seed(
    seed: &Seed,
    seen: &mut HashSet<String>,
) -> std::result::Result<(Graph, Vec<Site>), Skipped> {
    if !seen.insert(seed.sha256.clone()) {
        return Err(Skipped::Duplicate);
    }
    let graph = Graph::editable(&seed.bytes)
        .map_err(|e| Skipped::ParseError(e.to_string()))?
        .ok_or(Skipped::UnsupportedDeclaration)?;
    let sites = sites(&graph).map_err(|e| Skipped::TraversalError(e.to_string()))?;
    if sites.is_empty() {
        return Err(Skipped::NoSites);
    }
    Ok((graph, sites))
}

/// Admit the first copy of each editable export accepted by all checkers.
fn calibrate_seeds(
    candidates: Vec<Seed>,
    checkers: &Checkers,
    output: &Path,
    log: &mut Vec<Value>,
    parents: &mut Parents,
) -> Result<(Vec<Seed>, BTreeSet<u32>)> {
    let work = output.join("work");
    let mut seen = HashSet::new();
    let (mut corpus, mut baseline) = (Vec::new(), BTreeSet::new());
    for seed in candidates {
        let mut eligible = None;
        let (sites, checked, skipped) = match inspect_seed(&seed, &mut seen) {
            Ok((graph, sites)) => {
                let count = sites.len();
                let checked = checkers.check(&seed.bytes, &work)?;
                if checked.accepted() {
                    eligible = Some(parents.prepare(seed.sha256.clone(), &graph, sites)?);
                }
                let skipped = (eligible == Some(0)).then_some(Skipped::NoFaithfulSites);
                (count, Some(checked), skipped)
            }
            Err(reason) => (0, None, Some(reason)),
        };
        let admitted = eligible.is_some_and(|n| n > 0);
        log.push(json!({
            "name": seed.name,
            "sha256": seed.sha256,
            "sites": sites,
            "eligible_sites": eligible,
            "skipped": skipped,
            "checked": checked,
            "admitted": admitted,
        }));
        let Some(checked) = checked else { continue };
        require_checker_setup(&checked, format_args!("on seed {}", seed.name))?;
        if admitted {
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
            "no seed has a site and is accepted by every checker, see calibration.json".into(),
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
    observers: (Verdicts, ()),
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
        let checked = self
            .checkers
            .check(input.as_ref(), &self.work)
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
