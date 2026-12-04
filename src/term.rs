//! Core terms as text: the language in which the model reads a subterm and
//! writes its replacement.
//!
//! [`crate::export::Graph::render`] writes this text and [`parse`] reads it
//! back to the same term, up to binder names. A variable bound inside the text
//! is written by its binder's name; one bound outside it is `#N`, its de
//! Bruijn index where the text is placed.
//!
//! ```text
//! term   := fun binder => term | ∀ binder, term
//!         | let name : term := term; term | have name : term := term; term
//!         | atom atom*
//! binder := (name : term) | {name : term} | ⦃name : term⦄ | [name : term]
//! atom   := #N | name | name.{level, …} | N | "string" | Prop | Type
//!         | Sort latom | (term) | (term : name).N
//! level  := max latom latom | imax latom latom | latom | latom+N
//! latom  := N | name | (level)
//! ```
//!
//! A name is dotted parts: plain identifiers, numbers after the first part,
//! or any other text escaped as `«…»`.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Result;

/// Words that a plain name part cannot be.
const KEYWORDS: [&str; 8] = ["fun", "let", "have", "Prop", "Type", "Sort", "max", "imax"];
/// The longest successor chain that a universe numeral may denote.
const MAX_NUMERAL: u64 = 64;

/// A hierarchical name; the anonymous name has no parts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Name(pub Vec<Part>);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Part {
    Str(String),
    Num(u64),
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
    /// Product sorts use the simplified universe constructors of Lean's
    /// `infer_pi`. Export rows carry the level expression literally.
    pub(crate) fn imax(domain: Self, codomain: Self) -> Self {
        if codomain.positive() {
            Self::max(domain, codomain)
        } else if codomain == Self::Zero
            || domain == Self::Zero
            || domain == codomain
            || matches!(&domain, Self::Succ(l) if **l == Self::Zero)
        {
            codomain
        } else {
            Self::IMax(Box::new(domain), Box::new(codomain))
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

    fn max(a: Self, b: Self) -> Self {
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

    fn offset(&self) -> (&Self, usize) {
        let (mut base, mut count) = (self, 0);
        while let Self::Succ(inner) = base {
            base = inner;
            count += 1;
        }
        (base, count)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// An expression of the export, valid where the term is placed. Text
    /// cannot name one; replacements drawn without a model use it.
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

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, part) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            match part {
                Part::Num(n) => write!(f, "{n}")?,
                Part::Str(s) if plain(s) => f.write_str(s)?,
                Part::Str(s) => write!(f, "«{s}»")?,
            }
        }
        Ok(())
    }
}

/// Limits the size and nesting of trees materialized during type inference.
/// Export rows can share children, and substitution can copy its argument.
pub(crate) struct TypeBudget {
    remaining: usize,
    depth: usize,
    max_depth: usize,
}

impl TypeBudget {
    pub(crate) fn new() -> Self {
        Self {
            remaining: 1024,
            depth: 0,
            max_depth: 48,
        }
    }

    /// A budget for copying a whole subterm or definition to edit it.
    pub(crate) fn large() -> Self {
        Self {
            remaining: 16_384,
            depth: 0,
            max_depth: 512,
        }
    }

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
    /// Instantiate a declaration's universe parameters simultaneously.
    Levels(&'a [Name], &'a [Level]),
}

impl Substitution<'_> {
    pub(crate) fn apply(self, term: &Term, budget: &mut TypeBudget) -> Option<Term> {
        self.under(term, 0, budget)
    }

    fn under(self, term: &Term, binders: u64, budget: &mut TypeBudget) -> Option<Term> {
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
                // A referenced row may itself contain loose variables or level parameters.
                Term::Row(_) => return None,
            })
        })
    }

    fn level(self, level: &Level, budget: &mut TypeBudget) -> Option<Level> {
        budget.visit(|budget| {
            let mut sub = |l| self.level(l, budget);
            Some(match level {
                Level::Zero => Level::Zero,
                Level::Succ(l) => Level::Succ(Box::new(sub(l)?)),
                Level::Max(a, b) => Level::max(sub(a)?, sub(b)?),
                Level::IMax(a, b) => Level::imax(sub(a)?, sub(b)?),
                Level::Param(name) => {
                    if let Self::Levels(params, levels) = self
                        && let Some(i) = params.iter().position(|p| p == name)
                    {
                        // The supplied level is already in the caller's universe scope.
                        return Self::Lift(0).level(levels.get(i)?, budget);
                    }
                    Level::Param(name.clone())
                }
            })
        })
    }
}

