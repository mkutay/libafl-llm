//! The LibAFL fuzzing loop.
//!
//! Each iteration takes the next corpus entry, picks one of its sites, asks
//! the arm for one replacement and checks a new export with all three
//! checkers, recording the official kernel's region coverage. When the corpus
//! grows, exports that every checker accepts and that reach a kernel region
//! no corpus entry reached join it. Acceptance disagreements and unexplained
//! outcomes are objectives ("leads") and are checked twice more at the end.
//! Every request is one line of `attempts.jsonl`.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    rc::Rc,
    str::FromStr,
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
    arena::Arena,
    checkers::{Checked, Checkers, Verdict},
    coverage::{self, Region},
    export::Graph,
    mutator::{Attempt, Intent, Journal, Local},
    ollama::{self, Ollama},
    sha256,
};

/// Arena tutorial exports that every checker must refuse; they test the oracle.
const CONTROLS: [&str; 6] = [
    "tutorial/002_badDef",
    "tutorial/009_forallSortBad",
    "tutorial/010_nonTypeType",
    "tutorial/012_nonPropThm",
    "tutorial/014_selfProof",
    "tutorial/019_tut06_bad01",
];
/// How long one model request may take.
const MODEL_TIMEOUT: Duration = Duration::from_secs(300);

/// How replacements are proposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arm {
    /// Random replacements, without a model.
    Random,
    /// A mechanical edit of the request's intent, without a model.
    Structured,
    /// The model sees the original subterm.
    Minimal,
    /// The model also sees the expected type, the binders in scope and the
    /// types of the constants used.
    Typed,
}

impl FromStr for Arm {
    type Err = String;

    fn from_str(text: &str) -> std::result::Result<Self, String> {
        match text {
            "random" => Ok(Self::Random),
            "structured" => Ok(Self::Structured),
            "minimal" => Ok(Self::Minimal),
            "typed" => Ok(Self::Typed),
            _ => Err(format!(
                "unknown arm {text}; use random, structured, minimal or typed"
            )),
        }
    }
}

pub struct Config {
    pub corpus: PathBuf,
    /// Seeds are the Arena seed candidates whose names start with this.
    pub group: String,
    /// `lean` from a `KERNEL_COVERAGE` build; see [`crate::checkers::LEAN_REVISION`].
    pub lean: PathBuf,
    pub nanoda: PathBuf,
    /// `con-leche` from the official Lean 4.36.0 release.
    pub con_leche: PathBuf,
    /// The directory of the `llvm-profdata` and `llvm-cov` that match the
    /// Clang that built Lean.
    pub llvm: PathBuf,
    /// A new directory for the run.
    pub output: PathBuf,
    pub arm: Arm,
    /// The intents that requests draw from uniformly.
    pub intents: Vec<Intent>,
    /// The number of requests: model calls, or replacements drawn without a model.
    pub requests: u64,
    pub seed: u64,
    /// Whether accepted mutants that reach new kernel regions join the corpus.
    /// Without growth, every arm with the same seed mutates the same parents
    /// at the same sites.
    pub grow: bool,
    pub model: String,
    /// The Ollama server's `host:port`.
    pub ollama: String,
    /// The deadline for each checker process.
    pub timeout: Duration,
}

