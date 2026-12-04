//! How one request becomes a mutant, and how it is recorded.
//!
//! The mutator picks a site of the parent, asks the arm for a replacement
//! and puts it in place. Every request ends as one line of `attempts.jsonl`; a new
//! mutant's line is written after the checkers have judged it.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashSet,
    fmt,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    rc::Rc,
    str::FromStr,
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
use serde_json::{Value, json};

use crate::{
    Result,
    checkers::Checked,
    export::{Graph, OutOfScope, Site},
    fuzz::{Arm, failure},
    ollama::Ollama,
    random, sha256, structured,
    term::{self, Term},
};

/// What a request's edit is meant to do. Each request draws one; the
/// structured arm follows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    /// The same value by a route the kernel must check: accepted, and
    /// measured by the new regions of accepted runs.
    Same,
    /// A nearly equal value: usually rejected, and measured by checking regions.
    Near,
    /// A value at a typing rule's boundary, here universe levels: measured
    /// by checking regions and verdicts.
    Boundary,
    /// A value that costs more to check: measured by checker time.
    Cost,
}

impl Intent {
    pub const ALL: [Self; 4] = [Self::Same, Self::Near, Self::Boundary, Self::Cost];

    pub fn name(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Near => "near",
            Self::Boundary => "boundary",
            Self::Cost => "cost",
        }
    }
}

impl fmt::Display for Intent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Intent {
    type Err = String;

    fn from_str(text: &str) -> std::result::Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|intent| intent.name() == text)
            .ok_or_else(|| format!("unknown intent {text}; use same, near, boundary or cost"))
    }
}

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
    /// Prompt and output tokens.
    pub tokens: Option<[u64; 2]>,
    /// Time spent proposing the replacement, including any model request.
    pub seconds: f64,
    /// The replacement as it was added, in the text of [`crate::term`].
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
    fn refuse(&mut self, disposition: Disposition, error: impl ToString) -> Option<Term> {
        self.disposition = disposition;
        self.error = Some(error.to_string());
        None
    }
}

/// The model prompt: the goal, the notation, the original subterm with its
/// scope and, for the typed arm, its local context.
fn prompt(original: &str, context: Option<&str>, depth: u32) -> String {
    let scope = match depth {
        0 => "No variables are bound outside the subterm.".to_owned(),
        _ => format!(
            "Variables #0 to #{} are bound outside the subterm; #0 is the nearest binder.",
            depth - 1
        ),
    };
    let mut prompt = format!(
        "You are testing the Lean 4 kernel's type checker. Replace one subterm of a declaration with a different term of the same type; the kernel then checks the declaration again. The best replacement is well typed and makes the kernel do work that the original did not, such as reducing an application, unfolding a definition or deciding that two different terms are definitionally equal. An ill-typed replacement is simply rejected.\n\n\
         Write the replacement as a Lean core term in the notation of the original: `fun (x : A) => b`, `∀ (x : A), B`, `let x : A := v; b`, application `f a`, `Prop`, `Type`, `Sort u`, constants with their universes such as `List.nil.{{u}}`, numerals, string literals and projections such as `(p : Prod).1`. There is no elaboration: every argument is explicit, including type and instance arguments, and there is no other notation; for example, `Eq.refl.{{1}} Nat 0` proves `Eq.{{1}} Nat 0 0`. Write a variable bound inside your term by its name and one bound outside it as #N. Your term replaces the whole original subterm, so a variable that the original binds is out of scope unless your term binds it again, and it must differ from the original. Use only constants that the environment declares, and keep the replacement short.\n\n\
         Reply with JSON {{\"replacement\": \"<term>\"}} and nothing else.\n\n\
         {scope}\n\n\
         The original subterm:\n{original}\n"
    );
    if let Some(context) = context {
        prompt += &format!("\nIts local context:\n{context}");
    }
    prompt
}

/// The JSON schema of a model reply.
fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {"replacement": {"type": "string"}},
        "required": ["replacement"],
    })
}

