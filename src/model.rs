//! The whole user message is a Lean fragment. Both arms use the same
//! instructions and right-hand side, elaborated in the same private scope.

use crate::{
    Result,
    arms::{Arm, Intent},
    export::Graph,
    lean::{Frontend, Prepared},
    typing::Site,
};
use std::collections::HashMap;

/// Prepare each parent once, before admitting it to the scheduler.
pub(crate) struct Parents {
    pub(crate) frontend: Frontend,
    pub(crate) sites: HashMap<String, Vec<Prepared>>,
}

impl Parents {
    pub(crate) fn prepare(
        &mut self,
        hash: String,
        graph: &Graph,
        sites: Vec<Site>,
    ) -> Result<usize> {
        let eligible = self.frontend.prepare_sites(graph, sites)?;
        let count = eligible.len();
        if count > 0 {
            self.sites.insert(hash, eligible);
        }
        Ok(count)
    }
}

fn goal(intent: Intent) -> &'static str {
    match intent {
        Intent::Same => "that is definitionally equal to it.",
        Intent::Near => "that differs in one small detail, such as an argument or variable.",
        Intent::Boundary => "that tests a typing boundary, such as a universe level or projection.",
        Intent::Cost => "that is definitionally equal but takes more work to check.",
    }
}

fn names(depth: u32) -> String {
    match depth {
        0 => String::new(),
        1 => "-- x1 is in scope.\n".into(),
        n => {
            let locals = (1..n).map(|i| format!("x{i}")).collect::<Vec<_>>();
            format!("-- {} and x{n} are in scope.\n", locals.join(", "))
        }
    }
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
        Arm::Minimal => names(prepared.site.depth),
        Arm::Typed => prepared.context.clone(),
    };
    let rhs = prepared.original.replace('\n', "\n  ");
    format!(
        "-- Replace the right-hand side of the example with a different term\n\
         -- {} Return only the replacement Lean term.\n\n{scope}example :=\n  {rhs}\n",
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
            site: Site { depth: 2, path: vec![], ty: Term::Row(0) },
            original: "@PSigma.{u, v} x1 x2".into(),
            context: "universe u v\nvariable (x1 : Sort u) (x2 : x1 → Sort v)\n\n-- Expected type of the replacement\n#check (Sort (max (max 1 u) v))\n\n".into(),
        };
        for intent in Intent::ALL {
            let minimal = prompt(&prepared, intent, Arm::Minimal);
            let typed = prompt(&prepared, intent, Arm::Typed);
            assert!(minimal.contains("-- x1 and x2 are in scope.\n"));
            assert!(!minimal.contains("Sort"));
            assert!(typed.contains(&prepared.context));
            assert_eq!(
                minimal.replace("-- x1 and x2 are in scope.\n", ""),
                typed.replace(&prepared.context, "")
            );
            assert!(minimal.ends_with("example :=\n  @PSigma.{u, v} x1 x2\n"));
            assert!(minimal.contains(goal(intent)));
        }
        let goals: std::collections::BTreeSet<_> = Intent::ALL.map(goal).into();
        assert_eq!(goals.len(), Intent::ALL.len());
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
        assert_eq!(names(0), "");
        assert_eq!(names(1), "-- x1 is in scope.\n");
        assert_eq!(names(3), "-- x1, x2 and x3 are in scope.\n");
    }
}