impl Term {
    /// Whether this decoded term refers to the binder at `index`.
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
    pub fn anonymous(self) -> Self {
        let binder = |b: Binder| Binder {
            name: Name::default(),
            ty: Box::new(b.ty.anonymous()),
            body: Box::new(b.body.anonymous()),
            ..b
        };
        match self {
            Self::App(function, argument) => Self::App(
                Box::new(function.anonymous()),
                Box::new(argument.anonymous()),
            ),
            Self::Lam(b) => Self::Lam(binder(b)),
            Self::Pi(b) => Self::Pi(binder(b)),
            Self::Let(l) => Self::Let(Let {
                name: Name::default(),
                ty: Box::new(l.ty.anonymous()),
                value: Box::new(l.value.anonymous()),
                body: Box::new(l.body.anonymous()),
                nondep: l.nondep,
            }),
            Self::Proj(structure, idx, value) => {
                Self::Proj(structure, idx, Box::new(value.anonymous()))
            }
            term => term,
        }
    }
}

impl BinderInfo {
    /// The spelling in exports.
    pub fn export(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Implicit => "implicit",
            Self::StrictImplicit => "strictImplicit",
            Self::InstImplicit => "instImplicit",
        }
    }

    pub fn from_export(text: &str) -> Option<Self> {
        [
            Self::Default,
            Self::Implicit,
            Self::StrictImplicit,
            Self::InstImplicit,
        ]
        .into_iter()
        .find(|info| info.export() == text)
    }

    /// The brackets around the binder in text.
    pub fn brackets(self) -> (&'static str, &'static str) {
        match self {
            Self::Default => ("(", ")"),
            Self::Implicit => ("{", "}"),
            Self::StrictImplicit => ("⦃", "⦄"),
            Self::InstImplicit => ("[", "]"),
        }
    }
}

/// Whether a name part can be written without escaping.
fn plain(part: &str) -> bool {
    let mut chars = part.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(identifier)
        && !KEYWORDS.contains(&part)
}

fn identifier(c: char) -> bool {
    c.is_alphanumeric() || "_'!?✝".contains(c)
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// `#N`.
    Var(u64),
    Num(String),
    Str(String),
    Name(Name),
    Keyword(&'static str),
    Symbol(&'static str),
}

const SYMBOLS: [&str; 17] = [
    ":=", "=>", ".{", "(", ")", "{", "}", "⦃", "⦄", "[", "]", ",", ";", ":", "+", ".", "∀",
];

fn lex(text: &str) -> Result<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut rest = text.trim_start();
    while let Some(c) = rest.chars().next() {
        let (token, len) = if c == '…' {
            return Err("the text is cut off".into());
        } else if let Some(symbol) = SYMBOLS.into_iter().find(|s| rest.starts_with(s)) {
            (Token::Symbol(symbol), symbol.len())
        } else if c == '#' {
            let digits = digits(&rest[1..]);
            let index = rest[1..1 + digits]
                .parse()
                .map_err(|_| "# needs an index")?;
            (Token::Var(index), 1 + digits)
        } else if c.is_ascii_digit() {
            let len = digits(rest);
            (Token::Num(rest[..len].to_owned()), len)
        } else if c == '"' {
            let len = string(rest).ok_or("an unterminated string")?;
            (Token::Str(serde_json::from_str(&rest[..len])?), len)
        } else {
            name(rest)?
        };
        tokens.push(token);
        rest = rest[len..].trim_start();
    }
    Ok(tokens)
}

fn digits(text: &str) -> usize {
    text.find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len())
}