/// A model reply.
#[derive(Deserialize)]
struct Answer {
    replacement: String,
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
pub(crate) struct Local {
    pub(crate) arm: Arm,
    pub(crate) ollama: Option<Ollama>,
    pub(crate) output: PathBuf,
    pub(crate) journal: Rc<RefCell<Journal>>,
    /// Hashes of the seeds and of every checked mutant.
    pub(crate) seen: HashSet<String>,
    /// The intents that requests draw from.
    pub(crate) intents: Vec<Intent>,
}

impl Local {
    /// Proposes a replacement, or records in `attempt` why there is none.
    fn propose(&self, graph: &Graph, attempt: &mut Attempt) -> Result<Option<Term>> {
        let (depth, seed) = (attempt.site.depth, attempt.seed);
        let mut rand = StdRand::with_seed(seed.into());
        let ollama = match (self.arm, &self.ollama) {
            (Arm::Random, _) => {
                return random::replacement(&mut rand, graph, &attempt.site).map(Some);
            }
            (Arm::Structured, _) => {
                let intent = attempt.intent;
                return Ok(
                    match structured::replacement(&mut rand, graph, &attempt.site, intent)? {
                        Some(edit) => {
                            attempt.edit = Some(edit.family.to_owned());
                            Some(edit.term.anonymous())
                        }
                        None => attempt.refuse(
                            Disposition::Unchanged,
                            format!("no {intent} edit applies at the site"),
                        ),
                    },
                );
            }
            (_, Some(ollama)) => ollama,
            (_, None) => return Err("a model arm has no Ollama client".into()),
        };
        let (original, context) = graph.context(&attempt.site)?;
        let prompt = prompt(
            &original,
            (self.arm == Arm::Typed).then_some(context.as_str()),
            depth,
        );
        let hash = sha256(prompt.as_bytes());
        fs::write(
            self.output.join("prompts").join(format!("{hash}.txt")),
            &prompt,
        )?;
        attempt.prompt = Some(hash);
        let reply = match ollama.generate(&prompt, &schema(), seed) {
            Ok(reply) => reply,
            Err(error) => return Ok(attempt.refuse(Disposition::Failed, error)),
        };
        attempt.tokens = Some([reply.prompt_tokens, reply.output_tokens]);
        let parsed = serde_json::from_str::<Answer>(&reply.text)
            .map_err(Into::into)
            .and_then(|answer| term::parse(&answer.replacement));
        attempt.reply = Some(reply.text);
        Ok(match parsed {
            _ if reply.truncated => {
                attempt.refuse(Disposition::Failed, "the reply reached the token limit")
            }
            Err(error) => attempt.refuse(Disposition::Invalid, error),
            Ok(term) => Some(term.anonymous()),
        })
    }
}

/// Adds `term` at the attempt's site: the edited export, or `None` with
/// the disposition recorded.
fn edit(mut graph: Graph, term: &Term, attempt: &mut Attempt) -> Result<Option<Vec<u8>>> {
    let new = match graph.insert(term, attempt.site.depth.into()) {
        Ok(new) => new,
        Err(error) if error.is::<OutOfScope>() => {
            attempt.refuse(Disposition::OutOfScope, error);
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    attempt.replacement = Some(graph.render(new, 0, 1200)?);
    let edited = graph.replace(&attempt.site, new)?;
    if edited.is_none() {
        attempt.disposition = Disposition::Unchanged;
    }
    Ok(edited)
}

impl Named for Local {
    fn name(&self) -> &Cow<'static, str> {
        static NAME: Cow<'static, str> = Cow::Borrowed("local");
        &NAME
    }
}

impl<S: HasRand> Mutator<BytesInput, S> for Local {
    fn mutate(
        &mut self,
        state: &mut S,
        input: &mut BytesInput,
    ) -> std::result::Result<MutationResult, Error> {
        let graph = Graph::parse(input.as_ref()).map_err(failure)?;
        let mut sites = graph.sites().map_err(failure)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_typed_arm_sees_the_context() {
        let context = "Expected type: #1\n#0 a : #1\n#1 α : Type\n";
        let minimal = prompt("#0", None, 2);
        let typed = prompt("#0", Some(context), 2);
        assert!(
            typed.starts_with(&minimal),
            "the arms share instructions and subterm"
        );
        assert!(!minimal.contains("local context"));
        assert!(typed.ends_with(context));
        assert!(minimal.contains("The original subterm:\n#0\n"));
        assert!(minimal.contains("Variables #0 to #1 are bound outside the subterm"));
        assert!(prompt("#0", None, 0).contains("No variables are bound outside the subterm"));
    }
}
