//! The model interface and the Lean fragments sent as prompts.

use serde::Deserialize;

use crate::{
    Result,
    arms::{Arm, Intent},
    lean::{Prepared, SiteKind},
};

/// A live model or a replay of its replies. The campaign checks the model's
/// digest before the first request and again after the last.
pub trait Model {
    fn digest(&self) -> Result<String>;
    fn generate(&mut self, prompt: &str, seed: u32) -> Result<Reply>;
}

/// A generation reply in Ollama's non-streaming response format.
#[derive(Debug, Deserialize)]
pub struct Reply {
    #[serde(rename = "response")]
    pub text: String,
    pub done: bool,
    pub done_reason: Option<String>,
    #[serde(rename = "prompt_eval_count")]
    pub prompt_tokens: Option<u64>,
    #[serde(rename = "eval_count")]
    pub output_tokens: Option<u64>,
}

impl Reply {
    pub fn tokens(&self) -> Option<[u64; 2]> {
        Some([self.prompt_tokens?, self.output_tokens?])
    }

    pub fn truncated(&self) -> bool {
        self.done_reason.as_deref() == Some("length")
    }
}

/// The goal of each intent, the routes it can take and how a replacement
/// scores, one comment line per sentence.
fn goal(intent: Intent) -> &'static str {
    match intent {
        Intent::Same => {
            "-- Replace the right-hand side of the example with a different term that has the same value, so that the declaration is still accepted.\n\
             -- The kernel must show that your term is definitionally equal to the original, for example by beta reduction, unfolding a definition, a `let`, a recursor applied to a constructor, a projection of a structure value, eta expansion or proof irrelevance.\n\
             -- Your replacement scores when the kernel accepts it after checking work that the original did not need.\n"
        }
        Intent::Near => {
            "-- Replace the right-hand side of the example with a term that is nearly the same but differs in one small detail, such as one argument, variable, constant, literal or universe level.\n\
             -- The kernel will usually reject it, which is expected.\n\
             -- Your replacement scores by how much checking the kernel does before it finds the difference, so keep the rest of the term well typed.\n"
        }
        Intent::Boundary => {
            "-- Replace the right-hand side of the example with a term at the boundary of one of the kernel's typing rules, such as universe levels (`max`, `imax`, `Prop` and `Type`), the impredicativity of `Prop`, elimination from a proposition into data, or projections.\n\
             -- Your replacement scores when whether the kernel accepts it depends on exactly how the kernel states the rule.\n"
        }
    }
}

/// Replies copy the examples, so these name no universe variable, no constant
/// but `Eq` and only the core library's notation. Lean infers a `let`'s type
/// from its value, so `minimal`, which sees no types, can still write one.
const SYNTAX: &str = "\
    -- Write Lean terms such as `fun (x : A) => b`, `∀ (x : A), B`, `let x : A := v; b`, application `f a`, `@f a` to give implicit arguments, `Prop`, `Type`, `Sort 2`, constants with their universe levels such as `@Eq.refl.{1}` and projections such as `p.1`.\n\
    -- Give every `fun` and `∀` binder a type; a `let` can leave its type out, as in `let y := v; b`. `_` is only the name of a binder you do not use, never a term, so a `let` still needs a body. For example, `@Eq.refl.{1} A a` proves `@Eq.{1} A a a`.\n\
    -- Notation such as numerals, `+`, `∧` or `if` works where the environment declares what it stands for. Use only constants that the environment declares. Reply with only the replacement Lean term, without its type or Markdown, and keep it short.\n";

