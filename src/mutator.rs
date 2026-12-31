//! A skipped mutation finishes immediately. A new export stays pending until
//! LibAFL reports whether it joined the corpus or the run fails.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::{self, File},
    num::NonZeroUsize,
    path::Path,
    time::Instant,
};

use libafl::{
    Error,
    corpus::CorpusId,
    inputs::BytesInput,
    mutators::{MutationResult, Mutator},
    state::HasRand,
};
use libafl_bolts::{
    Named,
    rands::{Rand, fast_bound},
};
use serde::{Deserialize, Serialize};

use crate::{
    Result,
    arms::{Arm, Intent},
    checkers::Checked,
    fuzz::input_path,
    lean::{Frontend, Parents, Refusal, Site},
    model::{self, Model, Reply},
    sha256, write_json_line,
};

/// What became of a reply. A mutant is the SHA-256 of its export. `inputs/` keeps
/// the exports that requests lead to.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum Outcome {
    /// The model request or a later step failed.
    Failed {
        error: String,
        /// The mutant whose check failed, with the results that came before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mutant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checked: Option<Box<Checked>>,
    },
    /// The reply does not elaborate as one supported Lean term.
    Invalid { error: String },
    /// The term names a variable, constant or universe that is not in scope.
    OutOfScope { error: String },
    /// The term equals the original subterm up to binder names.
    Unchanged,
    /// The mutant was already checked in this run.
    Duplicate { mutant: String },
    /// A new mutant, checked by the official kernel and the comparison
    /// checkers selected for this edit.
    Checked {
        mutant: String,
        checked: Box<Checked>,
        /// The check of the mutant's whole program when it passed the growth
        /// rule. Its own mutants start from this profile and these acceptances.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        whole: Option<Box<Checked>>,
    },
}

/// A request's export or the outcome that ends the request.
type RequestResult = std::result::Result<Vec<u8>, Outcome>;

/// The kind of an `Outcome`, for counting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Failed,
    Invalid,
    OutOfScope,
    Unchanged,
    Duplicate,
    Checked,
}

impl Outcome {
    pub(crate) fn failed(error: impl ToString) -> Self {
        Self::Failed {
            error: error.to_string(),
            mutant: None,
            checked: None,
        }
    }

    /// A mutant checked without its whole program.
    pub(crate) fn checked_mutant(mutant: String, checked: Checked) -> Self {
        Self::Checked {
            mutant,
            checked: Box::new(checked),
            whole: None,
        }
    }

    pub fn disposition(&self) -> Disposition {
        match self {
            Self::Failed { .. } => Disposition::Failed,
            Self::Invalid { .. } => Disposition::Invalid,
            Self::OutOfScope { .. } => Disposition::OutOfScope,
            Self::Unchanged => Disposition::Unchanged,
            Self::Duplicate { .. } => Disposition::Duplicate,
            Self::Checked { .. } => Disposition::Checked,
        }
    }

    /// The checkers' results, if the check finished.
    pub fn checked(&self) -> Option<&Checked> {
        match self {
            Self::Checked { checked, .. } => Some(checked),
            _ => None,
        }
    }
}

/// The export of `parent` with `reply` at `site`, or why there is none.
pub(crate) fn edit(
    frontend: &mut Frontend,
    parent: &str,
    site: &Site,
    reply: &str,
) -> RequestResult {
    match frontend.edit(parent, site, model::term_text(reply)) {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(Refusal::Invalid(error))) => Err(Outcome::Invalid { error }),
        Ok(Err(Refusal::OutOfScope(error))) => Err(Outcome::OutOfScope { error }),
        Ok(Err(Refusal::Unchanged)) => Err(Outcome::Unchanged),
        Err(error) => Err(Outcome::failed(error)),
    }
}

/// One request to the model for a new term at a site.
#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    #[serde(rename = "request")]
    pub number: usize,
    /// The SHA-256 of the parent export.
    pub parent: String,
    pub site: Site,
    pub seed: u32,
    pub intent: Intent,
    /// The SHA-256 of the prompt, saved in `prompts/`.
    pub prompt: String,
    pub reply: Option<String>,
    /// Prompt and output tokens, when both counts are available.
    pub tokens: Option<[u64; 2]>,
    /// Time spent preparing the prompt, requesting a replacement and parsing the reply.
    pub seconds: f64,
}

