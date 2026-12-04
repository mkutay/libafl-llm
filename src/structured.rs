//! The structured arm's replacements: one mechanical edit of the request's
//! intended kind, built from the site's type and the export.
//!
//! - [`Intent::Same`] keeps the value up to definitional equality: an
//!   identity application (`beta`) or `let` (`zeta`) around the subterm, an
//!   eta expansion of a function (`eta`), the subterm with its head
//!   definition or theorem unfolded (`delta`), a structure value rebuilt from
//!   its projections (`struct_eta`), or a numeral written with `Nat.succ` or
//!   `Nat.zero`, or back (`literal`).
//! - [`Intent::Near`] changes one leaf of the subterm to another of its kind:
//!   a variable, a constant with as many universe parameters, a sort one
//!   level up or down, or a literal (`leaf`).
//! - [`Intent::Boundary`] rewrites one universe level of the subterm into an
//!   equivalent form, a larger one, `imax l 0` or another universe parameter
//!   (`level`). A subterm without levels gets the rewrite in the type of an
//!   identity application around it (`level_annotation`).
//! - [`Intent::Cost`] nests 16, 64 or 256 identity applications
//!   (`beta_ladder`) or `let`s (`let_ladder`) around the subterm.
//!
//! The arm chooses uniformly among the edits that apply at the site. Edits
//! that change the subterm's inside copy it whole, so they apply only to a
//! subterm small enough to copy.

use libafl_bolts::rands::Rand;

use crate::{
    Result,
    export::{Graph, Site},
    mutator::Intent,
    term::{Binder, BinderInfo, Let, Level, Name, Part, Substitution, Term, TypeBudget},
};

/// The numbers of wrappers in a cost ladder.
/// Deeper terms overflow the recursive printing and insertion of terms.
pub const LADDERS: [usize; 3] = [16, 64, 256];

/// A mechanical edit: its family and the replacement for the subterm.
#[derive(Debug)]
pub struct Edit {
    pub family: &'static str,
    pub term: Term,
}

/// An edit of `intent` for the subterm at `site`, or `None` if none applies.
pub fn replacement<R: Rand>(
    rand: &mut R,
    graph: &Graph,
    site: &Site,
    intent: Intent,
) -> Result<Option<Edit>> {
    let edits = Edits::new(graph, site)?;
    Ok(match intent {
        Intent::Same => {
            let mut same = edits.same()?;
            (!same.is_empty()).then(|| same.swap_remove(rand.below_or_zero(same.len())))
        }
        Intent::Near => edits.near(rand),
        Intent::Boundary => edits.boundary(rand),
        Intent::Cost => Some(edits.cost(rand)),
    })
}

struct Edits<'a> {
    graph: &'a Graph,
    site: &'a Site,
    original: u64,
    /// The subterm, if it is small enough to copy.
    copy: Option<Term>,
    /// The site's type, if it is small enough to copy.
    ty: Option<Term>,
}

impl<'a> Edits<'a> {
    fn new(graph: &'a Graph, site: &'a Site) -> Result<Self> {
        let original = graph.original(site)?;
        Ok(Self {
            graph,
            site,
            original,
            copy: graph.term(original),
            ty: match &site.ty {
                Term::Row(row) => graph.term(*row),
                ty => Some(ty.clone()),
            },
        })
    }

    /// Every edit of [`Intent::Same`] that applies.
    fn same(&self) -> Result<Vec<Edit>> {
        let original = Term::Row(self.original);
        let ty = &self.site.ty;
        let mut edits = vec![
            edit("beta", identity(ty.clone(), original.clone())),
            edit("zeta", binding(ty.clone(), original)),
        ];
        edits.extend(self.eta());
        edits.extend(self.delta()?);
        edits.extend(self.struct_eta());
        edits.extend(self.literal());
        Ok(edits)
    }

    /// `fun (x : A) => e x` for a function `e : ∀ (x : A), B`.
    fn eta(&self) -> Option<Edit> {
        let Some(Term::Pi(pi)) = &self.ty else {
            return None;
        };
        let lifted = Substitution::Lift(1).apply(self.copy.as_ref()?, &mut TypeBudget::large())?;
        Some(edit(
            "eta",
            Term::Lam(Binder {
                name: Name::default(),
                info: pi.info,
                ty: pi.ty.clone(),
                body: Box::new(app(lifted, Term::Bvar(0))),
            }),
        ))
    }