fn level_goal(intent: Intent) -> &'static str {
    match intent {
        Intent::Same => {
            "-- Replace the universe level in the final `#check Sort (...)` line with a different level expression that always denotes the same universe, so that the declaration is still accepted.\n\
             -- The kernel must show that your level equals the original, for example by `max` or `imax` normalisation, commutativity or absorption.\n\
             -- Your replacement scores when the kernel accepts it after level-checking work that the original did not need.\n"
        }
        Intent::Near => {
            "-- Replace the universe level in the final `#check Sort (...)` line with a level that is nearly the same but differs in one small detail, such as `+ 1`, `0`, another declared universe variable, or `max` in place of `imax`.\n\
             -- The kernel will usually reject it, which is expected.\n\
             -- Your replacement scores by how much checking the kernel does before it finds the universe difference.\n"
        }
        Intent::Boundary => {
            "-- Replace the universe level in the final `#check Sort (...)` line with a level at the boundary of the kernel's universe rules, such as `0` (`Prop`), `imax` collapsing to `0` when its second argument is `0`, nested `max`/`imax` normalisation or off-by-one offsets.\n\
             -- Your replacement scores when whether the kernel accepts it depends on exactly how the kernel normalises and compares universe levels.\n"
        }
    }
}

const LEVEL_SYNTAX: &str = "\
    -- Write one Lean universe level such as `0`, `1`, `2`, a universe variable declared above, an offset such as `1 + 1`, `max 1 2` or `imax 1 0`.\n\
    -- Use only universe variables that a `universe` command above declares; local term variables and `_` are not universe levels.\n\
    -- Reply with only the replacement universe level, without `Sort` or Markdown, and keep it short.\n";

/// The universe and local variables in scope, declared as typed declares
/// them but without types.
fn names(universes: &[String], locals: &[String]) -> String {
    let declared = match universes {
        [] => String::new(),
        names => format!("universe {}\n", names.join(" ")),
    };
    let locals = match locals {
        [] => String::new(),
        [local] => format!("-- {local} is in scope.\n"),
        [init @ .., last] => format!("-- {} and {last} are in scope.\n", init.join(", ")),
    };
    declared + &locals
}

/// The reply without one Markdown code span or fenced block that encloses all
/// of it. Attempts record the raw reply.
pub fn term_text(reply: &str) -> &str {
    let text = reply.trim();
    let inner = match text.strip_prefix("```") {
        Some(rest) => rest
            .strip_suffix("```")
            .and_then(|body| body.split_once('\n'))
            .map(|(_, inner)| inner)
            .filter(|inner| !inner.contains("```")),
        None => text
            .strip_prefix('`')
            .and_then(|text| text.strip_suffix('`'))
            .filter(|inner| !inner.contains('`')),
    };
    match inner.map(str::trim) {
        Some(inner) if !inner.is_empty() => inner,
        _ => reply,
    }
}

