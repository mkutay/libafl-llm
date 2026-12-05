//! The model arms: Gemma 4 under Ollama writes the replacement as text.
//!
//! Both arms give the model the same instructions for the request's intent
//! and the original subterm. `typed` adds the subterm's local context: its
//! expected type, the binders in scope and the types of the constants that
//! the subterm and its type use.

use std::{fs, path::PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use super::Intent;
use crate::{
    Result,
    export::Graph,
    mutator::{Attempt, Disposition},
    ollama::Ollama,
    sha256,
    term::Term,
    text::{parse, render},
    typing::Site,
};

/// Asks the model for replacements and records each exchange.
pub(crate) struct Model {
    pub ollama: Ollama,
    /// Whether the prompt includes the local context.
    pub typed: bool,
    /// Where each prompt is saved, named by its SHA-256.
    pub prompts: PathBuf,
}

impl Model {
    /// The model's replacement for the attempt's site, or `None` with the
    /// reason recorded in `attempt`.
    pub(crate) fn propose(&self, graph: &Graph, attempt: &mut Attempt) -> Result<Option<Term>> {
        let (original, context) = context(graph, &attempt.site)?;
        let context = self.typed.then_some(context.as_str());
        let prompt = prompt(attempt.intent, &original, context, attempt.site.depth);
        let hash = sha256(prompt.as_bytes());
        fs::write(self.prompts.join(format!("{hash}.txt")), &prompt)?;
        attempt.prompt = Some(hash);
        let reply = match self.ollama.generate(&prompt, &schema(), attempt.seed) {
            Ok(reply) => reply,
            Err(error) => return Ok(attempt.refuse(Disposition::Failed, error)),
        };
        attempt.tokens = Some([reply.prompt_tokens, reply.output_tokens]);
        let term = serde_json::from_str::<Answer>(&reply.text)
            .map_err(Into::into)
            .and_then(|answer| parse(&answer.replacement));
        attempt.reply = Some(reply.text);
        Ok(match term {
            _ if reply.truncated => {
                attempt.refuse(Disposition::Failed, "the reply reached the token limit")
            }
            Err(error) => attempt.refuse(Disposition::Invalid, error),
            Ok(term) => Some(term.anonymous()),
        })
    }
}

/// What the model should aim for under each intent, and how its replacement
/// is scored: the first paragraph of the prompt.
fn goal(intent: Intent) -> &'static str {
    match intent {
        Intent::Same => {
            "Replace one subterm of a declaration with a different term that has the same value, so that the declaration is still accepted. The kernel must show that your term is definitionally equal to the original, for example by beta reduction, unfolding a definition, a `let`, a recursor applied to a constructor, a projection of a structure value, eta expansion or proof irrelevance. Your replacement scores when the kernel accepts it after checking work that the original did not need; a term with a different value is rejected and scores nothing."
        }
        Intent::Near => {
            "Replace one subterm of a declaration with a term that is nearly the same but differs in one small detail, such as one argument, variable, constant, literal or universe level. The kernel will usually reject it, which is expected. Your replacement scores by how much checking the kernel does before it finds the difference, so keep the rest of the term well typed."
        }
        Intent::Boundary => {
            "Replace one subterm of a declaration with a term at the boundary of one of the kernel's typing rules, such as universe levels (`max`, `imax`, `Prop` and `Type`), the impredicativity of `Prop`, elimination from a proposition into data, or projections. Your replacement scores when whether the kernel accepts it depends on exactly how the kernel states the rule."
        }
        Intent::Cost => {
            "Replace one subterm of a declaration with a term that has the same value but costs the kernel much more work to check, for example through repeated reduction, definitions to unfold again and again, or arithmetic on literals. Your replacement scores by how much work the kernel does while still accepting the declaration, so it must keep the value."
        }
    }
}

/// The prompt: the goal of the intent, the notation, the original subterm
/// with its scope and, for the typed arm, its local context.
fn prompt(intent: Intent, original: &str, context: Option<&str>, depth: u32) -> String {
    let scope = match depth {
        0 => "No variables are bound outside the subterm.".to_owned(),
        _ => format!(
            "Variables #0 to #{} are bound outside the subterm; #0 is the nearest binder.",
            depth - 1
        ),
    };
    let mut prompt = format!(
        "You are testing the Lean 4 kernel's type checker. {}\n\n\
         Write the replacement as a Lean core term in the notation of the original: `fun (x : A) => b`, `∀ (x : A), B`, `let x : A := v; b`, application `f a`, `Prop`, `Type`, `Sort u`, constants with their universes such as `List.nil.{{u}}`, numerals, string literals and projections such as `(p : Prod).1`. There is no elaboration: every argument is explicit, including type and instance arguments, and there is no other notation; for example, `Eq.refl.{{1}} Nat 0` proves `Eq.{{1}} Nat 0 0`. Write a variable bound inside your term by its name and one bound outside it as #N. Your term replaces the whole original subterm, so a variable that the original binds is out of scope unless your term binds it again, and it must differ from the original. Use only constants that the environment declares, and keep the replacement short.\n\n\
         Reply with JSON {{\"replacement\": \"<term>\"}} and nothing else.\n\n\
         {scope}\n\n\
         The original subterm:\n{original}\n",
        goal(intent)
    );
    if let Some(context) = context {
        prompt += &format!("\nIts local context:\n{context}");
    }
    prompt
}

/// The JSON schema that constrains a reply.
fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {"replacement": {"type": "string"}},
        "required": ["replacement"],
    })
}

#[derive(Deserialize)]
struct Answer {
    replacement: String,
}