    /// The subterm with its head constant replaced by that constant's value.
    fn delta(&self) -> Result<Option<Edit>> {
        let (head, arguments) = self.graph.spine(self.original)?;
        let Some(Term::Const(name, levels)) = self.graph.term(head) else {
            return Ok(None);
        };
        let Some((params, value)) = self.graph.definition(&name) else {
            return Ok(None);
        };
        // A value is closed, so it can be used in place when its universes are unchanged.
        let unchanged = params
            .iter()
            .cloned()
            .map(Level::Param)
            .eq(levels.iter().cloned());
        let value = if unchanged {
            Some(Term::Row(value))
        } else {
            self.graph.term(value).and_then(|value| {
                Substitution::Levels(&params, &levels).apply(&value, &mut TypeBudget::large())
            })
        };
        Ok(value.map(|value| {
            let term = arguments.into_iter().fold(value, |function, argument| {
                app(function, Term::Row(argument))
            });
            edit("delta", term)
        }))
    }

    /// `S.mk params e.1 … e.n` for a value `e` of structure `S params`.
    fn struct_eta(&self) -> Option<Edit> {
        let (head, params) = unapply(self.ty.as_ref()?);
        let Term::Const(name, levels) = head else {
            return None;
        };
        let structure = self.graph.structure(name, levels)?;
        if params.len() != structure.params {
            return None;
        }
        let constructor = Term::Const(structure.constructor, levels.clone());
        let term = params.into_iter().cloned().fold(constructor, app);
        let fields = (0..structure.fields as u64)
            .map(|i| Term::Proj(name.clone(), i, Box::new(Term::Row(self.original))));
        Some(edit("struct_eta", fields.fold(term, app)))
    }

    /// A numeral `n + 1` written as `Nat.succ n`, `0` as `Nat.zero`, or back.
    fn literal(&self) -> Option<Edit> {
        let nat = |part: &str| Name(vec![Part::Str("Nat".into()), Part::Str(part.into())]);
        let constant = |part: &str| {
            let name = nat(part);
            self.graph
                .is_constant(&name)
                .then(|| Term::Const(name, Vec::new()))
        };
        let term = match self.copy.as_ref()? {
            Term::Nat(digits) => match digits.parse::<u128>().ok()? {
                0 => constant("zero")?,
                n => app(constant("succ")?, Term::Nat((n - 1).to_string())),
            },
            Term::Const(name, levels) if *name == nat("zero") && levels.is_empty() => {
                Term::Nat("0".into())
            }
            Term::App(function, argument) => match (&**function, &**argument) {
                (Term::Const(name, levels), Term::Nat(digits))
                    if *name == nat("succ") && levels.is_empty() =>
                {
                    Term::Nat(digits.parse::<u128>().ok()?.checked_add(1)?.to_string())
                }
                _ => return None,
            },
            _ => return None,
        };
        Some(edit("literal", term))
    }

    /// The subterm with one leaf changed to another of its kind.
    fn near<R: Rand>(&self, rand: &mut R) -> Option<Edit> {
        let mut copy = self.copy.clone()?;
        let mut found = Vec::new();
        leaves(&mut copy, 0, &mut found);
        let environment = self.graph.environment();
        let mut changes: Vec<_> = found
            .into_iter()
            .map(|(leaf, inner)| {
                let scope = u64::from(self.site.depth) + inner;
                let others = alternatives(leaf, scope, &environment);
                (leaf, others)
            })
            .filter(|(_, others)| !others.is_empty())
            .collect();
        if changes.is_empty() {
            return None;
        }
        let (leaf, mut others) = changes.swap_remove(rand.below_or_zero(changes.len()));
        *leaf = others.swap_remove(rand.below_or_zero(others.len()));
        Some(edit("leaf", copy))
    }

    /// The subterm, or the type of an identity application around it, with
    /// one universe level rewritten.
    fn boundary<R: Rand>(&self, rand: &mut R) -> Option<Edit> {
        let universes = self.graph.universes();
        let mut rewrite = |term: &mut Term| {
            let mut found = Vec::new();
            levels(term, &mut found);
            if found.is_empty() {
                return false;
            }
            let level = found.swap_remove(rand.below_or_zero(found.len()));
            let mut forms = rewrites(level, &universes);
            *level = forms.swap_remove(rand.below_or_zero(forms.len()));
            true
        };
        if let Some(mut copy) = self.copy.clone()
            && rewrite(&mut copy)
        {
            return Some(edit("level", copy));
        }
        let mut ty = self.ty.clone()?;
        rewrite(&mut ty).then(|| edit("level_annotation", identity(ty, Term::Row(self.original))))
    }