/// The length of the JSON string literal that `text` starts with.
fn string(text: &str) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in text.char_indices().skip(1) {
        match c {
            '"' if !escaped => return Some(i + 1),
            '\\' => escaped = !escaped,
            _ => escaped = false,
        }
    }
    None
}

/// A name or keyword at the start of `text`, and its length.
fn name(text: &str) -> Result<(Token, usize)> {
    let (mut parts, mut at, mut escaped) = (Vec::new(), 0, false);
    loop {
        let rest = &text[at..];
        let (part, len) = if let Some(inner) = rest.strip_prefix('«') {
            let end = inner.find('»').ok_or("an unterminated «")?;
            escaped = true;
            (
                Part::Str(inner[..end].to_owned()),
                '«'.len_utf8() + end + '»'.len_utf8(),
            )
        } else if !parts.is_empty() && rest.starts_with(|c: char| c.is_ascii_digit()) {
            let len = digits(rest);
            (Part::Num(rest[..len].parse()?), len)
        } else {
            let len = rest.find(|c| !identifier(c)).unwrap_or(rest.len());
            if !rest.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                let c = rest.chars().next().unwrap_or(' ');
                return Err(format!("unexpected {c:?}").into());
            }
            (Part::Str(rest[..len].to_owned()), len)
        };
        parts.push(part);
        at += len;
        let next = text[at..].strip_prefix('.');
        match next.and_then(|next| next.chars().next()) {
            Some(c) if c.is_alphabetic() || c == '_' || c == '«' || c.is_ascii_digit() => at += 1,
            _ => break,
        }
    }
    let keyword = match parts.as_slice() {
        [Part::Str(s)] if !escaped => KEYWORDS.into_iter().find(|k| k == s),
        _ => None,
    };
    Ok((keyword.map_or(Token::Name(Name(parts)), Token::Keyword), at))
}

