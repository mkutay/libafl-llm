//! LibAFL schedules one model request per visit. Feedback admits new parents,
//! while the objective collects checker disagreements and unexplained outcomes.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashSet,
    fs,
    num::{NonZeroU64, NonZeroUsize},
    rc::Rc,
    time::{Duration, Instant},
};

use clap::{ArgAction, Args};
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

use super::{
    AdmittedSeed, Harness, Kernels, Setup, calibration::setup, failure, floor::trivial_floor,
    require_checker_setup, write_json,
};
use crate::{
    Result,
    arms::{Arm, Intent},
    checkers::{Checked, Verdict},
    mutator::{Attempt, Journal, Local, Outcome},
    ollama::{DEFAULTS, Ollama, Reply, Sampling},
    sha256,
    summary::{Known, Lead, Summary},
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
    /// Admit accepted mutants that reach new kernel regions.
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

/// Runs one campaign using the configured Ollama server for model requests.
pub fn run(config: &Config) -> Result<Summary> {
    let ollama = Ollama::new(
        &config.ollama,
        &config.model,
        Duration::from_millis(config.model_timeout_ms),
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

struct KernelExecutor {
    kernels: Kernels,
    journal: Rc<RefCell<Journal>>,
    observers: (Verdicts, ()),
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