impl Request {
    /// Records the reply before parsing it, so that failed ones count too.
    fn apply(&mut self, reply: Result<Reply>, frontend: &mut Frontend) -> RequestResult {
        let reply = reply.map_err(Outcome::failed)?;
        self.tokens = reply.tokens();
        let truncated = reply.truncated();
        let text = self.reply.insert(reply.text);
        if !reply.done {
            return Err(Outcome::failed("the model returned an incomplete reply"));
        }
        if truncated {
            return Err(Outcome::failed("the reply reached the token limit"));
        }
        edit(frontend, &self.parent, &self.site, text)
    }
}

/// A finished request, written as one line of `attempts.jsonl`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Attempt {
    #[serde(flatten)]
    pub request: Request,
    #[serde(flatten)]
    pub outcome: Outcome,
    /// Whether the mutant joined the corpus.
    pub admitted: bool,
}

/// The executor fills in the result and both feedbacks read it before post_exec.
pub(crate) struct Pending {
    pub(crate) request: Request,
    mutant: String,
    pub(crate) checked: Option<Box<Checked>>,
    pub(crate) whole: Option<Box<Checked>>,
}

/// The attempts of a run, each written to `attempts.jsonl` as it finishes.
pub(crate) struct Journal {
    file: File,
    pub(crate) pending: Option<Pending>,
    pub(crate) attempts: Vec<Attempt>,
}

impl Journal {
    pub(crate) fn create(path: &Path) -> Result<Self> {
        Ok(Self {
            file: File::create(path)?,
            pending: None,
            attempts: Vec::new(),
        })
    }

    pub(crate) fn fail_pending(&mut self, error: &Error) -> std::result::Result<(), Error> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        let outcome = Outcome::Failed {
            error: error.to_string(),
            mutant: Some(pending.mutant),
            checked: pending.checked,
        };
        self.finish(pending.request, outcome, false)
    }

    /// Finishes the pending mutant, once LibAFL has judged it.
    fn finish_pending(&mut self, admitted: bool) -> std::result::Result<(), Error> {
        let Some(Pending {
            request,
            mutant,
            checked,
            whole,
        }) = self.pending.take()
        else {
            return Ok(());
        };
        let checked = checked.ok_or_else(|| Error::illegal_state("a mutant was not checked"))?;
        self.finish(
            request,
            Outcome::Checked {
                mutant,
                checked,
                whole,
            },
            admitted,
        )
    }

    fn finish(
        &mut self,
        request: Request,
        outcome: Outcome,
        admitted: bool,
    ) -> std::result::Result<(), Error> {
        let attempt = Attempt {
            request,
            outcome,
            admitted,
        };
        write_json_line(&mut self.file, &attempt)?;
        self.attempts.push(attempt);
        Ok(())
    }
}

/// Replaces one subterm of the parent per request.
pub(crate) struct Local<'a> {
    pub(crate) arm: Arm,
    pub(crate) parents: &'a RefCell<Parents>,
    pub(crate) model: &'a mut dyn Model,
    pub(crate) output: &'a Path,
    pub(crate) journal: &'a RefCell<Journal>,
    /// Hashes of the seeds and of every checked mutant.
    pub(crate) seen: HashSet<String>,
    /// The intents that requests draw from.
    pub(crate) intents: &'a [Intent],
    /// The declaration and site indices that each parent has had with each
    /// intent in the current cycle.
    pub(crate) visited: HashMap<(String, Intent), HashSet<(usize, usize)>>,
}

/// The declaration and site that two draws pick, first a declaration and then
/// one of its sites, among the sites that `visited` lacks, which then records
/// the pick. A new cycle starts once every site is visited, so a cycle's first
/// pick is the one the draws make among all sites.
fn choose<T>(
    visited: &mut HashSet<(usize, usize)>,
    targets: &[Vec<T>],
    [first, second]: [u64; 2],
) -> Option<(usize, usize)> {
    if visited.len() == targets.iter().map(Vec::len).sum::<usize>() {
        visited.clear();
    }
    let open: Vec<Vec<usize>> = targets
        .iter()
        .enumerate()
        .map(|(d, sites)| {
            (0..sites.len())
                .filter(|&s| !visited.contains(&(d, s)))
                .collect()
        })
        .collect();
    let declarations: Vec<usize> = (0..open.len()).filter(|&d| !open[d].is_empty()).collect();
    let declaration = declarations[fast_bound(first, NonZeroUsize::new(declarations.len())?)];
    let sites = &open[declaration];
    let site = sites[fast_bound(second, NonZeroUsize::new(sites.len())?)];
    visited.insert((declaration, site));
    Some((declaration, site))
}

