//! The whole user message is a Lean fragment. Both arms use the same
//! instructions and right-hand side, elaborated in the same private scope.

use crate::{
    Result,
    arms::{Arm, Intent},
    export::Graph,
    lean::{Frontend, Prepared},
    term::Name,
    typing::Site,
};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

#[derive(Clone, Copy, Default)]
pub(crate) struct Counts {
    pub(crate) targets: usize,
    pub(crate) sites: usize,
}

impl Counts {
    pub(crate) fn of<T>(groups: &[Vec<T>]) -> Self {
        Self {
            targets: groups.len(),
            sites: groups.iter().map(Vec::len).sum(),
        }
    }
}

pub(crate) struct Parent {
    pub(crate) roots: Rc<HashSet<Name>>,
    pub(crate) targets: Vec<Vec<Prepared>>,
}

/// Prepare each parent once, before admitting it to the scheduler.
pub(crate) struct Parents {
    pub(crate) frontend: Frontend,
    pub(crate) entries: HashMap<String, Parent>,
}

impl Parents {
    pub(crate) fn prepare(
        &mut self,
        hash: String,
        roots: Rc<HashSet<Name>>,
        graph: Graph,
        targets: Vec<Vec<Site>>,
    ) -> Result<Counts> {
        let eligible = self.frontend.prepare(graph, targets)?;
        let counts = Counts::of(&eligible);
        if !eligible.is_empty() {
            self.entries.insert(
                hash,
                Parent {
                    roots,
                    targets: eligible,
                },
            );
        }
        Ok(counts)
    }
}

/// The goal of each intent, the routes it can take and how a replacement
/// scores, one comment line per sentence.
fn goal(intent: Intent) -> &'static str {
    match intent {
        Intent::Same => {
            "-- Replace the right-hand side of the example with a different term that has the same value, so that the declaration is still accepted.\n\
             -- The kernel must show that your term is definitionally equal to the original, for example by beta reduction, unfolding a definition, a `let`, a recursor applied to a constructor, a projection of a structure value, eta expansion or proof irrelevance.\n\
             -- Your replacement scores when the kernel accepts it after checking work that the original did not need. A term with a different value is rejected and scores nothing.\n"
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
        Intent::Cost => {
            "-- Replace the right-hand side of the example with a term that has the same value but makes the kernel do more work to check it, for example by reducing a `let` or a function application, unfolding a definition, or computing with literals that this file already uses.\n\
             -- Your replacement scores when the kernel accepts it after work that the original did not need, so it must keep the value. One such step is enough: a long or repetitive reply is cut off and scores nothing.\n"
        }
    }
}

/// The environment holds only the export's declarations, so notation and
/// numerals that need other declarations do not elaborate. Replies copy the
/// examples, so these name no universe variable and no constant but `Eq`.
/// Lean infers a `let`'s type from its value, so `minimal`, which sees no
/// types, can still write one.
const SYNTAX: &str = "\
    -- There is no notation. Write core Lean: `fun (x : A) => b`, `∀ (x : A), B`, `let x : A := v; b`, application `f a`, `@f a` to give implicit arguments, `Prop`, `Type`, `Sort 2`, constants with their universe levels such as `@Eq.refl.{1}` and projections such as `p.1`.\n\
    -- Give every `fun` and `∀` binder a type; a `let` can leave its type out, as in `let y := v; b`. `_` is only the name of a binder you do not use, never a term, so a `let` still needs a body. There are no operators such as `+` or `∧`; for example, `@Eq.refl.{1} A a` proves `@Eq.{1} A a a`.\n\
    -- Use only constants that the environment declares. Reply with only the replacement Lean term, without its type or Markdown, and keep it short.\n";

/// The universe and local variables in scope, declared as typed declares
/// them but without types.
fn names(universes: &[String], depth: u32) -> String {
    let declared = match universes {
        [] => String::new(),
        names => format!("universe {}\n", names.join(" ")),
    };
    let locals = match depth {
        0 => String::new(),
        1 => "-- x1 is in scope.\n".into(),
        n => {
            let locals = (1..n).map(|i| format!("x{i}")).collect::<Vec<_>>();
            format!("-- {} and x{n} are in scope.\n", locals.join(", "))
        }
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
        Arm::Minimal => names(&prepared.universes, prepared.site.depth),
        Arm::Typed => prepared.context.clone(),
    };
    let rhs = prepared.original.replace('\n', "\n  ");
    format!(
        "-- You are testing the Lean 4 kernel's type checker.\n{}{SYNTAX}\n{scope}example :=\n  {rhs}\n",
        goal(intent)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{term::Term, typing::Site};

    #[test]
    fn paired_fragments_share_only_the_task_and_original() {
        let prepared = Prepared {
            site: Site { declaration: Default::default(), depth: 2, path: vec![], ty: Term::Row(0) },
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
    }

    #[test]
    fn shared_text_suggests_no_nat_list_or_universe_variable() {
        for text in Intent::ALL.map(goal).into_iter().chain([SYNTAX]) {
            for name in ["Nat", "nat_lit", "List", "Sort u", ".{u"] {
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
        assert_eq!(names(&[], 0), "");
        assert_eq!(names(&[], 1), "-- x1 is in scope.\n");
        assert_eq!(names(&[], 3), "-- x1, x2 and x3 are in scope.\n");
        assert_eq!(names(&["u_1".into()], 0), "universe u_1\n");
        assert_eq!(
            names(&["u".into(), "v".into()], 1),
            "universe u v\n-- x1 is in scope.\n"
        );
    }
}