/// Runs one campaign and returns its summary.
pub fn run(config: &Config) -> Result<Value> {
    if config.requests == 0 {
        return Err("the number of requests must be positive".into());
    }
    if config.intents.is_empty() {
        return Err("at least one intent is needed".into());
    }
    let started = Instant::now();
    let arena = Arena::open(&config.corpus)?;
    let checkers = Checkers::new(
        &config.lean,
        &config.nanoda,
        &config.con_leche,
        &config.llvm,
        config.timeout,
    )?;
    let ollama = matches!(config.arm, Arm::Minimal | Arm::Typed)
        .then(|| Ollama::new(&config.ollama, &config.model, MODEL_TIMEOUT));
    let digest = ollama.as_ref().map(Ollama::digest).transpose()?;

    let output = &config.output;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    for directory in ["inputs", "prompts", "work"] {
        fs::create_dir(output.join(directory))?;
    }
    write(
        &output.join("run.json"),
        &json!({
            "arm": config.arm,
            "intents": config.intents,
            "requests": config.requests,
            "seed": config.seed,
            "grow": config.grow,
            "group": config.group,
            "arena_revision": arena.revision,
            "model": ollama.is_some().then_some(&config.model),
            "model_digest": digest,
            "sampling": ollama.is_some().then(ollama::sampling),
            "checkers": checkers.binaries()?,
            "coverage": checkers.profiler.describe()?,
            "checker_timeout_ms": config.timeout.as_millis(),
            "version": env!("CARGO_PKG_VERSION"),
        }),
    )?;
    let (seeds, baseline) = calibrate(&arena, &config.group, &checkers, output)?;

    // Accepted mutants that reach new kernel regions join the corpus; leads are solutions.
    let (grow, mut covered) = (config.grow, baseline.clone());
    let mut feedback = Judge {
        name: Cow::Borrowed("accepted_new_regions"),
        test: Box::new(move |checked: &Checked| match &checked.coverage {
            Some(coverage) if grow && checked.accepted() => {
                let before = covered.len();
                covered.extend(&coverage.regions);
                covered.len() > before
            }
            _ => false,
        }),
    };
    let mut objective = Judge {
        name: Cow::Borrowed("lead"),
        test: Box::new(Checked::lead),
    };
    let mut state = StdState::new(
        StdRand::with_seed(config.seed),
        InMemoryCorpus::<BytesInput>::new(),
        InMemoryCorpus::<BytesInput>::new(),
        &mut feedback,
        &mut objective,
    )?;
    let mut scheduler = QueueScheduler::new();
    let seen = seeds.iter().map(|bytes| sha256(bytes)).collect();
    for bytes in seeds {
        let id = state
            .corpus_mut()
            .add(Testcase::new(BytesInput::new(bytes)))?;
        Scheduler::<BytesInput, _>::on_add(&mut scheduler, &mut state, id)?;
    }
    let mut fuzzer = StdFuzzer::new(scheduler, feedback, objective);

    let journal = Rc::new(RefCell::new(Journal::create(
        &output.join("attempts.jsonl"),
    )?));
    let mut executor = Kernels {
        checkers,
        work: output.join("work"),
        journal: journal.clone(),
        observers: (Verdicts::default(), ()),
    };
    let mutator = Local {
        arm: config.arm,
        ollama: ollama.clone(),
        output: output.clone(),
        journal: journal.clone(),
        seen,
        intents: config.intents.clone(),
    };
    // One iteration per stage run, so each corpus entry yields one request.
    let mut stages = tuple_list!(StdMutationalStage::with_max_iterations(
        mutator,
        NonZeroUsize::MIN
    ));
    let mut manager = NopEventManager::new();
    fuzzer.fuzz_loop_for(
        &mut stages,
        &mut executor,
        &mut state,
        &mut manager,
        config.requests,
    )?;

    // Check each lead twice more, to see whether its verdicts repeat.
    let journal = journal.borrow();
    let mut leads = Vec::new();
    for id in state.solutions().ids() {
        let bytes = state.solutions().cloned_input_for_id(id)?;
        let mutant = sha256(bytes.as_ref());
        let attempt = journal
            .attempts()
            .iter()
            .find(|attempt| attempt.mutant.as_deref() == Some(mutant.as_str()))
            .ok_or("a lead has no attempt")?;
        let repeats = [
            executor.checkers.check(bytes.as_ref(), &executor.work)?,
            executor.checkers.check(bytes.as_ref(), &executor.work)?,
        ];
        let first = attempt.checked.as_ref().map(|checked| checked.verdicts);
        let reproduced = repeats.iter().all(|r| Some(r.verdicts) == first);
        leads.push(json!({"request": attempt.request, "mutant": mutant, "checked": attempt.checked, "repeats": repeats, "reproduced": reproduced}));
    }
    write(&output.join("leads.json"), &leads)?;
    write(
        &output.join("regions.json"),
        executor.checkers.profiler.regions(),
    )?;
    fs::remove_dir_all(&executor.work)?;

    let catalog = executor.checkers.profiler.regions();
    let attempts: Vec<&Attempt> = journal.attempts().iter().collect();
    let mut summary = summarize(&attempts, &baseline, catalog);
    let mut intents = serde_json::Map::new();
    for intent in &config.intents {
        let subset: Vec<&Attempt> = attempts
            .iter()
            .copied()
            .filter(|attempt| attempt.intent == *intent)
            .collect();
        intents.insert(intent.to_string(), summarize(&subset, &baseline, catalog));
    }
    summary["intents"] = intents.into();
    summary["arm"] = json!(config.arm);
    summary["corpus"] = state.corpus().count().into();
    summary["leads"] = leads.len().into();
    summary["reproduced_leads"] = leads
        .iter()
        .filter(|lead| lead["reproduced"] == true)
        .count()
        .into();
    summary["model_unchanged"] =
        (ollama.as_ref().map(Ollama::digest).transpose()? == digest).into();
    summary["seconds"] = started.elapsed().as_secs_f64().into();
    write(&output.join("summary.json"), &summary)?;
    Ok(summary)
}