pub fn prompt(prepared: &Prepared, intent: Intent, arm: Arm) -> String {
    let scope = match arm {
        Arm::Minimal => names(&prepared.universes, &prepared.locals),
        Arm::Typed => prepared.context.clone(),
    };
    match prepared.kind {
        SiteKind::Term => {
            let rhs = prepared.original.replace('\n', "\n  ");
            format!(
                "-- You are testing the Lean 4 kernel's type checker.\n{}{SYNTAX}\n{scope}example :=\n  {rhs}\n",
                goal(intent)
            )
        }
        SiteKind::Level => format!(
            "-- You are testing the Lean 4 kernel's universe-level checker.\n{}{LEVEL_SYNTAX}\n{scope}#check Sort ({})\n",
            level_goal(intent),
            prepared.original
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lean::{Root, Site, Step};

    #[test]
    fn paired_fragments_share_only_the_task_and_original() {
        let prepared = Prepared {
            site: Site { declaration: "example".into(), root: Root::Value, depth: 2, path: vec![] },
            kind: SiteKind::Term,
            locals: vec!["x1".into(), "x2".into()],
            original: "@PSigma.{u, v} x1 x2".into(),
            universes: vec!["u".into(), "v".into()],
            context: "universe u v\nvariable (x1 : Sort u) (x2 : x1 → Sort v)\n\n-- Expected type of the replacement\n#check (Sort (max (max 1 u) v))\n\n".into(),
        };
        let scope = "universe u v\n-- x1 and x2 are in scope.\n";
        for intent in Intent::ALL {
            let minimal = prompt(&prepared, intent, Arm::Minimal);
            let typed = prompt(&prepared, intent, Arm::Typed);
            assert!(minimal.contains(scope));
            assert!(!minimal.contains("variable (") && !minimal.contains("#check ("));
            assert!(minimal.contains(SYNTAX) && typed.contains(SYNTAX));
            assert!(typed.contains(&prepared.context));
            assert_eq!(
                minimal.replace(scope, ""),
                typed.replace(&prepared.context, "")
            );
            assert!(minimal.ends_with("example :=\n  @PSigma.{u, v} x1 x2\n"));
            assert!(minimal.contains(goal(intent)));
        }
        let goals: std::collections::BTreeSet<_> = Intent::ALL.map(goal).into();
        assert_eq!(goals.len(), Intent::ALL.len());

        let level = Prepared {
            site: Site {
                declaration: "example".into(),
                root: Root::Value,
                depth: 2,
                path: vec![Step::Function, Step::ConstLevel(0)],
            },
            kind: SiteKind::Level,
            locals: vec!["x1".into(), "x2".into()],
            original: "max u v".into(),
            universes: vec!["u".into(), "v".into()],
            context: "universe u v\nvariable (x1 : Sort u) (x2 : x1 → Sort v)\n\n-- Term whose universe level is being replaced\n#check (@PSigma.{max u v, v})\n\n".into(),
        };
        for intent in Intent::ALL {
            let minimal = prompt(&level, intent, Arm::Minimal);
            let typed = prompt(&level, intent, Arm::Typed);
            assert!(minimal.contains(scope));
            assert!(!minimal.contains("variable (") && !minimal.contains("@PSigma"));
            assert!(minimal.contains(LEVEL_SYNTAX) && typed.contains(LEVEL_SYNTAX));
            assert!(typed.contains(&level.context));
            assert_eq!(
                minimal.replace(scope, ""),
                typed.replace(&level.context, "")
            );
            assert!(minimal.ends_with("#check Sort (max u v)\n"));
            assert!(minimal.contains(level_goal(intent)));
        }
        let level_goals: std::collections::BTreeSet<_> = Intent::ALL.map(level_goal).into();
        assert_eq!(level_goals.len(), Intent::ALL.len());
    }

    #[test]
    fn shared_text_suggests_no_nat_list_or_universe_variable() {
        for text in Intent::ALL
            .map(goal)
            .into_iter()
            .chain(Intent::ALL.map(level_goal))
            .chain([SYNTAX, LEVEL_SYNTAX])
        {
            for name in ["Nat", "nat_lit", "List", "Sort u", ".{u", "max u", "imax u"] {
                assert!(!text.contains(name), "{name} in {text}");
            }
        }
    }

    #[test]
    fn replies_lose_only_a_markdown_wrapper_around_the_whole_term() {
        assert_eq!(term_text("`PUnit.{u}`"), "PUnit.{u}");
        assert_eq!(term_text("```lean\n(x1 x2)\n```"), "(x1 x2)");
        assert_eq!(term_text(" ```\nx1\n```\n"), "x1");
        for kept in [
            "x1",
            "`a` or `b`",
            "`x` = y\n\n(`y`)",
            "```x1```",
            "``",
            "`",
        ] {
            assert_eq!(term_text(kept), kept);
        }
    }

    #[test]
    fn minimal_discloses_only_the_names_in_scope() {
        let locals = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
        assert_eq!(names(&[], &[]), "");
        assert_eq!(names(&[], &locals(&["x1"])), "-- x1 is in scope.\n");
        assert_eq!(
            names(&[], &locals(&["x1", "x2", "x4"])),
            "-- x1, x2 and x4 are in scope.\n"
        );
        assert_eq!(names(&["u_1".into()], &[]), "universe u_1\n");
        assert_eq!(
            names(&["u".into(), "v".into()], &locals(&["x1"])),
            "universe u v\n-- x1 is in scope.\n"
        );
    }
}
