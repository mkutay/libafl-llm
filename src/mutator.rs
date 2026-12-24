//! A skipped mutation finishes immediately. A new export stays pending until
//! LibAFL reports whether it joined the corpus or the run fails.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashSet,
    fs::{self, File},
    io::Write,
    path::Path,
    rc::Rc,
    time::Instant,
};

use libafl::{
    Error,
    corpus::CorpusId,
    inputs::BytesInput,
    mutators::{MutationResult, Mutator},
    state::HasRand,
};
use libafl_bolts::{Named, rands::Rand};
use serde::{Deserialize, Serialize};

use crate::{
    Result,
    arms::{Arm, Intent},
    checkers::Checked,
    fuzz::failure,
    lean::{Frontend, Parents, Refusal, Site},
    model,
    ollama::Reply,
    sha256,
};

/// What became of a reply. A mutant is the SHA-256 of its export, which is
/// saved in `inputs/` once checked.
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
    /// A new mutant, checked by the official kernel and by the comparison
    /// checkers that accepted its parent.
    Checked {
        mutant: String,
        checked: Box<Checked>,
    },
}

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
) -> std::result::Result<Vec<u8>, Outcome> {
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
    fn apply(
        &mut self,
        reply: Result<Reply>,
        frontend: &mut Frontend,
    ) -> std::result::Result<Vec<u8>, Outcome> {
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

/// A new mutant that the checkers have not finished with.
struct Pending {
    request: Request,
    mutant: String,
    checked: Option<Box<Checked>>,
}

/// The attempts of a run, each written to `attempts.jsonl` as it finishes.
pub(crate) struct Journal {
    file: File,
    pending: Option<Pending>,
    attempts: Vec<Attempt>,
}

impl Journal {
    pub(crate) fn create(path: &Path) -> Result<Self> {
        Ok(Self {
            file: File::create(path)?,
            pending: None,
            attempts: Vec::new(),
        })
    }

    pub(crate) fn attempts(&self) -> &[Attempt] {
        &self.attempts
    }

    /// The SHA-256 of the pending mutant's parent.
    pub(crate) fn pending_parent(&self) -> Option<&str> {
        self.pending.as_ref().map(|p| p.request.parent.as_str())
    }

    /// Attaches the checkers' results to the pending mutant.
    pub(crate) fn checked(&mut self, checked: &Checked) {
        if let Some(pending) = &mut self.pending {
            pending.checked = Some(Box::new(checked.clone()));
        }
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
        }) = self.pending.take()
        else {
            return Ok(());
        };
        let checked = checked.ok_or_else(|| Error::illegal_state("a mutant was not checked"))?;
        self.finish(request, Outcome::Checked { mutant, checked }, admitted)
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
        let mut line = serde_json::to_vec(&attempt).map_err(failure)?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.attempts.push(attempt);
        Ok(())
    }
}

/// Replaces one subterm of the parent per request.
pub(crate) struct Local<'a> {
    pub(crate) arm: Arm,
    pub(crate) parents: Rc<RefCell<Parents>>,
    pub(crate) generate: &'a mut dyn FnMut(&str, u32) -> Result<Reply>,
    pub(crate) output: &'a Path,
    pub(crate) journal: Rc<RefCell<Journal>>,
    /// Hashes of the seeds and of every checked mutant.
    pub(crate) seen: HashSet<String>,
    /// The intents that requests draw from.
    pub(crate) intents: &'a [Intent],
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
        let sites = &targets[state.rand_mut().below_or_zero(targets.len())];
        let prepared = &sites[state.rand_mut().below_or_zero(sites.len())];
        let seed = (state.rand_mut().next() >> 32) as u32;
        let intent = self.intents[state.rand_mut().below_or_zero(self.intents.len())];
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
        let export = request.apply((self.generate)(&prompt, seed), &mut parents.frontend);
        request.seconds = started.elapsed().as_secs_f64();
        let mut journal = self.journal.borrow_mut();
        let outcome = match export {
            Ok(bytes) => {
                let mutant = sha256(&bytes);
                if self.seen.insert(mutant.clone()) {
                    let path = self.output.join("inputs").join(format!("{mutant}.ndjson"));
                    journal.pending = Some(Pending {
                        request,
                        mutant,
                        checked: None,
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
