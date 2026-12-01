//! A bounded, single-site catalog pilot using actual LibAFL scheduling and feedback.
//! Cache trace count buckets are an experimental behavior signal, not coverage.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashSet,
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    time::Duration,
};

use libafl::{
    Error,
    corpus::{Corpus, CorpusId, InMemoryCorpus},
    events::NopEventManager,
    executors::{Executor, ExitKind, HasObservers},
    feedbacks::MaxMapFeedback,
    fuzzer::{Evaluator, Fuzzer, StdFuzzer},
    inputs::BytesInput,
    mutators::{MutationResult, Mutator},
    observers::OwnedMapObserver,
    schedulers::QueueScheduler,
    stages::StdMutationalStage,
    state::{HasCorpus, HasExecutions, HasRand, StdState},
};
use libafl_bolts::{
    Named,
    rands::{Rand, StdRand},
    tuples::{RefIndexable, tuple_list},
};
use serde::{Deserialize, Serialize};

use crate::artifacts::{sha256, write_json};
use crate::synthesis_trace::{CacheTrace, FEATURE_COUNT};
use crate::{Execution, Outcome, Result, execute_lean, execute_lean_with_state};

pub(crate) const TRACE_ANCHOR: &str = "set_option trace.Meta.synthInstance.cache true\n";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Choice {
    pub id: String,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Plan {
    pub description: String,
    pub lean_commit: String,
    pub upstream: String,
    pub site: String,
    pub prefix: String,
    pub suffix: String,
    pub initial: String,
    pub choices: Vec<Choice>,
}

impl Plan {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.lean_commit.trim().is_empty() {
            return Err("plan must name a nonempty Lean revision".into());
        }
        if self.prefix.matches(TRACE_ANCHOR).count() != 1 {
            return Err(
                "plan needs exactly one cache-only trace anchor in its retained prefix".into(),
            );
        }
        let mut ids = HashSet::new();
        let mut bodies = HashSet::new();
        if self.choices.len() < 2 || self.choices.len() > 256 {
            return Err("plan must contain 2..256 choices".into());
        }
        for c in &self.choices {
            if !ids.insert(&c.id) || !bodies.insert(&c.body) || self.source(c).len() > 16_384 {
                return Err(
                    "choices need unique ids/bodies and sources at most 16384 bytes".into(),
                );
            }
        }
        if !ids.contains(&self.initial) {
            return Err("initial choice is missing".into());
        }
        Ok(())
    }

    pub(crate) fn source(&self, choice: &Choice) -> String {
        format!("{}{}{}", self.prefix, choice.body, self.suffix)
    }

    fn choice_for(&self, source: &[u8]) -> Option<&Choice> {
        self.choices
            .iter()
            .find(|c| self.source(c).as_bytes() == source)
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Run {
    choice: String,
    site: String,
    parent_sha256: Option<String>,
    source_file: String,
    trace: CacheTrace,
    retained: Option<bool>,
    corpus_id: Option<String>,
    execution: Execution,
}

#[derive(Default, Debug)]
struct Journal {
    directory: PathBuf,
    runs: Vec<Run>,
    pending_parent: Option<String>,
    skipped: usize,
}

impl Journal {
    fn save(&self) -> std::result::Result<(), Error> {
        write_json(&self.directory.join("runs.json"), &self.runs)
    }
}

type SharedJournal = Rc<RefCell<Journal>>;

struct LocalMutator {
    plan: Plan,
    remaining: Vec<usize>,
    journal: SharedJournal,
    name: Cow<'static, str>,
}

impl Named for LocalMutator {
    fn name(&self) -> &Cow<'static, str> {
        &self.name
    }
}

impl<S: HasRand> Mutator<BytesInput, S> for LocalMutator {
    fn mutate(
        &mut self,
        state: &mut S,
        input: &mut BytesInput,
    ) -> std::result::Result<MutationResult, Error> {
        if self.plan.choice_for(input.as_ref()).is_none() {
            return Err(Error::illegal_state(
                "parent is outside the fixed local-edit plan",
            ));
        }
        let Some(length) = NonZeroUsize::new(self.remaining.len()) else {
            self.journal.borrow_mut().skipped += 1;
            return Ok(MutationResult::Skipped);
        };
        let selected = state.rand_mut().below(length);
        let choice = self.remaining.remove(selected);
        self.journal.borrow_mut().pending_parent = Some(sha256(input.as_ref()));
        *input = BytesInput::new(self.plan.source(&self.plan.choices[choice]).into_bytes());
        Ok(MutationResult::Mutated)
    }

    fn post_exec(
        &mut self,
        _state: &mut S,
        corpus_id: Option<CorpusId>,
    ) -> std::result::Result<(), Error> {
        mark_retained(&self.journal, corpus_id)
    }
}

fn mark_retained(journal: &SharedJournal, id: Option<CorpusId>) -> std::result::Result<(), Error> {
    let mut journal = journal.borrow_mut();
    if let Some(run) = journal.runs.last_mut() {
        run.retained = Some(id.is_some());
        run.corpus_id = id.map(|id| format!("{id:?}"));
    }
    journal.save()
}

struct CacheExecutor {
    program: PathBuf,
    timeout: Duration,
    directory: PathBuf,
    plan: Plan,
    observers: (OwnedMapObserver<u8>, ()),
    journal: SharedJournal,
}

impl HasObservers for CacheExecutor {
    type Observers = (OwnedMapObserver<u8>, ());
    fn observers(&self) -> RefIndexable<&Self::Observers, Self::Observers> {
        RefIndexable::from(&self.observers)
    }
    fn observers_mut(&mut self) -> RefIndexable<&mut Self::Observers, Self::Observers> {
        RefIndexable::from(&mut self.observers)
    }
}

impl<EM, S: HasExecutions, Z> Executor<EM, BytesInput, S, Z> for CacheExecutor {
    fn run_target(
        &mut self,
        _fuzzer: &mut Z,
        state: &mut S,
        _manager: &mut EM,
        input: &BytesInput,
    ) -> std::result::Result<ExitKind, Error> {
        let choice = self
            .plan
            .choice_for(input.as_ref())
            .ok_or_else(|| Error::illegal_state("candidate is outside the local-edit plan"))?;
        let execution = execute_lean_with_state(&self.program, input.as_ref(), self.timeout, state)
            .map_err(|e| Error::unknown(e.to_string()))?;
        let trace = CacheTrace::parse(&execution.stdout);
        let exit = match execution.outcome {
            Outcome::Timeout => ExitKind::Timeout,
            Outcome::Signal => ExitKind::Crash,
            _ => ExitKind::Ok,
        };
        self.observers.0.copy_from_slice(&trace.features());
        let mut journal = self.journal.borrow_mut();
        let source_file = format!("candidate-{:03}.lean", journal.runs.len());
        fs::write(self.directory.join(&source_file), input.as_ref())?;
        let parent_sha256 = journal.pending_parent.take();
        journal.runs.push(Run {
            choice: choice.id.clone(),
            site: self.plan.site.clone(),
            parent_sha256,
            source_file,
            trace,
            retained: None,
            corpus_id: None,
            execution,
        });
        // Persist even uninteresting/rejected inputs before feedback decides admission.
        journal.save()?;
        if journal.runs.last().unwrap().trace.unrecognized_events > 0 {
            return Err(Error::illegal_state(
                "unknown cache trace format; run was saved",
            ));
        }
        Ok(exit)
    }
}

pub(crate) fn lean_version(program: &Path, commit: &str) -> Result<String> {
    let version = Command::new(program).arg("--version").output()?;
    if !version.status.success() {
        return Err("Lean version query failed".into());
    }
    let version = String::from_utf8(version.stdout)?;
    if commit.trim().is_empty() || !version.contains(commit) {
        return Err("Lean version does not match the pinned plan".into());
    }
    Ok(version.trim().to_owned())
}

/// Runs one bounded catalog pilot. The output directory must not already exist.
pub fn run_campaign(
    program: &Path,
    plan_file: &Path,
    output: &Path,
    steps: u64,
    rng_seed: u64,
    timeout: Duration,
) -> Result<serde_json::Value> {
    if steps == 0 || steps > 1000 || timeout.is_zero() {
        return Err("use 1..1000 scheduler steps and a positive timeout".into());
    }
    let program = fs::canonicalize(program)?;
    let plan_bytes = fs::read(plan_file)?;
    let plan: Plan = serde_json::from_slice(&plan_bytes)?;
    plan.validate()?;
    let version = lean_version(&program, &plan.lean_commit)?;
    fs::create_dir(output)?;
    fs::write(output.join("plan.json"), &plan_bytes)?;
    let initial = plan
        .choices
        .iter()
        .position(|c| c.id == plan.initial)
        .unwrap();
    let seed_source = plan.source(&plan.choices[initial]);
    let mut calibration = Vec::new();
    for _ in 0..2 {
        calibration.push(execute_lean(&program, seed_source.as_bytes(), timeout)?);
    }
    write_json(&output.join("calibration.json"), &calibration)?;
    let first = CacheTrace::parse(&calibration[0].stdout);
    if calibration
        .iter()
        .any(|r| r.outcome != Outcome::ExitZero || CacheTrace::parse(&r.stdout) != first)
        || first.unrecognized_events != 0
        || first.cached_queries == 0
    {
        return Err("seed needs a repeatable cache-hit signal; calibration was saved".into());
    }
    let journal = Rc::new(RefCell::new(Journal {
        directory: output.to_path_buf(),
        ..Journal::default()
    }));
    let observer = OwnedMapObserver::new("instance_cache_count_buckets", vec![0_u8; FEATURE_COUNT]);
    let mut feedback = MaxMapFeedback::new(&observer);
    // Every failure is logged. No automatic claim that a signal/panic is a Lean defect.
    let mut objective = ();
    let mut state = StdState::new(
        StdRand::with_seed(rng_seed),
        InMemoryCorpus::<BytesInput>::new(),
        InMemoryCorpus::<BytesInput>::new(),
        &mut feedback,
        &mut objective,
    )?;
    let mut executor = CacheExecutor {
        program: program.clone(),
        timeout,
        directory: output.to_path_buf(),
        plan: plan.clone(),
        observers: (observer, ()),
        journal: journal.clone(),
    };
    let mut fuzzer = StdFuzzer::new(QueueScheduler::new(), feedback, objective);
    let mut manager = NopEventManager::new();
    let (_, seed_id) = fuzzer.evaluate_input(
        &mut state,
        &mut executor,
        &mut manager,
        &BytesInput::new(seed_source.into_bytes()),
    )?;
    mark_retained(&journal, seed_id)?;
    if state.corpus().count() == 0 {
        return Err("seed was not admitted".into());
    }
    let mutator = LocalMutator {
        remaining: (0..plan.choices.len()).filter(|&i| i != initial).collect(),
        plan: plan.clone(),
        journal: journal.clone(),
        name: "local_catalog_replacement".into(),
    };
    let mut stages = tuple_list!(StdMutationalStage::with_max_iterations(
        mutator,
        NonZeroUsize::new(1).unwrap()
    ));
    fuzzer.fuzz_loop_for(&mut stages, &mut executor, &mut state, &mut manager, steps)?;

    // Oracle replay is separate: recomputation changes work and trace counts.
    let replay_sources: Vec<_> = journal
        .borrow()
        .runs
        .iter()
        .filter(|r| r.trace.cached_queries > 0)
        .map(|r| r.source_file.clone())
        .collect();
    let mut oracle_replays = Vec::new();
    for source_file in replay_sources {
        let source = fs::read_to_string(output.join(&source_file))?;
        let replay = source.replacen(
            TRACE_ANCHOR,
            &format!("set_option debug.synthInstance.checkCacheHits true\n{TRACE_ANCHOR}"),
            1,
        );
        let replay_file = format!("oracle-{source_file}");
        fs::write(output.join(&replay_file), &replay)?;
        let execution = execute_lean(&program, replay.as_bytes(), timeout)?;
        let alarm = execution
            .stdout
            .contains("type class resolution cache hit differs")
            || execution
                .stderr
                .contains("type class resolution cache hit differs");
        oracle_replays.push(serde_json::json!({"parent_source":source_file,"source_file":replay_file,"cache_consistency_alarm":alarm,"execution":execution}));
    }
    let report = serde_json::json!({
        "schema_version":1, "kind":"bounded_local_catalog_pilot",
        "runner_version":env!("CARGO_PKG_VERSION"), "libafl_version":"0.16.1",
        "candidate_generation":"fixed assistant-authored catalog; no model sampling",
        "signal":"cache trace event count buckets; not implementation coverage",
        "signal_schema":"cache-count-union-v1",
        "coverage_measured":false, "external_model_calls":0,
        "lean_version":version.trim(), "plan_sha256":sha256(&plan_bytes),
        "rng_seed":rng_seed, "scheduler_steps":steps,
        "mutator_skips":journal.borrow().skipped,
        "main_executions":state.executions(), "corpus_size":state.corpus().count(),
        "calibration_executions":calibration.len(), "oracle_replays":oracle_replays,
        "oracle_executions":oracle_replays.len(),
        "total_target_executions":*state.executions() + calibration.len() as u64 + oracle_replays.len() as u64,
        "timeout_ms":timeout.as_millis(),
        "catalog_exhausted":journal.borrow().runs.len() == plan.choices.len(),
        "runs":&journal.borrow().runs,
    });
    write_json(&output.join("report.json"), &report)?;
    journal.borrow().save()?;
    Ok(report)
}
