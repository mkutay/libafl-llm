//! LibAFL schedules one model request per visit. Feedback admits new parents,
//! while the objective collects checker disagreements and unexplained outcomes.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    num::{NonZeroU64, NonZeroUsize},
    time::Instant,
};

use clap::{ArgAction, Args};
use libafl::{
    Error,
    corpus::{Corpus, CorpusId, InMemoryCorpus, Testcase},
    events::NopEventManager,
    executors::{Executor, ExitKind, WithObservers},
    feedbacks::{Feedback, StateInitializer},
    fuzzer::{Fuzzer, StdFuzzer},
    inputs::BytesInput,
    schedulers::Scheduler,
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
    checkers::Verdict,
    lean::Parents,
    model::Model,
    mutator::{Attempt, Journal, Local, Outcome, Pending},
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
    /// Measure the trivial floor after the requests by trying constant replies
    /// at every visited site and writing the results to `floor.json`.
    #[arg(long, action = ArgAction::Set, default_value_t = true)]
    pub floor: bool,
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
        profiles,
        model_digest,
    } = setup(config, &config.harness, Some(model))?;
    let output = &config.harness.output;
    fs::create_dir(output.join("prompts"))?;
    let seed_regions = profiles.values().flatten().collect::<BTreeSet<_>>().len();
    let parents = RefCell::new(parents);
    let journal = RefCell::new(Journal::create(&output.join("attempts.jsonl"))?);
    let mut growth = Growth {
        parents: &parents,
        kernels: &kernels,
        profiles,
        ways: HashSet::new(),
    };
    let mut feedback = Judge {
        name: Cow::Borrowed("admitted"),
        journal: &journal,
        test: &mut |pending, input| Ok(config.grow && growth.admit(pending, input)?),
    };
    let mut objective = Judge {
        name: Cow::Borrowed("lead"),
        journal: &journal,
        test: &mut |pending, _| Ok(pending.checked.as_ref().expect("checked mutant").lead()),
    };
    let mut state = StdState::new(
        StdRand::with_seed(config.seed),
        InMemoryCorpus::<BytesInput>::new(),
        InMemoryCorpus::<BytesInput>::new(),
        &mut feedback,
        &mut objective,
    )?;
    let mut scheduler = Lineages::default();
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
        parents: &parents,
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
        visited: HashMap::new(),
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
    if config.floor {
        trivial_floor(&attempts, &mut parents.into_inner(), &kernels, output)?;
    }
    fs::remove_dir_all(&kernels.work)?;

    let model_unchanged = model
        .digest()
        .map(|final_digest| Some(final_digest) == model_digest);
    let summary = Summary::new(
        &attempts,
        kernels.checkers.profiler.regions().len(),
        seed_regions,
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
            Outcome::Checked {
                mutant: m, checked, ..
            } if *m == mutant => Some((&attempt.request, checked)),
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
    let comparisons = checked.comparisons.keys().cloned().collect();
    for number in 1..=2 {
        let repeat = executor.check(bytes, &comparisons)?;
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
    parents: &'a RefCell<Parents>,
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
        let request = &pending.request;
        let comparisons = self
            .kernels
            .comparisons(
                &mut self.parents.borrow_mut().frontend,
                &request.parent,
                &request.site.declaration,
            )
            .map_err(failure)?;
        let result = self
            .kernels
            .check(input.as_ref(), &comparisons)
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

/// Admits accepted mutants that reach a kernel region their parent does not, in
/// a way that no admitted mutant took from its parent. This is the way to an
/// acceptance, taken like the way to a rejection.
struct Growth<'a> {
    parents: &'a RefCell<Parents>,
    kernels: &'a Kernels,
    /// The regions of each corpus entry's whole program, by its SHA-256.
    profiles: HashMap<String, Vec<u32>>,
    /// The ways that admitted mutants took from their parents.
    ways: HashSet<Vec<u32>>,
}

impl Growth<'_> {
    /// Whether the checked mutant joins the corpus with its sites, whole
    /// profile and comparison checkers.
    fn admit(&mut self, pending: &mut Pending, input: &BytesInput) -> Result<bool> {
        let checked = pending.checked.as_ref().expect("checked mutant");
        let Some(profile) = checked.accepted_profile() else {
            return Ok(false);
        };
        let parent = &pending.request.parent;
        let before = self.profiles.get(parent).ok_or("a parent has no profile")?;
        let way: Vec<u32> = (profile.iter().copied())
            .filter(|id| before.binary_search(id).is_err())
            .collect();
        if way.is_empty() || self.ways.contains(&way) {
            return Ok(false);
        }
        let mut parents = self.parents.borrow_mut();
        let bytes = parents.frontend.whole()?;
        let all = self.kernels.checkers.comparisons();
        let whole = pending
            .whole
            .insert(Box::new(self.kernels.check(&bytes, &all)?));
        require_checker_setup(whole, "while checking the whole mutant")?;
        let Some(profile) = whole.accepted_profile() else {
            return Ok(false);
        };
        let hash = sha256(input.as_ref());
        let sites = parents.frontend.inspect()?;
        if parents.admit(&hash, sites.eligible)?.sites == 0 {
            return Ok(false);
        }
        self.ways.insert(way);
        self.profiles.insert(hash.clone(), profile.to_vec());
        self.kernels
            .compared
            .borrow_mut()
            .insert(hash, whole.accepted_by());
        Ok(true)
    }
}