    /// The subterm inside a ladder of identity applications or `let`s.
    fn cost<R: Rand>(&self, rand: &mut R) -> Edit {
        let rungs = LADDERS[rand.below_or_zero(LADDERS.len())];
        let lets = rand.below_or_zero(2) == 1;
        let ty = &self.site.ty;
        let mut term = Term::Row(self.original);
        for _ in 0..rungs {
            term = if lets {
                binding(ty.clone(), term)
            } else {
                identity(ty.clone(), term)
            };
        }
        edit(if lets { "let_ladder" } else { "beta_ladder" }, term)
    }
}

fn edit(family: &'static str, term: Term) -> Edit {
    Edit { family, term }
}

fn app(function: Term, argument: Term) -> Term {
    Term::App(Box::new(function), Box::new(argument))
}

/// `(fun (x : ty) => x) value`.
fn identity(ty: Term, value: Term) -> Term {
    app(
        Term::Lam(Binder {
            name: Name::default(),
            info: BinderInfo::Default,
            ty: Box::new(ty),
            body: Box::new(Term::Bvar(0)),
        }),
        value,
    )
}

/// `let x : ty := value; x`.
fn binding(ty: Term, value: Term) -> Term {
    Term::Let(Let {
        name: Name::default(),
        ty: Box::new(ty),
        value: Box::new(value),
        body: Box::new(Term::Bvar(0)),
        nondep: false,
    })
}

/// The head of an application and its arguments in order.
fn unapply(mut term: &Term) -> (&Term, Vec<&Term>) {
    let mut arguments = Vec::new();
    while let Term::App(function, argument) = term {
        arguments.push(&**argument);
        term = function;
    }
    arguments.reverse();
    (term, arguments)
}

/// The leaves of `term`, each with the number of binders above it in `term`.
fn leaves<'a>(term: &'a mut Term, inner: u64, found: &mut Vec<(&'a mut Term, u64)>) {
    match term {
        Term::App(function, argument) => {
            leaves(function, inner, found);
            leaves(argument, inner, found);
        }
        Term::Lam(binder) | Term::Pi(binder) => {
            leaves(&mut binder.ty, inner, found);
            leaves(&mut binder.body, inner + 1, found);
        }
        Term::Let(binding) => {
            leaves(&mut binding.ty, inner, found);
            leaves(&mut binding.value, inner, found);
            leaves(&mut binding.body, inner + 1, found);
        }
        Term::Proj(_, _, value) => leaves(value, inner, found),
        _ => found.push((term, inner)),
    }
}

/// The leaves of the same kind that could replace `leaf` with `scope`
/// variables in scope.
fn alternatives(leaf: &Term, scope: u64, environment: &[(Name, usize)]) -> Vec<Term> {
    match leaf {
        Term::Bvar(index) => (0..scope).filter(|i| i != index).map(Term::Bvar).collect(),
        Term::Const(name, levels) => environment
            .iter()
            .filter(|(other, params)| other != name && *params == levels.len())
            .map(|(other, _)| Term::Const(other.clone(), levels.clone()))
            .collect(),
        Term::Sort(level) => {
            let mut sorts = vec![Term::Sort(Level::Succ(Box::new(level.clone())))];
            if let Level::Succ(lower) = level {
                sorts.push(Term::Sort((**lower).clone()));
            }
            sorts
        }
        Term::Nat(digits) => {
            let Ok(n) = digits.parse::<u128>() else {
                return Vec::new();
            };
            let near = [n.checked_add(1), n.checked_sub(1)];
            near.into_iter()
                .flatten()
                .map(|n| Term::Nat(n.to_string()))
                .collect()
        }
        Term::Str(text) => {
            let mut shorter = text.clone();
            let mut texts = vec![Term::Str(format!("{text}a"))];
            if shorter.pop().is_some() {
                texts.push(Term::Str(shorter));
            }
            texts
        }
        _ => Vec::new(),
    }
}

