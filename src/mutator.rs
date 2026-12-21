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
    export::{Graph, OutOfScope},
    fuzz::failure,
    lean::{Frontend, Invalid},
    model::{self, Parents},
    ollama::Reply,
    sha256,
    term::Term,
    typing::Site,
};

/// What became of one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// The model reply or a later step failed. See the attempt's error.
    Failed,
    /// The reply does not elaborate as one supported Lean term.
    Invalid,
    /// The term names a variable, constant or universe that is not in scope.
    OutOfScope,
    /// The term equals the original subterm up to binder names.
    Unchanged,
    /// The mutant was already checked in this run.
    Duplicate,
    /// A new mutant, checked by the official kernel and by the comparison
    /// checkers that accepted its parent.
    Checked,
}

impl Disposition {
    /// The disposition of a reply that the frontend could not read.
    pub(crate) fn unread(error: &(dyn std::error::Error + 'static)) -> Self {
        if error.is::<OutOfScope>() {
            Self::OutOfScope
        } else if error.is::<Invalid>() {
            Self::Invalid
        } else {
            Self::Failed
        }
    }
}

/// One request, written as one line of `attempts.jsonl`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub request: usize,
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
    pub disposition: Disposition,
    pub error: Option<String>,
    /// The SHA-256 of the mutant, saved in `inputs/` when checked.
    pub mutant: Option<String>,
    pub checked: Option<Checked>,
    /// Whether the mutant joined the corpus.
    pub admitted: bool,
}

impl Attempt {
    /// Record the model response before parsing so failed replies count too.
    fn record_reply(
        &mut self,
        reply: Result<Reply>,
        frontend: &mut Frontend,
        parent: &[u8],
    ) -> Option<(Graph, Term)> {
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => return self.refuse(Disposition::Failed, error),
        };
        self.tokens = reply.tokens();
        let truncated = reply.truncated();
        let text = self.reply.insert(reply.text);
        if !reply.done {
            return self.refuse(
                Disposition::Failed,
                "the model returned an incomplete reply",
            );
        }
        if truncated {
            return self.refuse(Disposition::Failed, "the reply reached the token limit");
        }
        match frontend.read_for_edit(parent, &self.site, model::term_text(text)) {
            Ok(edit) => Some(edit),
            Err(error) => self.refuse(Disposition::unread(&*error), error),
        }
    }

    fn refuse<T>(&mut self, disposition: Disposition, error: impl ToString) -> Option<T> {
        self.disposition = disposition;
        self.error = Some(error.to_string());
        None
    }
}

/// The attempts of a run, each written to `attempts.jsonl` as it finishes.
pub(crate) struct Journal {
    file: File,
    /// The request being processed, including any checker work.
    pending: Option<Attempt>,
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

    /// The SHA-256 of the parent of the request being processed.
    pub(crate) fn pending_parent(&self) -> Option<&str> {
        self.pending.as_ref().map(|attempt| attempt.parent.as_str())
    }

    /// Attaches the checkers' verdicts to the pending attempt.
    pub(crate) fn checked(&mut self, checked: &Checked) {
        if let Some(attempt) = &mut self.pending {
            attempt.checked = Some(checked.clone());
        }
    }

    pub(crate) fn fail_pending(&mut self, error: &Error) -> std::result::Result<(), Error> {
        if let Some(attempt) = &mut self.pending {
            attempt.disposition = Disposition::Failed;
            attempt.error = Some(error.to_string());
        }
        self.finish(false)
    }

    fn finish(&mut self, admitted: bool) -> std::result::Result<(), Error> {
        let Some(mut attempt) = self.pending.take() else {
            return Ok(());
        };
        attempt.admitted = admitted;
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

/// Why a term leaves no export to check.
pub(crate) struct Refused {
    pub(crate) disposition: Disposition,
    pub(crate) error: Option<String>,
}

/// Adds `term` at `site`: the edited export, or why there is none.
pub(crate) fn write_back(
    mut graph: Graph,
    term: &Term,
    site: &Site,
) -> Result<std::result::Result<Vec<u8>, Refused>> {
    graph.select(&site.declaration)?;
    let new = match graph.insert(term, site.depth.into()) {
        Ok(new) => new,
        Err(error) if error.is::<OutOfScope>() => {
            return Ok(Err(Refused {
                disposition: Disposition::OutOfScope,
                error: Some(error.to_string()),
            }));
        }
        Err(error) => return Err(error),
    };
    Ok(graph.replace(&site.path, new)?.ok_or(Refused {
        disposition: Disposition::Unchanged,
        error: None,
    }))
}

/// Adds `term` at the attempt's site: the edited export, or `None` with the
/// disposition recorded.
fn edit(graph: Graph, term: &Term, attempt: &mut Attempt) -> Result<Option<Vec<u8>>> {
    Ok(match write_back(graph, term, &attempt.site)? {
        Ok(bytes) => Some(bytes),
        Err(refused) => {
            attempt.disposition = refused.disposition;
            attempt.error = refused.error;
            None
        }
    })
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
        let targets = &parents
            .entries
            .get(&parent)
            .ok_or_else(|| Error::illegal_state("missing prepared sites"))?
            .targets;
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
        let mut attempt = Attempt {
            request: self.journal.borrow().attempts.len(),
            parent,
            site: prepared.site.clone(),
            seed,
            intent,
            prompt: hash,
            reply: None,
            tokens: None,
            seconds: 0.0,
            disposition: Disposition::Failed,
            error: None,
            mutant: None,
            checked: None,
            admitted: false,
        };
        let replacement = attempt.record_reply(
            (self.generate)(&prompt, seed),
            &mut parents.frontend,
            input.as_ref(),
        );
        attempt.seconds = started.elapsed().as_secs_f64();
        let mut journal = self.journal.borrow_mut();
        let attempt = journal.pending.insert(attempt);
        if let Some((graph, term)) = replacement
            && let Some(bytes) = edit(graph, &term, attempt).map_err(failure)?
        {
            let hash = sha256(&bytes);
            let new = self.seen.insert(hash.clone());
            if new {
                fs::write(
                    self.output.join("inputs").join(format!("{hash}.ndjson")),
                    &bytes,
                )?;
                *input = BytesInput::new(bytes);
            }
            attempt.mutant = Some(hash);
            attempt.disposition = if new {
                Disposition::Checked
            } else {
                Disposition::Duplicate
            };
        }
        if attempt.disposition == Disposition::Checked {
            Ok(MutationResult::Mutated)
        } else {
            journal.finish(false)?;
            Ok(MutationResult::Skipped)
        }
    }

    fn post_exec(
        &mut self,
        _state: &mut S,
        corpus_id: Option<CorpusId>,
    ) -> std::result::Result<(), Error> {
        self.journal.borrow_mut().finish(corpus_id.is_some())
    }
}
