//! LibAFL schedules one model request per visit. Feedback admits new parents,
//! while the objective collects checker disagreements and unexplained outcomes.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeSet, HashSet},
    fs,
    num::{NonZeroU64, NonZeroUsize},
    time::Instant,
};

use clap::{ArgAction, Args};
use libafl::{
    Error,
    corpus::{Corpus, InMemoryCorpus, Testcase},
    events::NopEventManager,
    executors::{Executor, ExitKind, WithObservers},
    feedbacks::{Feedback, StateInitializer},
    fuzzer::{Fuzzer, StdFuzzer},
    inputs::BytesInput,
    schedulers::{QueueScheduler, Scheduler},
    stages::StdMutationalStage,
    state::{HasCorpus, HasExecutions, HasSolutions, StdState},
};
use libafl_bolts::{Named, rands::StdRand, tuples::tuple_list};
use serde::Serialize;

use super::{
    Harness, Kernels, Setup, calibration::setup, failure, floor::trivial_floor,
    require_checker_setup, write_json,
};
use crate::{
    Result,
    arms::{Arm, Intent},
    checkers::{Checked, Verdict},
    model::Model,
    mutator::{Attempt, Journal, Local, Outcome},
    ollama::{DEFAULTS, Sampling},
    sha256,
    summary::{Lead, Summary},
};

/// Campaign settings serialized into `run.json`.
#[derive(Args, Serialize)]
pub struct Config {
    /// Context shown to the model (minimal or typed).
    #[arg(long, value_enum)]
    pub arm: Arm,
    #[command(flatten)]
    #[serde(flatten)]
    pub harness: Harness,
    /// Comma-separated intents. Repeat an intent to give it more weight.
    #[arg(
        long,
        value_enum,
        value_name = "LIST",
        value_delimiter = ',',
        action = ArgAction::Set,
        default_value = "same,near,boundary"
    )]
    pub intents: Vec<Intent>,
    /// Number of mutation requests.
    #[arg(long, default_value = "100")]
    pub requests: NonZeroU64,
    /// Seed for the campaign's random choices.
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Admit accepted mutants that reach a kernel region their parent does
    /// not, in a way that no admitted mutant took from its parent.
    #[arg(long, action = ArgAction::Set, default_value_t = true)]
    pub grow: bool,
    /// Ollama model name.
    #[arg(long, default_value = DEFAULTS.model.as_str())]
    pub model: String,
    /// Ollama server address.
    #[arg(long, value_name = "HOST:PORT", default_value = "127.0.0.1:11434")]
    pub ollama: String,
    /// Deadline for each Ollama request in milliseconds.
    #[arg(long, default_value_t = 300_000)]
    pub model_timeout_ms: u64,
    #[command(flatten)]
    pub sampling: Sampling,
}