/// Checks the seeds and the oracle controls. Returns the seeds that have a
/// site and that every checker accepts, and the kernel regions they reach.
fn calibrate(
    arena: &Arena,
    group: &str,
    checkers: &Checkers,
    output: &Path,
) -> Result<(Vec<Vec<u8>>, BTreeSet<u32>)> {
    let work = output.join("work");
    let (mut seeds, mut corpus, mut baseline) = (Vec::new(), Vec::new(), BTreeSet::new());
    for seed in arena.seeds(group)? {
        let sites = Graph::parse(&seed.bytes).and_then(|graph| graph.sites());
        let sites = sites.map_or(0, |sites| sites.len());
        let checked = (sites > 0)
            .then(|| checkers.check(&seed.bytes, &work))
            .transpose()?;
        let admitted = checked.as_ref().is_some_and(Checked::accepted);
        let hash = sha256(&seed.bytes);
        seeds.push(json!({"name": seed.name, "sha256": hash, "sites": sites, "checked": checked, "admitted": admitted}));
        if admitted {
            let coverage = checked.as_ref().and_then(|c| c.coverage.as_ref());
            baseline.extend(coverage.into_iter().flat_map(|c| &c.regions));
            let input = output.join("inputs").join(format!("{hash}.ndjson"));
            fs::write(input, &seed.bytes)?;
            corpus.push(seed.bytes);
        }
    }

    let (mut controls, mut sound) = (Vec::new(), true);
    for name in CONTROLS {
        let checked = checkers.check(&arena.export(name)?.bytes, &work)?;
        sound &= checked
            .verdicts
            .iter()
            .all(|v| matches!(v, Verdict::Rejected | Verdict::CheckPanic));
        controls.push(json!({"name": name, "checked": checked}));
    }
    // A valid header followed by a broken row must be a parse error everywhere.
    let bytes = arena.export(CONTROLS[0])?.bytes;
    let header = bytes
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let checked = checkers.check(&[header, b"\n{\n".as_slice()].concat(), &work)?;
    sound &= checked.verdicts.iter().all(|v| *v == Verdict::ParseError);
    controls.push(json!({"name": "malformed", "checked": checked}));

    write(
        &output.join("calibration.json"),
        &json!({"seeds": seeds, "controls": controls}),
    )?;
    if corpus.is_empty() {
        let error = format!("no seed in {group:?} has a site and is accepted by every checker");
        return Err(error.into());
    }
    if !sound {
        return Err("an oracle control was not refused as expected; see calibration.json".into());
    }
    Ok((corpus, baseline))
}

