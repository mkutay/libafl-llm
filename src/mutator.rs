//! How one request becomes a mutant, and how it is recorded.
//!
//! The mutator picks a site of the parent, asks the arm for a recipe and
//! applies it. Every request ends as one line of `attempts.jsonl`; a new
//! mutant's line is written after the checkers have judged it.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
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
use serde_json::Value;

use crate::{
    Result,
    checkers::Checked,
    export::{Graph, Site},
    fuzz::{Arm, failure},
    ollama::Ollama,
    recipe::{self, Recipe},
    sha256,
};

/// What became of one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// No usable reply: a transport or HTTP error, or a truncated reply.
    Failed,
    /// The reply is not a recipe.
    Invalid,
    /// The recipe uses a variable out of scope or nests too deeply.
    OutOfScope,
    /// The recipe reproduces the original subterm.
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
    /// The SHA-256 of the prompt, saved in `prompts/`.
    pub prompt: Option<String>,
    pub reply: Option<String>,
    /// Prompt and output tokens.
    pub tokens: Option<[u64; 2]>,
    /// Time spent proposing the recipe, including any model request.
    pub seconds: f64,
    pub recipe: Option<Recipe>,
    pub disposition: Disposition,
    pub error: Option<String>,
    /// The SHA-256 of the mutant, saved in `inputs/` when checked.
    pub mutant: Option<String>,
    pub checked: Option<Checked>,
    /// Whether the mutant joined the corpus.
    pub admitted: bool,
}

impl Attempt {
    fn new(request: usize, parent: String, site: Site, seed: u32) -> Self {
        Self {
            request,
            parent,
            site,
            seed,
            prompt: None,
            reply: None,
            tokens: None,
            seconds: 0.0,
            recipe: None,
            // Replaced before the attempt is recorded.
            disposition: Disposition::Failed,
            error: None,
            mutant: None,
            checked: None,
            admitted: false,
        }
    }

    /// Records why the request produced no recipe.
    fn refuse(&mut self, disposition: Disposition, error: impl ToString) -> Option<Recipe> {
        self.disposition = disposition;
        self.error = Some(error.to_string());
        None
    }
}

/// The model prompt: the grammar, the original subterm and, for the typed
/// arm, its local context.
fn prompt(original: &Value, context: Option<&Value>, depth: u32) -> String {
    let scope = match depth {
        0 => "No bound variables are in scope.".to_owned(),
        _ => format!(
            "Bound variables 0 to {} are in scope; 0 is the nearest binder.",
            depth - 1
        ),
    };
    let mut prompt = format!(
        "You are mutating one subterm of the last declaration in a Lean 4 kernel export, to test the kernel's type checker. Reply with one JSON value and no prose, built from:\n\
         - \"original\": the original subterm;\n\
         - {{\"bvar\": N}}: the bound variable N;\n\
         - {{\"app\": [F, A]}}: F applied to A;\n\
         - {{\"beta\": E}}: (fun x : T => x) E, where T is the subterm's expected type;\n\
         - {{\"let\": E}}: let x : T := E; x.\n\
         {scope} Use at most two operators above any leaf. Prefer a term that differs from the original and makes the kernel work; it may be ill-typed.\n\n\
         The original subterm, as export tables whose expressions, names and universe levels refer to each other by id:\n{original}\n"
    );
    if let Some(context) = context {
        prompt += &format!(
            "\nIts local context in the same form: the expected type, the binders in scope from outermost to innermost, and the types of the constants it uses:\n{context}\n"
        );
    }
    prompt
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
}

impl Local {
    /// Proposes a recipe, or records in `attempt` why there is none.
    fn propose(&self, graph: &Graph, attempt: &mut Attempt) -> Result<Option<Recipe>> {
        let (depth, seed) = (attempt.site.depth, attempt.seed);
        let Some(ollama) = &self.ollama else {
            return Ok(Some(Recipe::random(
                &mut StdRand::with_seed(seed.into()),
                depth,
            )));
        };
        let (original, context) = graph.context(&attempt.site)?;
        let prompt = prompt(
            &original,
            (self.arm == Arm::Typed).then_some(&context),
            depth,
        );
        let hash = sha256(prompt.as_bytes());
        fs::write(
            self.output.join("prompts").join(format!("{hash}.txt")),
            &prompt,
        )?;
        attempt.prompt = Some(hash);
        let reply = match ollama.generate(&prompt, &recipe::schema(depth), seed) {
            Ok(reply) => reply,
            Err(error) => return Ok(attempt.refuse(Disposition::Failed, error)),
        };
        attempt.tokens = Some([reply.prompt_tokens, reply.output_tokens]);
        let parsed = serde_json::from_str::<Recipe>(&reply.text);
        attempt.reply = Some(reply.text);
        Ok(match parsed {
            _ if reply.truncated => {
                attempt.refuse(Disposition::Failed, "the reply reached the token limit")
            }
            Err(error) => attempt.refuse(Disposition::Invalid, error),
            Ok(recipe) if !recipe.fits(depth) => {
                attempt.recipe = Some(recipe);
                attempt.refuse(
                    Disposition::OutOfScope,
                    "a variable is out of scope or the nesting is too deep",
                )
            }
            Ok(recipe) => Some(recipe),
        })
    }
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
        let mut attempt = Attempt::new(
            self.journal.borrow().attempts.len(),
            sha256(input.as_ref()),
            sites.swap_remove(index),
            (state.rand_mut().next() >> 32) as u32,
        );
        let started = Instant::now();
        let recipe = self.propose(&graph, &mut attempt).map_err(failure)?;
        attempt.seconds = started.elapsed().as_secs_f64();
        if let Some(recipe) = recipe {
            attempt.disposition = match graph.apply(&attempt.site, &recipe).map_err(failure)? {
                None => Disposition::Unchanged,
                Some(bytes) => {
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
                    if new {
                        Disposition::Checked
                    } else {
                        Disposition::Duplicate
                    }
                }
            };
            attempt.recipe = Some(recipe);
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
    use serde_json::json;

    use super::*;

    #[test]
    fn only_the_typed_arm_sees_the_context() {
        let original = json!({"expressions": {"1": {"bvar": 0}}});
        let context = json!({"expected_type": 2});
        let minimal = prompt(&original, None, 2);
        let typed = prompt(&original, Some(&context), 2);
        assert!(
            typed.starts_with(&minimal),
            "the arms share instructions and subterm"
        );
        assert!(!minimal.contains("local context"));
        assert!(typed.contains(r#"{"expected_type":2}"#));
        assert!(minimal.contains("Bound variables 0 to 1 are in scope"));
        assert!(prompt(&original, None, 0).contains("No bound variables are in scope"));
    }
}