/// The universe levels written in `term`: sorts and constants' universes.
fn levels<'a>(term: &'a mut Term, found: &mut Vec<&'a mut Level>) {
    match term {
        Term::Sort(level) => found.push(level),
        Term::Const(_, universes) => found.extend(universes.iter_mut()),
        Term::App(function, argument) => {
            levels(function, found);
            levels(argument, found);
        }
        Term::Lam(binder) | Term::Pi(binder) => {
            levels(&mut binder.ty, found);
            levels(&mut binder.body, found);
        }
        Term::Let(binding) => {
            levels(&mut binding.ty, found);
            levels(&mut binding.value, found);
            levels(&mut binding.body, found);
        }
        Term::Proj(_, _, value) => levels(value, found),
        _ => {}
    }
}

/// Rewrites of universe `level`: four equivalent forms, its successor,
/// `imax level 0` (which is 0) and the other universe parameters in scope.
fn rewrites(level: &Level, universes: &[Name]) -> Vec<Level> {
    let l = || Box::new(level.clone());
    let one = || Box::new(Level::Succ(Box::new(Level::Zero)));
    let mut forms = vec![
        Level::Max(l(), l()),
        Level::IMax(l(), l()),
        Level::Max(Box::new(Level::Zero), l()),
        Level::IMax(one(), l()),
        Level::Succ(l()),
        Level::IMax(l(), Box::new(Level::Zero)),
    ];
    let others = universes.iter().map(|name| Level::Param(name.clone()));
    forms.extend(others.filter(|other| other != level));
    forms
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, path::Path};

    use libafl_bolts::rands::StdRand;

    use super::*;
    use crate::arena::Arena;

    fn seed(name: &str) -> Graph {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("arena/corpus");
        Graph::parse(&Arena::open(&root).unwrap().export(name).unwrap().bytes).unwrap()
    }

    /// Every edit of `intent` found at `path` in many draws, as text.
    fn edits(graph: &Graph, path: &[&str], intent: Intent) -> BTreeSet<(String, String)> {
        let sites = graph.sites().unwrap();
        let site = sites.iter().find(|site| site.path == path).unwrap();
        let mut rand = StdRand::with_seed(1);
        (0..64)
            .filter_map(|_| replacement(&mut rand, graph, site, intent).unwrap())
            .map(|edit| {
                let mut copy = graph.clone();
                let row = copy.insert(&edit.term, site.depth.into()).unwrap();
                (edit.family.to_owned(), copy.render(row, 0, 400).unwrap())
            })
            .collect()
    }

    fn families(edits: &BTreeSet<(String, String)>) -> BTreeSet<&str> {
        edits.iter().map(|(family, _)| family.as_str()).collect()
    }

    #[test]
    fn same_value_edits_wrap_unfold_and_expand() {
        let graph = seed("tutorial/112_structEta");
        let site = graph.sites().unwrap();
        let (original, context) = graph.context(&site[0]).unwrap();
        assert!(original.starts_with("fun"), "{original}");
        assert!(context.starts_with("Expected type: ∀"), "{context}");
        let same = edits(&graph, &[], Intent::Same);
        assert_eq!(
            families(&same),
            BTreeSet::from(["beta", "eta", "zeta"]),
            "{same:#?}"
        );
        let eta = same.iter().find(|(family, _)| family == "eta").unwrap();
        assert!(eta.1.starts_with("fun"), "{eta:?}");
    }

    #[test]
    fn structures_are_rebuilt_from_their_projections() {
        let graph = seed("tutorial/112_structEta");
        let mut rand = StdRand::with_seed(1);
        let mut rebuilt = 0;
        for site in graph.sites().unwrap() {
            let original = Term::Row(graph.original(&site).unwrap());
            for _ in 0..16 {
                let edit = replacement(&mut rand, &graph, &site, Intent::Same).unwrap();
                let Some(Edit {
                    family: "struct_eta",
                    term,
                }) = edit
                else {
                    continue;
                };
                let (head, arguments) = unapply(&term);
                assert!(matches!(head, Term::Const(..)), "{head:?}");
                let fields: Vec<_> = arguments
                    .iter()
                    .filter_map(|argument| match argument {
                        Term::Proj(_, i, value) if **value == original => Some(*i),
                        _ => None,
                    })
                    .collect();
                assert_eq!(fields, [0, 1], "{term:?}");
                rebuilt += 1;
            }
        }
        assert!(rebuilt > 0);
    }

    #[test]
    fn numerals_are_written_with_constructors() {
        let graph = seed("tutorial/102_aNatLit");
        let found: BTreeSet<_> = graph
            .sites()
            .unwrap()
            .iter()
            .flat_map(|site| {
                let path: Vec<&str> = site.path.iter().map(String::as_str).collect();
                edits(&graph, &path, Intent::Same)
            })
            .filter(|(family, _)| family == "literal")
            .collect();
        assert!(!found.is_empty(), "no literal edit");
    }

    #[test]
    fn every_intent_applies_across_the_tutorials_and_stays_in_scope() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("arena/corpus");
        let arena = Arena::open(&root).unwrap();
        let mut seen = BTreeSet::new();
        let mut rand = StdRand::with_seed(3);
        for seed in arena.seeds("tutorial/").unwrap() {
            let Ok(graph) = Graph::parse(&seed.bytes) else {
                continue;
            };
            for site in graph.sites().unwrap().iter().take(24) {
                let mut edits = Edits::new(&graph, site).unwrap().same().unwrap();
                for intent in Intent::ALL {
                    edits.extend(replacement(&mut rand, &graph, site, intent).unwrap());
                }
                for edit in edits {
                    let mut copy = graph.clone();
                    let term = edit.term.anonymous();
                    let row = copy.insert(&term, site.depth.into()).unwrap();
                    let changed = copy.replace(site, row).unwrap().is_some();
                    assert!(changed, "{} {:?} {}", seed.name, site.path, edit.family);
                    seen.insert(edit.family);
                }
            }
        }
        let all = [
            "beta",
            "zeta",
            "eta",
            "delta",
            "struct_eta",
            "literal",
            "leaf",
            "level",
            "level_annotation",
            "beta_ladder",
            "let_ladder",
        ];
        assert_eq!(seen, BTreeSet::from(all));
    }

    #[test]
    fn near_edits_change_one_leaf_and_boundary_edits_one_level() {
        let graph = seed("tutorial/022_imax1");
        let sites = graph.sites().unwrap();
        let mut rand = StdRand::with_seed(5);
        for site in &sites {
            let original = graph.term(graph.original(site).unwrap()).unwrap();
            if let Some(near) = replacement(&mut rand, &graph, site, Intent::Near).unwrap() {
                let (mut a, mut b) = (Vec::new(), Vec::new());
                let mut copy = near.term;
                let mut base = original.clone();
                leaves(&mut copy, 0, &mut a);
                leaves(&mut base, 0, &mut b);
                assert_eq!(a.len(), b.len());
                let differ = a.iter().zip(&b).filter(|(x, y)| x.0 != y.0).count();
                assert_eq!(differ, 1, "{:?}", site.path);
            }
            let boundary = replacement(&mut rand, &graph, site, Intent::Boundary).unwrap();
            if let Some(Edit {
                family: "level",
                term,
            }) = boundary
            {
                let (mut copy, mut base) = (term, original.clone());
                let (mut a, mut b) = (Vec::new(), Vec::new());
                levels(&mut copy, &mut a);
                levels(&mut base, &mut b);
                assert_eq!(a.iter().zip(&b).filter(|(x, y)| x != y).count(), 1);
            }
        }
    }

    #[test]
    fn rewrites_include_equivalent_and_shifted_levels() {
        let u = Name(vec![Part::Str("u".into())]);
        let v = Name(vec![Part::Str("v".into())]);
        let forms = rewrites(&Level::Param(u.clone()), &[u.clone(), v.clone()]);
        assert_eq!(forms.len(), 7);
        assert!(forms.contains(&Level::Param(v)));
        assert!(!forms.contains(&Level::Param(u)));
    }

    #[test]
    fn ladders_have_the_chosen_number_of_wrappers() {
        let graph = seed("tutorial/006_betaReduction");
        let site = &graph.sites().unwrap()[0];
        let mut rand = StdRand::with_seed(9);
        for _ in 0..8 {
            let edit = replacement(&mut rand, &graph, site, Intent::Cost)
                .unwrap()
                .unwrap();
            let mut rungs = 0;
            let mut term = &edit.term;
            loop {
                term = match term {
                    Term::App(function, argument) if matches!(**function, Term::Lam(_)) => argument,
                    Term::Let(binding) => &binding.value,
                    _ => break,
                };
                rungs += 1;
            }
            assert!(LADDERS.contains(&rungs), "{rungs}");
            assert_eq!(*term, Term::Row(graph.original(site).unwrap()));
        }
    }
}
