//! The random arm: replacements drawn without a model or types.
//!
//! In the spirit of generative type-aware mutation, a replacement combines
//! material that the export already has, but without regard to types: its
//! leaves are the original subterm, the bound variables in scope and the
//! declared constants, joined by application and by identity wrappers at the
//! site's expected type, with at most two operators above any leaf. A
//! constant's universes are zero or the declaration's universe parameters.

use libafl_bolts::rands::Rand;

use crate::{
    Result,
    export::Graph,
    term::{Level, Name, Term},
    typing::Site,
};

/// The most operators allowed above any leaf.
pub const MAX_NESTING: u32 = 2;

/// A random replacement for the subterm at `site`.
pub fn replacement<R: Rand>(rand: &mut R, graph: &Graph, site: &Site) -> Result<Term> {
    let pool = Pool {
        original: graph.subterm(&site.path)?,
        ty: site.ty.clone(),
        depth: site.depth.into(),
        constants: graph.environment(),
        universes: graph.universes(),
    };
    Ok(pool.draw(rand, MAX_NESTING))
}

/// What a replacement is made of.
struct Pool {
    original: u64,
    /// The expected type at the site.
    ty: Term,
    depth: u64,
    constants: Vec<(Name, usize)>,
    universes: Vec<Name>,
}

impl Pool {
    /// A replacement with at most `nesting` operators above any leaf,
    /// choosing uniformly among the forms allowed at each level.
    fn draw<R: Rand>(&self, rand: &mut R, nesting: u32) -> Term {
        let leaves = [true, self.depth > 0, !self.constants.is_empty()];
        let mut forms: Vec<usize> = (0..3).filter(|i| leaves[*i]).collect();
        if nesting > 0 {
            forms.extend(3..6);
        }
        let inner = |rand: &mut R| self.draw(rand, nesting - 1);
        match forms[rand.below_or_zero(forms.len())] {
            0 => Term::Row(self.original),
            1 => Term::Bvar(rand.below_or_zero(self.depth as usize) as u64),
            2 => {
                let (name, params) = &self.constants[rand.below_or_zero(self.constants.len())];
                let levels = (0..*params).map(|_| self.universe(rand)).collect();
                Term::Const(name.clone(), levels)
            }
            3 => Term::app(inner(rand), inner(rand)),
            4 => Term::identity(self.ty.clone(), inner(rand)),
            _ => Term::binding(self.ty.clone(), inner(rand)),
        }
    }

    fn universe<R: Rand>(&self, rand: &mut R) -> Level {
        match rand.below_or_zero(self.universes.len() + 1) {
            0 => Level::Zero,
            i => Level::Param(self.universes[i - 1].clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use libafl_bolts::rands::StdRand;
    use serde_json::json;

    use super::*;
    use crate::{export::Step, export::tests::rows, typing::sites};

    /// `Pair.{u} : Sort u` is declared; `def f.{u} : ∀ (α : Prop), Prop := fun α => α`.
    fn graph() -> Graph {
        rows(&[
            json!({"in": 1, "str": {"pre": 0, "str": "Pair"}}),
            json!({"in": 2, "str": {"pre": 0, "str": "u"}}),
            json!({"il": 1, "param": 2}),
            json!({"ie": 0, "sort": 1}),
            json!({"axiom": {"name": 1, "levelParams": [2], "type": 0}}),
            json!({"ie": 1, "sort": 0}),
            json!({"ie": 2, "bvar": 0}),
            json!({"ie": 3, "forallE": {"name": 0, "type": 1, "body": 1, "binderInfo": "default"}}),
            json!({"ie": 4, "lam": {"name": 0, "type": 1, "body": 2, "binderInfo": "default"}}),
            json!({"def": {"name": 0, "levelParams": [2], "type": 3, "value": 4}}),
        ])
    }

    fn operators(term: &Term) -> u32 {
        match term {
            Term::App(function, argument) => match &**function {
                Term::Lam(_) => 1 + operators(argument),
                _ => 1 + operators(function).max(operators(argument)),
            },
            Term::Let(binding) => 1 + operators(&binding.value),
            _ => 0,
        }
    }

    #[test]
    fn replacements_are_shallow_in_scope_and_use_every_leaf() {
        let graph = graph();
        let sites = sites(&graph).unwrap();
        let site = sites
            .iter()
            .find(|site| site.path == [Step::LamBody])
            .unwrap();
        let mut rand = StdRand::with_seed(7);
        let mut leaves = [false; 3];
        for _ in 0..300 {
            let term = replacement(&mut rand, &graph, site).unwrap();
            assert!(operators(&term) <= MAX_NESTING, "{term:?}");
            graph.clone().insert(&term, 1).unwrap();
            let text = format!("{term:?}");
            leaves[0] |= text.contains("Row(2)");
            leaves[1] |= text.contains("Bvar(0)");
            leaves[2] |= text.contains("Param") && text.contains("Pair");
        }
        assert_eq!(leaves, [true; 3]);
    }
}