impl Named for Local<'_> {
    fn name(&self) -> &Cow<'static, str> {
        static NAME: Cow<'static, str> = Cow::Borrowed("local");
        &NAME
    }
}

impl<S: HasRand> Mutator<BytesInput, S> for Local<'_> {
    fn mutate(
        &mut self,
        state: &mut S,
        input: &mut BytesInput,
    ) -> std::result::Result<MutationResult, Error> {
        let parent = sha256(input.as_ref());
        let mut parents = self.parents.borrow_mut();
        let targets = parents
            .entries
            .get(&parent)
            .ok_or_else(|| Error::illegal_state("missing prepared sites"))?;
        let draws = [state.rand_mut().next(), state.rand_mut().next()];
        let seed = (state.rand_mut().next() >> 32) as u32;
        let intent = self.intents[state.rand_mut().below_or_zero(self.intents.len())];
        let visited = self.visited.entry((parent.clone(), intent)).or_default();
        let (declaration, site) = choose(visited, targets, draws)
            .ok_or_else(|| Error::illegal_state("a parent without sites"))?;
        let prepared = &targets[declaration][site];
        let started = Instant::now();
        let prompt = model::prompt(prepared, intent, self.arm);
        let hash = sha256(prompt.as_bytes());
        fs::write(
            self.output.join("prompts").join(format!("{hash}.txt")),
            &prompt,
        )?;
        let mut request = Request {
            number: self.journal.borrow().attempts.len(),
            parent,
            site: prepared.site.clone(),
            seed,
            intent,
            prompt: hash,
            reply: None,
            tokens: None,
            seconds: 0.0,
        };
        let export = request.apply(self.model.generate(&prompt, seed), &mut parents.frontend);
        request.seconds = started.elapsed().as_secs_f64();
        let mut journal = self.journal.borrow_mut();
        let outcome = match export {
            Ok(bytes) => {
                let mutant = sha256(&bytes);
                if self.seen.insert(mutant.clone()) {
                    let path = input_path(self.output, &mutant);
                    journal.pending = Some(Pending {
                        request,
                        mutant,
                        checked: None,
                        whole: None,
                    });
                    fs::write(path, &bytes)?;
                    *input = BytesInput::new(bytes);
                    return Ok(MutationResult::Mutated);
                }
                Outcome::Duplicate { mutant }
            }
            Err(outcome) => outcome,
        };
        journal.finish(request, outcome, false)?;
        Ok(MutationResult::Skipped)
    }

    fn post_exec(
        &mut self,
        _state: &mut S,
        corpus_id: Option<CorpusId>,
    ) -> std::result::Result<(), Error> {
        self.journal
            .borrow_mut()
            .finish_pending(corpus_id.is_some())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use libafl_bolts::rands::StdRand;

    use super::*;

    #[test]
    fn a_parent_revisits_a_site_only_after_every_site() {
        let targets = [vec![(); 3], vec![()], vec![(); 2]];
        let mut rand = StdRand::with_seed(7);
        let mut old = rand;
        let mut visited = HashSet::new();
        let mut pick = || choose(&mut visited, &targets, [rand.next(), rand.next()]).unwrap();
        let first = pick();
        let declaration = old.below_or_zero(targets.len());
        assert_eq!(
            first,
            (declaration, old.below_or_zero(targets[declaration].len()))
        );
        let cycle: BTreeSet<_> = std::iter::once(first)
            .chain((1..6).map(|_| pick()))
            .collect();
        assert_eq!(cycle.len(), 6);
        assert!(cycle.contains(&pick()));
        assert_eq!(visited.len(), 1);
        assert_eq!(choose::<()>(&mut HashSet::new(), &[], [0, 0]), None);
    }
}