/// Reads a term written for a place under some binders; `#N` refers to them.
pub fn parse(text: &str) -> Result<Term> {
    let mut parser = Parser {
        tokens: lex(text)?,
        at: 0,
        bound: Vec::new(),
    };
    let term = parser.term()?;
    match parser.tokens.get(parser.at) {
        None => Ok(term),
        Some(token) => Err(format!("unexpected {token:?} after the term").into()),
    }
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    /// The names bound inside the text so far, innermost last.
    bound: Vec<Name>,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Result<Token> {
        let token = self.peek().cloned().ok_or("the text ends early")?;
        self.at += 1;
        Ok(token)
    }

    fn eat(&mut self, symbol: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Symbol(s)) if *s == symbol);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, symbol: &str) -> Result<()> {
        if self.eat(symbol) {
            return Ok(());
        }
        Err(format!("expected {symbol:?}, found {:?}", self.peek()).into())
    }

    fn name(&mut self) -> Result<Name> {
        match self.next()? {
            Token::Name(name) => Ok(name),
            token => Err(format!("expected a name, found {token:?}").into()),
        }
    }

    fn number(&mut self) -> Result<u64> {
        match self.next()? {
            Token::Num(n) => Ok(n.parse()?),
            token => Err(format!("expected a number, found {token:?}").into()),
        }
    }

    /// Parses `body` with `name` bound.
    fn under(&mut self, name: &Name, body: impl FnOnce(&mut Self) -> Result<Term>) -> Result<Term> {
        self.bound.push(name.clone());
        let term = body(self);
        self.bound.pop();
        term
    }

    fn term(&mut self) -> Result<Term> {
        match self.peek() {
            Some(Token::Keyword("fun")) | Some(Token::Symbol("∀")) => {
                let lambda = self.next()? == Token::Keyword("fun");
                let info = match self.next()? {
                    Token::Symbol("(") => BinderInfo::Default,
                    Token::Symbol("{") => BinderInfo::Implicit,
                    Token::Symbol("⦃") => BinderInfo::StrictImplicit,
                    Token::Symbol("[") => BinderInfo::InstImplicit,
                    token => return Err(format!("expected a binder, found {token:?}").into()),
                };
                let name = self.name()?;
                self.expect(":")?;
                let ty = Box::new(self.term()?);
                self.expect(info.brackets().1)?;
                self.expect(if lambda { "=>" } else { "," })?;
                let body = Box::new(self.under(&name, Self::term)?);
                let binder = Binder {
                    name,
                    info,
                    ty,
                    body,
                };
                Ok(if lambda {
                    Term::Lam(binder)
                } else {
                    Term::Pi(binder)
                })
            }
            Some(Token::Keyword(keyword @ ("let" | "have"))) => {
                let nondep = *keyword == "have";
                self.at += 1;
                let name = self.name()?;
                self.expect(":")?;
                let ty = Box::new(self.term()?);
                self.expect(":=")?;
                let value = Box::new(self.term()?);
                self.expect(";")?;
                let body = Box::new(self.under(&name, Self::term)?);
                Ok(Term::Let(Let {
                    name,
                    ty,
                    value,
                    body,
                    nondep,
                }))
            }
            _ => {
                let mut term = self.atom()?;
                while matches!(
                    self.peek(),
                    Some(
                        Token::Var(_)
                            | Token::Num(_)
                            | Token::Str(_)
                            | Token::Name(_)
                            | Token::Keyword("Prop" | "Type" | "Sort")
                            | Token::Symbol("(")
                    )
                ) {
                    term = Term::App(Box::new(term), Box::new(self.atom()?));
                }
                Ok(term)
            }
        }
    }

    fn atom(&mut self) -> Result<Term> {
        Ok(match self.next()? {
            Token::Var(index) => Term::Bvar(index + self.bound.len() as u64),
            Token::Num(n) => Term::Nat(n),
            Token::Str(s) => Term::Str(s),
            Token::Keyword("Prop") => Term::Sort(Level::Zero),
            Token::Keyword("Type") => Term::Sort(Level::Succ(Box::new(Level::Zero))),
            Token::Keyword("Sort") => Term::Sort(self.level_atom()?),
            Token::Name(name) if self.eat(".{") => {
                let mut levels = vec![self.level()?];
                while self.eat(",") {
                    levels.push(self.level()?);
                }
                self.expect("}")?;
                Term::Const(name, levels)
            }
            Token::Name(name) => match self.bound.iter().rev().position(|bound| *bound == name) {
                Some(index) => Term::Bvar(index as u64),
                None => Term::Const(name, Vec::new()),
            },
            Token::Symbol("(") => {
                let term = self.term()?;
                if self.eat(")") {
                    return Ok(term);
                }
                self.expect(":")?;
                let structure = self.name()?;
                self.expect(")")?;
                self.expect(".")?;
                let field = self.number()?;
                let idx = field.checked_sub(1).ok_or("fields are numbered from 1")?;
                Term::Proj(structure, idx, Box::new(term))
            }
            token => return Err(format!("unexpected {token:?}").into()),
        })
    }

    fn level(&mut self) -> Result<Level> {
        let binary = match self.peek() {
            Some(Token::Keyword("max")) => Level::Max,
            Some(Token::Keyword("imax")) => Level::IMax,
            _ => {
                let mut level = self.level_atom()?;
                if self.eat("+") {
                    level = successors(level, self.number()?)?;
                }
                return Ok(level);
            }
        };
        self.at += 1;
        let left = Box::new(self.level_atom()?);
        Ok(binary(left, Box::new(self.level_atom()?)))
    }

    fn level_atom(&mut self) -> Result<Level> {
        match self.next()? {
            Token::Num(n) => successors(Level::Zero, n.parse()?),
            Token::Name(name) => Ok(Level::Param(name)),
            Token::Symbol("(") => {
                let level = self.level()?;
                self.expect(")")?;
                Ok(level)
            }
            token => Err(format!("expected a universe level, found {token:?}").into()),
        }
    }
}

