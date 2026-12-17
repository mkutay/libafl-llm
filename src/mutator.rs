//! How one request becomes a mutant, and how it is recorded.
//!
//! The mutator picks a site of the parent and an intent, asks the arm for a
//! replacement and puts it in place. Every request ends as one line of
//! `attempts.jsonl`; a new mutant's line is written after the checkers have
//! judged it.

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
use libafl_bolts::{
    Named,
    rands::{Rand, StdRand},
};
use serde::{Deserialize, Serialize};

use crate::{
    Result,
    arms::{Arm, Intent, model, random, structured},
    checkers::Checked,
    export::{Graph, OutOfScope},
    fuzz::failure,
    ollama::Reply,
    sha256,
    term::Term,
    text::render,
    typing::{Site, sites},
};

/// What became of one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// No usable reply: a transport or HTTP error, or a truncated reply.
    Failed,
    /// The reply is not a replacement in JSON, or the term does not parse.
    Invalid,
    /// The term names a variable, constant or universe that is not in scope.
    OutOfScope,
    /// The term equals the original subterm up to binder names, or no
    /// structured edit of the request's intent applies at the site.
    Unchanged,
    /// The mutant was already checked in this run.
    Duplicate,
    /// A new mutant, checked by all three checkers.
    Checked,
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
    /// The structured arm's edit family, such as `beta` or `leaf`.
    pub edit: Option<String>,
    /// The SHA-256 of the prompt, saved in `prompts/`.
    pub prompt: Option<String>,
    pub reply: Option<String>,
    /// Prompt and output tokens, when both counts are available.
    pub tokens: Option<[u64; 2]>,
    /// Time spent proposing the replacement, including any model request.
    pub seconds: f64,
    /// The replacement as it was added, in the notation of [`crate::text`].
    pub replacement: Option<String>,
    pub disposition: Disposition,
    pub error: Option<String>,
    /// The SHA-256 of the mutant, saved in `inputs/` when checked.
    pub mutant: Option<String>,
    pub checked: Option<Checked>,
    /// Whether the mutant joined the corpus.
    pub admitted: bool,
}

impl Attempt {
    fn new(request: usize, parent: String, site: Site, seed: u32, intent: Intent) -> Self {
        Self {
            request,
            parent,
            site,
            seed,
            intent,
            edit: None,
            prompt: None,
            reply: None,
            tokens: None,
            seconds: 0.0,
            replacement: None,
            // Replaced before the attempt is recorded.
            disposition: Disposition::Failed,
            error: None,
            mutant: None,
            checked: None,
            admitted: false,
        }
    }

    /// Records why the request produced no replacement.
    pub(crate) fn refuse(
        &mut self,
        disposition: Disposition,
        error: impl ToString,
    ) -> Option<Term> {
        self.disposition = disposition;
        self.error = Some(error.to_string());
        None
    }
}

/// The attempts of a run, each written to `attempts.jsonl` as it finishes.
pub(crate) struct Journal {
    file: File,
    /// The attempt whose mutant the checkers are judging.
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

    /// Attaches the checkers' verdicts to the pending attempt.
    pub(crate) fn checked(&mut self, checked: &Checked) {
        if let Some(attempt) = &mut self.pending {
            attempt.checked = Some(checked.clone());
        }
    }

    fn finish(&mut self, attempt: Attempt) -> std::result::Result<(), Error> {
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
    pub(crate) generate: &'a mut dyn FnMut(&str, u32) -> Result<Reply>,
    pub(crate) output: &'a Path,
    pub(crate) journal: Rc<RefCell<Journal>>,
    /// Hashes of the seeds and of every checked mutant.
    pub(crate) seen: HashSet<String>,
    /// The intents that requests draw from.
    pub(crate) intents: &'a [Intent],
}

impl Local<'_> {
    /// The arm's replacement, or `None` with the reason recorded in `attempt`.
    fn propose(&mut self, graph: &Graph, attempt: &mut Attempt) -> Result<Option<Term>> {
        let rand = || StdRand::with_seed(attempt.seed.into());
        let site = &attempt.site;
        match self.arm {
            Arm::Minimal | Arm::Typed => self.ask_model(graph, attempt),
            Arm::Random => random::replacement(&mut rand(), graph, site).map(Some),
            Arm::Structured => {
                let intent = attempt.intent;
                Ok(
                    match structured::replacement(&mut rand(), graph, site, intent)? {
                        Some(edit) => {
                            attempt.edit = Some(edit.family.to_owned());
                            Some(edit.term.anonymous())
                        }
                        None => attempt.refuse(
                            Disposition::Unchanged,
                            format!("no {intent} edit applies at the site"),
                        ),
                    },
                )
            }
        }
    }