/// The original subterm and its local context as text: the expected type,
/// the binders in scope and the types of up to 12 constants that the
/// subterm and its type use. A variable bound outside the subterm is
/// written `#N`, its de Bruijn index at the site.
pub fn context(graph: &Graph, site: &Site) -> Result<(String, String)> {
    let current = graph.subterm(&site.path)?;
    let binders = graph.scope(&site.path)?;
    let original = render(graph, current, 0, 1200)?;
    // An inferred type need not be a row of the parent. It is rendered from a
    // copy, so that preparing a prompt adds no rows to the mutant.
    let scratch;
    let (types, ty) = match &site.ty {
        Term::Row(row) => (graph, *row),
        ty => {
            let mut copy = graph.clone();
            let row = copy.insert(ty, site.depth.into())?;
            scratch = copy;
            (&scratch, row)
        }
    };
    let mut context = format!("Expected type: {}\n", render(types, ty, 0, 600)?);
    if !binders.is_empty() {
        context += "Bound variables, nearest first:\n";
    }
    let depth = binders.len();
    for (i, ty) in binders.iter().enumerate().rev() {
        // Binder i's type lies outside binders i and later, so its free
        // variables are shifted to their index at the site.
        let ty = render(graph, *ty, (depth - i) as u64, 400)?;
        context += &format!("#{} : {ty}\n", depth - 1 - i);
    }
    let mut constants = Vec::new();
    let used = types.used_constants(&[current, ty], 160)?;
    for (id, constant) in used
        .into_iter()
        .filter_map(|id| Some((id, graph.constant_named(id)?)))
        .take(12)
    {
        let params: Vec<String> = graph
            .names(&constant.level_params)
            .iter()
            .map(ToString::to_string)
            .collect();
        let universes = if params.is_empty() {
            String::new()
        } else {
            format!(".{{{}}}", params.join(", "))
        };
        let ty = render(graph, constant.ty, 0, 400)?;
        constants.push(format!("{}{universes} : {ty}\n", graph.name(id)));
    }
    if !constants.is_empty() {
        context += "Constants used:\n";
        context += &constants.concat();
    }
    Ok((original, context))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{export::Step, export::tests::rows, typing::sites};

    /// `def id : ∀ (α : Type), α → α := fun α a => a`, with `let` in its body.
    fn identity_with_let() -> Graph {
        rows(&[
            json!({"in": 1, "str": {"pre": 0, "str": "α"}}),
            json!({"in": 2, "str": {"pre": 0, "str": "a"}}),
            json!({"in": 3, "str": {"pre": 0, "str": "x"}}),
            json!({"il": 1, "succ": 0}),
            json!({"ie": 0, "sort": 1}),
            json!({"ie": 1, "bvar": 0}),
            json!({"ie": 2, "bvar": 1}),
            json!({"ie": 3, "forallE": {"name": 2, "type": 1, "body": 2, "binderInfo": "default"}}),
            json!({"ie": 4, "forallE": {"name": 1, "type": 0, "body": 3, "binderInfo": "default"}}),
            json!({"ie": 5, "letE": {"name": 3, "type": 2, "value": 1, "body": 1, "nondep": false}}),
            json!({"ie": 6, "lam": {"name": 2, "type": 1, "body": 5, "binderInfo": "default"}}),
            json!({"ie": 7, "lam": {"name": 1, "type": 0, "body": 6, "binderInfo": "default"}}),
            json!({"def": {"name": 0, "type": 4, "value": 7}}),
        ])
    }

    #[test]
    fn only_the_typed_arm_sees_the_context() {
        let context = "Expected type: #1\n#0 a : #1\n#1 α : Type\n";
        let minimal = prompt(Intent::Same, "#0", None, 2);
        let typed = prompt(Intent::Same, "#0", Some(context), 2);
        assert!(
            typed.starts_with(&minimal),
            "the arms share instructions and subterm"
        );
        assert!(!minimal.contains("local context"));
        assert!(typed.ends_with(context));
        assert!(minimal.contains("The original subterm:\n#0\n"));
        assert!(minimal.contains("Variables #0 to #1 are bound outside the subterm"));
        assert!(
            prompt(Intent::Same, "#0", None, 0)
                .contains("No variables are bound outside the subterm")
        );
    }

    #[test]
    fn intents_change_only_the_goal() {
        let prompts = Intent::ALL.map(|intent| prompt(intent, "#0", None, 1));
        for (intent, prompt) in Intent::ALL.into_iter().zip(&prompts) {
            let rest = prompt.replacen(goal(intent), "", 1);
            assert_eq!(rest, prompts[0].replacen(goal(Intent::Same), "", 1));
        }
        let goals: std::collections::BTreeSet<_> = Intent::ALL.map(goal).into();
        assert_eq!(goals.len(), 4);
    }

    #[test]
    fn context_names_bound_variables_by_their_index_at_the_site() {
        let graph = identity_with_let();
        let sites = sites(&graph).unwrap();
        let context = |path: &[Step]| {
            let site = sites.iter().find(|site| site.path == path).unwrap();
            super::context(&graph, site).unwrap()
        };
        use Step::*;
        assert_eq!(
            context(&[LamBody, LamBody, LetValue]),
            (
                "#0".to_owned(),
                "Expected type: #1\nBound variables, nearest first:\n#0 : #1\n#1 : Type\n"
                    .to_owned()
            )
        );
        assert_eq!(
            context(&[LamBody, LamBody, LetBody]).1,
            "Expected type: #2\nBound variables, nearest first:\n#0 : #2\n#1 : #2\n#2 : Type\n"
        );
    }
}