/// Seeds take turns, and so do the entries of each seed's lineage, in the order
/// they joined. A lineage that breeds fast cannot take visits from the others,
/// and with a fixed corpus this is LibAFL's queue order.
#[derive(Default)]
struct Lineages {
    /// The entries of each lineage, seed first, and the index of the next one.
    lineages: Vec<(Vec<CorpusId>, usize)>,
    /// The lineage of each entry.
    lineage: HashMap<CorpusId, usize>,
    /// The lineage to visit next.
    turn: usize,
}

impl<I, S: HasCorpus<I>> Scheduler<I, S> for Lineages {
    fn on_add(&mut self, state: &mut S, id: CorpusId) -> std::result::Result<(), Error> {
        let parent = *state.corpus().current();
        let lineage = match parent {
            None => {
                self.lineages.push((Vec::new(), 0));
                self.lineages.len() - 1
            }
            Some(parent) => *self
                .lineage
                .get(&parent)
                .ok_or_else(|| Error::illegal_state("a parent is not in the corpus"))?,
        };
        state
            .corpus()
            .get(id)?
            .borrow_mut()
            .set_parent_id_optional(parent);
        self.lineages[lineage].0.push(id);
        self.lineage.insert(id, lineage);
        Ok(())
    }

    fn next(&mut self, state: &mut S) -> std::result::Result<CorpusId, Error> {
        let count = self.lineages.len();
        let (entries, next) = (self.lineages.get_mut(self.turn))
            .ok_or_else(|| Error::empty("the corpus has no seeds"))?;
        if *next == entries.len() {
            *next = 0;
        }
        let id = entries[*next];
        *next += 1;
        self.turn = (self.turn + 1) % count;
        <Self as Scheduler<I, S>>::set_current_scheduled(self, state, Some(id))?;
        Ok(id)
    }

    fn set_current_scheduled(
        &mut self,
        state: &mut S,
        id: Option<CorpusId>,
    ) -> std::result::Result<(), Error> {
        *state.corpus_mut().current_mut() = id;
        Ok(())
    }
}

/// Judge the pending result before the journal records the admission decision.
struct Judge<'a> {
    name: Cow<'static, str>,
    journal: &'a RefCell<Journal>,
    test: &'a mut dyn FnMut(&mut Pending, &BytesInput) -> Result<bool>,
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
        let mut journal = self.journal.borrow_mut();
        let Some(pending) = journal.pending.as_mut().filter(|p| p.checked.is_some()) else {
            return Ok(false);
        };
        (self.test)(pending, input).map_err(failure)
    }
}

#[cfg(test)]
mod tests {
    use libafl::{
        corpus::{Corpus, CorpusId, InMemoryCorpus, Testcase},
        inputs::BytesInput,
        schedulers::Scheduler,
        state::HasCorpus,
    };

    use super::Lineages;

    struct State(InMemoryCorpus<BytesInput>);

    impl HasCorpus<BytesInput> for State {
        type Corpus = InMemoryCorpus<BytesInput>;

        fn corpus(&self) -> &Self::Corpus {
            &self.0
        }

        fn corpus_mut(&mut self) -> &mut Self::Corpus {
            &mut self.0
        }
    }

    /// Adds an entry, as a child of the entry being visited, if any.
    fn add(state: &mut State, scheduler: &mut Lineages) -> CorpusId {
        let testcase = Testcase::new(BytesInput::new(Vec::new()));
        let id = state.corpus_mut().add(testcase).unwrap();
        Scheduler::<BytesInput, _>::on_add(scheduler, state, id).unwrap();
        id
    }

    fn next(state: &mut State, scheduler: &mut Lineages) -> CorpusId {
        Scheduler::<BytesInput, _>::next(scheduler, state).unwrap()
    }

    #[test]
    fn seeds_take_turns_however_fast_their_lineages_grow() {
        let (mut state, mut scheduler) = (State(InMemoryCorpus::new()), Lineages::default());
        let (a, b) = (
            add(&mut state, &mut scheduler),
            add(&mut state, &mut scheduler),
        );
        assert_eq!(next(&mut state, &mut scheduler), a);
        let a1 = add(&mut state, &mut scheduler);
        let a2 = add(&mut state, &mut scheduler);
        assert_eq!(next(&mut state, &mut scheduler), b);
        assert_eq!(next(&mut state, &mut scheduler), a1);
        let a3 = add(&mut state, &mut scheduler);
        let visits: Vec<_> = (0..6).map(|_| next(&mut state, &mut scheduler)).collect();
        assert_eq!(visits, [b, a2, b, a3, b, a]);
        assert_eq!(
            state.corpus().get(a3).unwrap().borrow().parent_id(),
            Some(a1)
        );
    }
}