    fn ask_model(&mut self, graph: &Graph, attempt: &mut Attempt) -> Result<Option<Term>> {
        let prompt = model::prompt(graph, &attempt.site, attempt.intent, self.arm == Arm::Typed)?;
        let hash = sha256(prompt.as_bytes());
        fs::write(
            self.output.join("prompts").join(format!("{hash}.txt")),
            &prompt,
        )?;
        attempt.prompt = Some(hash);
        let reply = match (self.generate)(&prompt, attempt.seed) {
            Ok(reply) => reply,
            Err(error) => return Ok(attempt.refuse(Disposition::Failed, error)),
        };
        attempt.tokens = reply.tokens();
        let truncated = reply.truncated();
        let text = attempt.reply.insert(reply.text);
        if truncated {
            return Ok(attempt.refuse(Disposition::Failed, "the reply reached the token limit"));
        }
        Ok(match model::replacement(text) {
            Ok(term) => Some(term.anonymous()),
            Err(error) => attempt.refuse(Disposition::Invalid, error),
        })
    }
}

/// Adds `term` at the attempt's site: the edited export, or `None` with the
/// disposition recorded.
fn edit(mut graph: Graph, term: &Term, attempt: &mut Attempt) -> Result<Option<Vec<u8>>> {
    let new = match graph.insert(term, attempt.site.depth.into()) {
        Ok(new) => new,
        Err(error) if error.is::<OutOfScope>() => {
            attempt.refuse(Disposition::OutOfScope, error);
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    attempt.replacement = Some(render(&graph, new, 0, 1200)?);
    let edited = graph.replace(&attempt.site.path, new)?;
    if edited.is_none() {
        attempt.disposition = Disposition::Unchanged;
    }
    Ok(edited)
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
        let graph = Graph::parse(input.as_ref()).map_err(failure)?;
        let mut sites = sites(&graph).map_err(failure)?;
        let index = state.rand_mut().below_or_zero(sites.len());
        if index >= sites.len() {
            return Err(Error::illegal_state("a corpus entry has no site"));
        }
        let site = sites.swap_remove(index);
        let seed = (state.rand_mut().next() >> 32) as u32;
        let intent = self.intents[state.rand_mut().below_or_zero(self.intents.len())];
        let mut attempt = Attempt::new(
            self.journal.borrow().attempts.len(),
            sha256(input.as_ref()),
            site,
            seed,
            intent,
        );
        let started = Instant::now();
        let term = self.propose(&graph, &mut attempt).map_err(failure)?;
        attempt.seconds = started.elapsed().as_secs_f64();
        if let Some(term) = term
            && let Some(bytes) = edit(graph, &term, &mut attempt).map_err(failure)?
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
        let mut journal = self.journal.borrow_mut();
        if attempt.disposition == Disposition::Checked {
            journal.pending = Some(attempt);
            Ok(MutationResult::Mutated)
        } else {
            journal.finish(attempt)?;
            Ok(MutationResult::Skipped)
        }
    }

    fn post_exec(
        &mut self,
        _state: &mut S,
        corpus_id: Option<CorpusId>,
    ) -> std::result::Result<(), Error> {
        let mut journal = self.journal.borrow_mut();
        if let Some(mut attempt) = journal.pending.take() {
            attempt.admitted = corpus_id.is_some();
            journal.finish(attempt)?;
        }
        Ok(())
    }
}
