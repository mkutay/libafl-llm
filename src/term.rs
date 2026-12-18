//! Lean core terms as trees, and the substitutions that type inference needs.
//!
//! [`crate::text`] parses the model's replacement into a [`Term`].
//! [`crate::export::Graph`] stores terms as export rows and reads rows back as terms.

use serde::{Deserialize, Serialize};

/// A hierarchical name; the anonymous name has no parts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Name(pub Vec<Part>);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Part {
    Str(String),
    Num(u64),
}

impl Name {
    /// A name of string parts, such as `["Nat", "succ"]`.
    pub fn new(parts: &[&str]) -> Self {
        Self(parts.iter().map(|part| Part::Str((*part).into())).collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Level {
    Zero,
    Succ(Box<Level>),
    Max(Box<Level>, Box<Level>),
    IMax(Box<Level>, Box<Level>),
    Param(Name),
}

impl Level {
    pub fn succ(self) -> Self {
        Self::Succ(Box::new(self))
    }

    pub fn one() -> Self {
        Self::Zero.succ()
    }

    /// `imax domain codomain` with the simplifications of Lean's `mk_imax`,
    /// which `infer_pi` uses to build a product's sort.
    pub(crate) fn simplified_imax(domain: Self, codomain: Self) -> Self {
        if codomain.positive() {
            Self::simplified_max(domain, codomain)
        } else if codomain == Self::Zero
            || domain == Self::Zero
            || domain == codomain
            || domain == Self::one()
        {
            codomain
        } else {
            Self::IMax(Box::new(domain), Box::new(codomain))
        }
    }

    /// `max a b` with the simplifications of Lean's `mk_max`.
    fn simplified_max(a: Self, b: Self) -> Self {
        let contains = |l: &Self, x: &Self| matches!(l, Self::Max(p, q) if **p == *x || **q == *x);
        if a == Self::Zero || contains(&b, &a) {
            return b;
        }
        if b == Self::Zero || contains(&a, &b) {
            return a;
        }
        let (base_a, offset_a) = a.offset();
        let (base_b, offset_b) = b.offset();
        if base_a == base_b {
            if offset_a >= offset_b { a } else { b }
        } else {
            Self::Max(Box::new(a), Box::new(b))
        }
    }

    /// Whether the level is at least 1 for every value of its parameters.
    fn positive(&self) -> bool {
        match self {
            Self::Zero | Self::Param(_) => false,
            Self::Succ(_) => true,
            Self::Max(a, b) => a.positive() || b.positive(),
            Self::IMax(_, b) => b.positive(),
        }
    }

    /// The level below its successors, and how many there are.
    pub(crate) fn offset(&self) -> (&Self, usize) {
        let (mut base, mut count) = (self, 0);
        while let Self::Succ(inner) = base {
            base = inner;
            count += 1;
        }
        (base, count)
    }
}

/// How a binder's argument is supplied. The kernel ignores it; the text
/// keeps it as the binder's brackets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BinderInfo {
    Default,
    Implicit,
    StrictImplicit,
    InstImplicit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Term {
    /// A de Bruijn index.
    Bvar(u64),
    Sort(Level),
    Const(Name, Vec<Level>),
    App(Box<Term>, Box<Term>),
    Lam(Binder),
    Pi(Binder),
    Let(Let),
    Nat(String),
    Str(String),
    /// Field `idx`, counted from 0, of a value of the structure `name`.
    Proj(Name, u64, Box<Term>),
    /// An existing expression row, used for expected types at edit sites.
    /// The model's notation cannot refer to a row directly.
    #[serde(untagged)]
    Row(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binder {
    pub name: Name,
    pub info: BinderInfo,
    pub ty: Box<Term>,
    pub body: Box<Term>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Let {
    pub name: Name,
    pub ty: Box<Term>,
    pub value: Box<Term>,
    pub body: Box<Term>,
    /// Written `have`.
    pub nondep: bool,
}

impl Term {
    pub fn app(function: Self, argument: Self) -> Self {
        Self::App(Box::new(function), Box::new(argument))
    }

    /// Whether this term refers to the binder at `index`.
    pub(crate) fn uses(&self, index: u64) -> bool {
        match self {
            Self::Bvar(i) => *i == index,
            Self::App(function, argument) => function.uses(index) || argument.uses(index),
            Self::Lam(b) | Self::Pi(b) => b.ty.uses(index) || b.body.uses(index + 1),
            Self::Let(l) => l.ty.uses(index) || l.value.uses(index) || l.body.uses(index + 1),
            Self::Proj(_, _, value) => value.uses(index),
            _ => false,
        }
    }

    /// The term with every binder name anonymous. The kernel ignores binder
    /// names, so terms that differ only in them make the same mutant.
    pub fn anonymous(mut self) -> Self {
        fn clear(term: &mut Term) {
            match term {
                Term::App(function, argument) => {
                    clear(function);
                    clear(argument);
                }
                Term::Lam(b) | Term::Pi(b) => {
                    b.name = Name::default();
                    clear(&mut b.ty);
                    clear(&mut b.body);
                }
                Term::Let(l) => {
                    l.name = Name::default();
                    clear(&mut l.ty);
                    clear(&mut l.value);
                    clear(&mut l.body);
                }
                Term::Proj(_, _, value) => clear(value),
                Term::Bvar(_)
                | Term::Sort(_)
                | Term::Const(..)
                | Term::Nat(_)
                | Term::Str(_)
                | Term::Row(_) => {}
            }
        }
        clear(&mut self);
        self
    }
}

/// Limits the size and nesting of a tree materialized from export rows, whose
/// children can be shared, or by a substitution, which can copy its argument.
pub(crate) struct Budget {
    remaining: usize,
    depth: usize,
    max_depth: usize,
}

impl Budget {
    /// Enough for the types that inference handles.
    pub(crate) fn small() -> Self {
        Self {
            remaining: 1024,
            depth: 0,
            max_depth: 48,
        }
    }

    /// Allow larger universe levels when rendering expressions for the model.
    pub(crate) fn large() -> Self {
        Self {
            remaining: 16_384,
            depth: 0,
            max_depth: 512,
        }
    }

    /// Runs `f` one level deeper, or gives `None` once the budget is spent.
    pub(crate) fn visit<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth >= self.max_depth {
            return None;
        }
        self.remaining = self.remaining.checked_sub(1)?;
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Substitution<'a> {
    /// Raise loose variables by this many binders.
    Lift(u64),
    /// Instantiate the nearest enclosing binder.
    Value(&'a Term),
    /// Instantiate universe parameters simultaneously.
    Levels(&'a [Name], &'a [Level]),
}

impl Substitution<'_> {
    pub(crate) fn apply(self, term: &Term, budget: &mut Budget) -> Option<Term> {
        self.under(term, 0, budget)
    }

    fn under(self, term: &Term, binders: u64, budget: &mut Budget) -> Option<Term> {
        budget.visit(|budget| {
            let mut sub = |t: &Term, extra| self.under(t, binders + extra, budget).map(Box::new);
            Some(match term {
                Term::Bvar(i) if *i < binders => Term::Bvar(*i),
                Term::Bvar(i) => match self {
                    Self::Lift(by) => Term::Bvar(i.checked_add(by)?),
                    Self::Value(value) if *i == binders => {
                        return Self::Lift(binders).apply(value, budget);
                    }
                    Self::Value(_) => Term::Bvar(i - 1),
                    Self::Levels(..) => Term::Bvar(*i),
                },
                Term::Sort(l) => Term::Sort(self.level(l, budget)?),
                Term::Const(name, levels) => Term::Const(
                    name.clone(),
                    levels
                        .iter()
                        .map(|l| self.level(l, budget))
                        .collect::<Option<_>>()?,
                ),
                Term::App(f, a) => Term::App(sub(f, 0)?, sub(a, 0)?),
                Term::Lam(b) | Term::Pi(b) => {
                    let binder = Binder {
                        name: b.name.clone(),
                        info: b.info,
                        ty: sub(&b.ty, 0)?,
                        body: sub(&b.body, 1)?,
                    };
                    if matches!(term, Term::Lam(_)) {
                        Term::Lam(binder)
                    } else {
                        Term::Pi(binder)
                    }
                }
                Term::Let(l) => Term::Let(Let {
                    name: l.name.clone(),
                    ty: sub(&l.ty, 0)?,
                    value: sub(&l.value, 0)?,
                    body: sub(&l.body, 1)?,
                    nondep: l.nondep,
                }),
                Term::Proj(name, i, value) => Term::Proj(name.clone(), *i, sub(value, 0)?),
                Term::Nat(_) | Term::Str(_) => term.clone(),
                // Its loose variables and universes are unknown here.
                Term::Row(_) => return None,
            })
        })
    }

    fn level(self, level: &Level, budget: &mut Budget) -> Option<Level> {
        budget.visit(|budget| {
            let mut sub = |l| self.level(l, budget);
            Some(match level {
                Level::Zero => Level::Zero,
                Level::Succ(l) => sub(l)?.succ(),
                Level::Max(a, b) | Level::IMax(a, b) => {
                    let (left, right) = (sub(a)?, sub(b)?);
                    // Lean simplifies only when rebuilding a changed level. In
                    // particular, lifting a term must leave its universes alone.
                    let imax = matches!(level, Level::IMax(..));
                    let changed = matches!(self, Self::Levels(..)) && (left != **a || right != **b);
                    if !changed {
                        let constructor = if imax { Level::IMax } else { Level::Max };
                        constructor(Box::new(left), Box::new(right))
                    } else if imax {
                        Level::simplified_imax(left, right)
                    } else {
                        Level::simplified_max(left, right)
                    }
                }
                Level::Param(name) => match self {
                    Self::Levels(params, levels) => match params.iter().position(|p| p == name) {
                        // Copy within budget without substituting inside the supplied level.
                        Some(i) => return Self::Lift(0).level(levels.get(i)?, budget),
                        None => level.clone(),
                    },
                    _ => level.clone(),
                },
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::parse;

    #[test]
    fn anonymising_nested_binders_preserves_outer_references() {
        let anonymous = |text| parse(text).unwrap().anonymous();
        let term = anonymous("(let f : ∀ (a : Pair), Pair := fun (b : Pair) => b; f #0 : Pair).1");
        let renamed = "(let g : ∀ (x : Pair), Pair := fun (y : Pair) => y; g #0 : Pair).1";
        assert_eq!(term, anonymous(renamed));
        assert_ne!(term, anonymous(&renamed.replace("#0", "#1")));
    }

    #[test]
    fn substitution_lifts_values_under_binders() {
        let body = Term::app(Term::Bvar(0), Term::Bvar(1));
        assert_eq!(
            Substitution::Value(&Term::Bvar(3))
                .apply(&body, &mut Budget::small())
                .unwrap(),
            Term::app(Term::Bvar(3), Term::Bvar(0))
        );
        let lambda = parse("fun (y : #0) => #0 y").unwrap();
        let Some(Term::Lam(result)) =
            Substitution::Value(&Term::Bvar(3)).apply(&lambda, &mut Budget::small())
        else {
            panic!("a lambda");
        };
        assert_eq!(*result.ty, Term::Bvar(3));
        assert_eq!(*result.body, Term::app(Term::Bvar(4), Term::Bvar(0)));
        assert_eq!(
            Substitution::Lift(2)
                .apply(&lambda, &mut Budget::small())
                .unwrap(),
            parse("fun (y : #2) => #2 y").unwrap()
        );
        assert!(lambda.uses(0));
        assert!(!parse("fun (y : Prop) => y").unwrap().uses(0));
        assert_eq!(
            Substitution::Levels(&[Name::new(&["u"])], &[Level::one()])
                .apply(&parse("Sort u").unwrap(), &mut Budget::small())
                .unwrap(),
            Term::Sort(Level::one())
        );
    }

    // Reference results from Lean 4.36.0's Expr.liftLooseBVars and Expr.instantiate1.
    #[test]
    fn changing_scope_preserves_universe_syntax() {
        let term = parse("∀ (x : Sort (imax 1 (u+1))), let y : #0 := x; #0 (#1 y)").unwrap();
        let lifted = Substitution::Lift(2).apply(&term, &mut Budget::small());
        assert_eq!(
            lifted.unwrap(),
            parse("∀ (x : Sort (imax 1 (u+1))), let y : #2 := x; #2 (#3 y)").unwrap()
        );
        let instantiated = Substitution::Value(&Term::Bvar(3)).apply(&term, &mut Budget::small());
        assert_eq!(
            instantiated.unwrap(),
            parse("∀ (x : Sort (imax 1 (u+1))), let y : #3 := x; #3 (#0 y)").unwrap()
        );
    }

    #[test]
    fn level_substitution_preserves_supplied_and_unaffected_levels() {
        // Lean 4.36.0's Expr.instantiateLevelParams substitutes simultaneously.
        let term = parse("F.{a, u, imax a u, max 0 1}").unwrap();
        let Term::Sort(raw) = parse("Sort (imax 1 (u+1))").unwrap() else {
            unreachable!()
        };
        let params = [Name::new(&["a"]), Name::new(&["u"])];
        let levels = [raw, Level::Zero];
        let result = Substitution::Levels(&params, &levels).apply(&term, &mut Budget::small());
        assert_eq!(
            result.unwrap(),
            parse("F.{imax 1 (u+1), 0, 0, max 0 1}").unwrap()
        );
    }

    #[test]
    fn product_sorts_are_simplified_as_lean_does() {
        let u = || Level::Param(Name::new(&["u"]));
        assert_eq!(Level::simplified_imax(u(), Level::Zero), Level::Zero);
        assert_eq!(
            Level::simplified_imax(u(), Level::one()),
            Level::Max(Box::new(u()), Box::new(Level::one()))
        );
        assert_eq!(Level::simplified_imax(Level::one(), u()), u());
        assert_eq!(Level::simplified_max(u().succ(), u()), u().succ());
    }

    #[test]
    fn the_budget_stops_deep_trees() {
        let mut deep = Term::Bvar(0);
        for _ in 0..64 {
            deep = Term::app(deep, Term::Bvar(0));
        }
        let lift = |budget: &mut Budget| Substitution::Lift(1).apply(&deep, budget);
        assert!(lift(&mut Budget::small()).is_none());
        assert!(lift(&mut Budget::large()).is_some());
    }
}