/// Run a campaign with a live model or a replay. The configuration records
/// the settings used to produce the replies, including when replaying them.
pub fn run(config: &Config, model: &mut dyn Model) -> Result<Summary> {
    if config.intents.is_empty() {
        return Err("at least one intent is needed".into());
    }
    config.sampling.validate()?;
    let started = Instant::now();
    let Setup {
        parents,
        kernels,
        seeds,
        mut profiles,
        model_digest,
    } = setup(config, &config.harness, Some(model))?;
    let output = &config.harness.output;
    fs::create_dir(output.join("prompts"))?;
    let baseline: BTreeSet<u32> = profiles.values().flatten().copied().collect();
    let mut ways = HashSet::new();
    let parents = RefCell::new(parents);
    let journal = RefCell::new(Journal::create(&output.join("attempts.jsonl"))?);
    let mut feedback = Judge {
        name: Cow::Borrowed("admitted"),
        journal: &journal,
        test: &mut |checked, parent, input| {
            if !config.grow || checked.official.verdict != Verdict::Accepted {
                return Ok(false);
            }
            let Some(profile) = checked.coverage.as_ref().filter(|p| p.complete) else {
                return Ok(false);
            };
            // The way to an acceptance, taken like the way to a rejection.
            let before = profiles.get(parent).ok_or("a parent has no profile")?;
            let way: Vec<u32> = (profile.regions.iter().copied())
                .filter(|id| before.binary_search(id).is_err())
                .collect();
            if way.is_empty() || ways.contains(&way) {
                return Ok(false);
            }
            let mut parents = parents.borrow_mut();
            let hash = sha256(input.as_ref());
            let sites = parents.frontend.inspect()?;
            let eligible = parents.admit(&hash, sites.eligible)?;
            if eligible.sites == 0 {
                return Ok(false);
            }
            ways.insert(way);
            profiles.insert(hash.clone(), profile.regions.clone());
            kernels
                .compared
                .borrow_mut()
                .insert(hash, checked.accepted_by());
            Ok(true)
        },
    };
    let mut objective = Judge {
        name: Cow::Borrowed("lead"),
        journal: &journal,
        test: &mut |checked, _, _| Ok(checked.lead()),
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
    for (_, seed) in seeds {
        seen.insert(seed.sha256);
        let id = state
            .corpus_mut()
            .add(Testcase::new(BytesInput::new(seed.bytes)))?;
        Scheduler::<BytesInput, _>::on_add(&mut scheduler, &mut state, id)?;
    }
    let mut fuzzer = StdFuzzer::new(scheduler, feedback, objective);

    let executor = KernelExecutor {
        kernels: &kernels,
        journal: &journal,
    };
    let mut executor = WithObservers::new(executor, ());
    let mutator = Local {
        parents: &parents,
        arm: config.arm,
        model,
        output,
        journal: &journal,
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

    let attempts = journal.into_inner().attempts;
    let solutions = state.solutions();
    let mut leads = Vec::new();
    let rechecks = solutions.ids().try_for_each(|id| {
        let bytes = solutions.cloned_input_for_id(id)?;
        recheck(bytes.as_ref(), &attempts, &kernels, &mut leads)
    });
    write_json(&output.join("leads.json"), &leads)?;
    rechecks?;
    trivial_floor(&attempts, &mut parents.into_inner(), &kernels, output)?;
    fs::remove_dir_all(&kernels.work)?;

    let model_unchanged = model
        .digest()
        .map(|final_digest| Some(final_digest) == model_digest);
    let summary = Summary::new(
        &attempts,
        kernels.checkers.profiler.regions().len(),
        &baseline,
        &leads,
        state.corpus().count(),
        model_unchanged.as_ref().ok().copied(),
        started.elapsed().as_secs_f64(),
    );
    write_json(&output.join("summary.json"), &summary)?;
    model_unchanged.map_err(|error| format!("could not read the final model digest: {error}"))?;
    Ok(summary)
}

/// Checks a lead twice more, to see whether its verdicts repeat.
fn recheck<'a>(
    bytes: &[u8],
    attempts: &'a [Attempt],
    executor: &Kernels,
    leads: &mut Vec<Lead<'a>>,
) -> Result<()> {
    let mutant = sha256(bytes);
    let (request, checked) = attempts
        .iter()
        .find_map(|attempt| match &attempt.outcome {
            Outcome::Checked { mutant: m, checked } if *m == mutant => {
                Some((&attempt.request, checked))
            }
            _ => None,
        })
        .ok_or("a lead has no checked attempt")?;
    let index = leads.len();
    leads.push(Lead {
        request: request.number,
        mutant,
        checked,
        repeats: Vec::new(),
        reproduced: false,
    });
    let lead = &mut leads[index];
    for number in 1..=2 {
        let repeat = executor.check(bytes, &request.parent)?;
        let setup = require_checker_setup(
            &repeat,
            format_args!("on repeat {number} of request {}", request.number),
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

struct KernelExecutor<'a> {
    kernels: &'a Kernels,
    journal: &'a RefCell<Journal>,
}

impl<EM, S: HasExecutions, Z> Executor<EM, BytesInput, S, Z> for KernelExecutor<'_> {
    fn run_target(
        &mut self,
        _fuzzer: &mut Z,
        state: &mut S,
        _manager: &mut EM,
        input: &BytesInput,
    ) -> std::result::Result<ExitKind, Error> {
        *state.executions_mut() += 1;
        let mut journal = self.journal.borrow_mut();
        let pending = journal
            .pending
            .as_mut()
            .ok_or_else(|| Error::illegal_state("a mutant has no request"))?;
        let result = self
            .kernels
            .check(input.as_ref(), &pending.request.parent)
            .map_err(failure)?;
        let checked = pending.checked.insert(Box::new(result));
        require_checker_setup(checked, "while checking a mutant").map_err(failure)?;
        Ok(if checked.verdicts().any(|(_, v)| v == Verdict::Timeout) {
            ExitKind::Timeout
        } else if checked.verdicts().any(|(_, v)| v == Verdict::Signal) {
            ExitKind::Crash
        } else {
            ExitKind::Ok
        })
    }
}

/// Judge the pending result before the journal records the admission decision.
struct Judge<'a> {
    name: Cow<'static, str>,
    journal: &'a RefCell<Journal>,
    test: &'a mut dyn FnMut(&Checked, &str, &BytesInput) -> Result<bool>,
}

impl<S> StateInitializer<S> for Judge<'_> {}

impl Named for Judge<'_> {
    fn name(&self) -> &Cow<'static, str> {
        &self.name
    }
}

impl<EM, S> Feedback<EM, BytesInput, (), S> for Judge<'_> {
    fn is_interesting(
        &mut self,
        _state: &mut S,
        _manager: &mut EM,
        input: &BytesInput,
        _observers: &(),
        _exit_kind: &ExitKind,
    ) -> std::result::Result<bool, Error> {
        let journal = self.journal.borrow();
        let Some(pending) = journal.pending.as_ref() else {
            return Ok(false);
        };
        match pending.checked.as_deref() {
            Some(checked) => (self.test)(checked, &pending.request.parent, input).map_err(failure),
            None => Ok(false),
        }
    }
}