/// Counts dispositions, verdicts, kernel errors, coverage, cost, tokens and
/// time.
///
/// Coverage counts regions beyond the seeds in two ways. New regions come
/// from runs that the official kernel accepted: edits that keep the value by
/// another route. New checking regions come from every completed run, without
/// the regions that only report a rejection: edits that nearly match or probe
/// a typing rule are rejected by design. Cost is the official kernel's region
/// executions in complete runs, which are deterministic, and the checker's time.
fn summarize(attempts: &[&Attempt], baseline: &BTreeSet<u32>, catalog: &[Region]) -> Value {
    let mut dispositions = BTreeMap::new();
    let mut verdicts = BTreeMap::new();
    let mut kernel_errors = BTreeMap::new();
    let (mut accepted, mut reached, mut partial) = (BTreeSet::new(), BTreeSet::new(), 0);
    let (mut official_seconds, mut executions, mut timeouts) = (Vec::new(), Vec::new(), 0);
    let (mut tokens, mut request_seconds, mut checker_seconds) = ([0; 2], 0.0, 0.0);
    for attempt in attempts {
        *dispositions.entry(attempt.disposition).or_insert(0) += 1;
        request_seconds += attempt.seconds;
        if let Some([prompt, output]) = attempt.tokens {
            tokens[0] += prompt;
            tokens[1] += output;
        }
        if let Some(checked) = &attempt.checked {
            let names = checked
                .verdicts
                .map(|verdict| format!("{verdict:?}"))
                .join("/");
            *verdicts.entry(names).or_insert(0) += 1;
            if let Some(error) = &checked.kernel_error {
                *kernel_errors.entry(error.clone()).or_insert(0) += 1;
            }
            checker_seconds += checked.seconds.iter().sum::<f64>();
            official_seconds.push(checked.seconds[0]);
            timeouts += usize::from(checked.verdicts[0] == Verdict::Timeout);
            match &checked.coverage {
                Some(coverage) if coverage.complete => {
                    executions.push(coverage.executions);
                    if checked.verdicts[0] == Verdict::Accepted {
                        accepted.extend(&coverage.regions);
                    }
                    reached.extend(&coverage.regions);
                }
                _ => partial += 1,
            }
        }
    }
    official_seconds.sort_by(f64::total_cmp);
    executions.sort_unstable();
    json!({
        "requests": attempts.len(),
        "dispositions": dispositions,
        "verdicts": verdicts,
        "kernel_errors": kernel_errors,
        "admitted": attempts.iter().filter(|attempt| attempt.admitted).count(),
        "coverage": {
            "kernel_regions": catalog.len(),
            "reporting_regions": catalog.iter().filter(|region| coverage::reports(region)).count(),
            "seed_regions": baseline.len(),
            "new_regions": accepted.difference(baseline).count(),
            "new_checking_regions": reached
                .difference(baseline)
                .filter(|r| !coverage::reports(&catalog[**r as usize]))
                .count(),
            "partial_runs": partial,
        },
        "cost": {
            "kernel_executions_median": executions.get(executions.len() / 2),
            "kernel_executions_max": executions.last(),
            "official_seconds_median": official_seconds.get(official_seconds.len() / 2),
            "official_seconds_max": official_seconds.last(),
            "official_timeouts": timeouts,
        },
        "prompt_tokens": tokens[0],
        "output_tokens": tokens[1],
        "request_seconds": request_seconds,
        "checker_seconds": checker_seconds,
    })
}

fn write(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<()> {
    Ok(fs::write(path, serde_json::to_vec_pretty(value)?)?)
}

pub(crate) fn failure(error: impl ToString) -> Error {
    Error::unknown(error.to_string())
}

/// Runs the three checkers on each input.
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
        let exit = if checked.verdicts.contains(&Verdict::Timeout) {
            ExitKind::Timeout
        } else if checked.verdicts.contains(&Verdict::Signal) {
            ExitKind::Crash
        } else {
            ExitKind::Ok
        };
        self.journal.borrow_mut().checked(&checked);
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
struct Judge {
    name: Cow<'static, str>,
    test: Box<dyn FnMut(&Checked) -> bool>,
}

impl<S> StateInitializer<S> for Judge {}

impl Named for Judge {
    fn name(&self) -> &Cow<'static, str> {
        &self.name
    }
}

impl<EM, I, S> Feedback<EM, I, (Verdicts, ()), S> for Judge {
    fn is_interesting(
        &mut self,
        _state: &mut S,
        _manager: &mut EM,
        _input: &I,
        observers: &(Verdicts, ()),
        _exit_kind: &ExitKind,
    ) -> std::result::Result<bool, Error> {
        Ok(observers.0.0.as_ref().is_some_and(&mut self.test))
    }
}