fn successors(mut level: Level, count: u64) -> Result<Level> {
    if count > MAX_NUMERAL {
        return Err(format!("universe offsets above {MAX_NUMERAL} are not supported").into());
    }
    for _ in 0..count {
        level = Level::Succ(Box::new(level));
    }
    Ok(level)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(parts: &[&str]) -> Name {
        Name(
            parts
                .iter()
                .map(|part| match part.parse() {
                    Ok(n) => Part::Num(n),
                    Err(_) => Part::Str((*part).into()),
                })
                .collect(),
        )
    }

    fn constant(text: &str) -> Term {
        Term::Const(name(&[text]), Vec::new())
    }

    fn app(function: Term, argument: Term) -> Term {
        Term::App(Box::new(function), Box::new(argument))
    }

    #[test]
    fn names_escape_parts_that_are_not_identifiers() {
        assert_eq!(name(&["Nat", "add"]).to_string(), "Nat.add");
        assert_eq!(name(&["x", "1"]).to_string(), "x.1");
        let escaped = Name(vec![Part::Str("a b".into()), Part::Str("fun".into())]);
        assert_eq!(escaped.to_string(), "«a b».«fun»");
        assert_eq!(
            parse("«a b».«fun»").unwrap(),
            Term::Const(escaped, Vec::new())
        );
    }

    #[test]
    fn parsing_reads_application_binders_and_outer_variables() {
        let f_a_gb = app(
            app(constant("f"), constant("a")),
            app(constant("g"), constant("b")),
        );
        assert_eq!(parse("f a (g b)").unwrap(), f_a_gb);
        let Term::Lam(binder) = parse("fun ⦃x : A⦄ => x #0").unwrap() else {
            panic!("a lambda");
        };
        assert_eq!(binder.info, BinderInfo::StrictImplicit);
        assert_eq!(*binder.body, app(Term::Bvar(0), Term::Bvar(1)));
        let universe = |text| match parse(text).unwrap() {
            Term::Sort(level) => level,
            Term::Const(_, mut levels) => levels.remove(0),
            term => panic!("{term:?}"),
        };
        let u = || Box::new(Level::Param(name(&["u"])));
        let one = || Box::new(Level::Succ(Box::new(Level::Zero)));
        assert_eq!(universe("Sort (max u 1)"), Level::Max(u(), one()));
        assert_eq!(universe("c.{imax 1 u, 0}"), Level::IMax(one(), u()));
    }

    #[test]
    fn substitution_lifts_values_under_binders() {
        let body = app(Term::Bvar(0), Term::Bvar(1));
        assert_eq!(
            Substitution::Value(&Term::Bvar(3))
                .apply(&body, &mut TypeBudget::new())
                .unwrap(),
            app(Term::Bvar(3), Term::Bvar(0))
        );
        let Term::Lam(lambda) = parse("fun (y : #0) => #0 y").unwrap() else {
            panic!("a lambda");
        };
        let Term::Lam(result) = Substitution::Value(&Term::Bvar(3))
            .apply(&Term::Lam(lambda.clone()), &mut TypeBudget::new())
            .unwrap()
        else {
            panic!("a lambda");
        };
        assert_eq!(*result.ty, Term::Bvar(3));
        assert_eq!(*result.body, app(Term::Bvar(4), Term::Bvar(0)));
        assert_eq!(
            Substitution::Lift(2)
                .apply(&Term::Lam(lambda.clone()), &mut TypeBudget::new())
                .unwrap(),
            parse("fun (y : #2) => #2 y").unwrap()
        );
        assert!(Term::Lam(lambda).uses(0));
        assert!(!parse("fun (y : Prop) => y").unwrap().uses(0));
        let sort = parse("Sort u").unwrap();
        let one = Level::Succ(Box::new(Level::Zero));
        assert_eq!(
            Substitution::Levels(&[name(&["u"])], std::slice::from_ref(&one))
                .apply(&sort, &mut TypeBudget::new())
                .unwrap(),
            Term::Sort(one)
        );
    }

    #[test]
    fn malformed_and_cut_text_is_refused() {
        for text in [
            "f )",
            "fun x => x",
            "(a : S).0",
            "fun (α : …",
            "#",
            "Sort 99",
            "\"open",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
