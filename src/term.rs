//! Lean core terms as trees, and the substitutions that type inference needs.
//!
//! A replacement is a [`Term`]: the model's reply parsed by [`crate::text`],
//! or a term an arm builds. [`crate::export::Graph`] stores terms as export
//! rows and reads rows back as terms.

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
    pub(crate) fn simplified_max(a: Self, b: Self) -> Self {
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
    pub(crate) fn positive(&self) -> bool {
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
    /// An expression of the export, used as it is where the term is placed.
    /// Text cannot name one; arms without a model use it to share the
    /// original subterm or its type.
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

    /// `fun (x : ty) => body`.
    pub fn lam(ty: Self, body: Self) -> Self {
        Self::Lam(Binder {
            name: Name::default(),
            info: BinderInfo::Default,
            ty: Box::new(ty),
            body: Box::new(body),
        })
    }

    /// `(fun (x : ty) => x) value`: the value through a beta redex.
    pub fn identity(ty: Self, value: Self) -> Self {
        Self::app(Self::lam(ty, Self::Bvar(0)), value)
    }

    /// `let x : ty := value; x`: the value through a `let`.
    pub fn binding(ty: Self, value: Self) -> Self {
        Self::Let(Let {
            name: Name::default(),
            ty: Box::new(ty),
            value: Box::new(value),
            body: Box::new(Self::Bvar(0)),
            nondep: false,
        })
    }

    /// Each direct subterm and the number of binders entered on the way to it.
    pub(crate) fn children_mut(&mut self) -> impl Iterator<Item = (&mut Self, u64)> {
        let children: [Option<(&mut Self, u64)>; 3] = match self {
            Self::App(function, argument) => [Some((function, 0)), Some((argument, 0)), None],
            Self::Lam(b) | Self::Pi(b) => [Some((&mut b.ty, 0)), Some((&mut b.body, 1)), None],
            Self::Let(l) => [
                Some((&mut l.ty, 0)),
                Some((&mut l.value, 0)),
                Some((&mut l.body, 1)),
            ],
            Self::Proj(_, _, value) => [Some((value, 0)), None, None],
            _ => [None, None, None],
        };
        children.into_iter().flatten()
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
                Term::Lam(b) | Term::Pi(b) => b.name = Name::default(),
                Term::Let(l) => l.name = Name::default(),
                _ => {}
            }
            for (child, _) in term.children_mut() {
                clear(child);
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

    /// Enough to copy a subterm or a definition's value whole.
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
                Level::Max(a, b) => Level::simplified_max(sub(a)?, sub(b)?),
                Level::IMax(a, b) => Level::simplified_imax(sub(a)?, sub(b)?),
                Level::Param(name) => match self {
                    Self::Levels(params, levels) => match params.iter().position(|p| p == name) {
                        // Rebuilt, so that the supplied level is simplified too.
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
