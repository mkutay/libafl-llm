//! Core terms as text: the notation in which the model reads a subterm and
//! writes its replacement.
//!
//! [`render`] writes an export's expression in this notation, and [`parse`]
//! reads the text back to the same term, up to binder names. A variable bound
//! inside the text is written by its binder's name; one bound outside it is
//! `#N`, its de Bruijn index where the text is placed.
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

use std::{collections::HashMap, fmt};

use crate::{
    Result,
    export::{Expr, Graph},
    term::{Binder, BinderInfo, Budget, Let, Level, Name, Part, Term},
};

/// Words that a plain name part cannot be.
const KEYWORDS: [&str; 8] = ["fun", "let", "have", "Prop", "Type", "Sort", "max", "imax"];
/// The longest successor chain that a universe numeral may denote.
const MAX_NUMERAL: u64 = 64;
/// How deeply rendered expressions may nest before the text is cut off.
const MAX_NESTING: usize = 256;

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

/// A level as `0`, `u`, `u+1`, `max u v` or `imax u v`.
impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (base, successors) = self.offset();
        let base = match base {
            Self::Zero => return write!(f, "{successors}"),
            Self::Param(name) => name.to_string(),
            Self::Max(a, b) => format!("max {} {}", parenthesize(a), parenthesize(b)),
            Self::IMax(a, b) => format!("imax {} {}", parenthesize(a), parenthesize(b)),
            Self::Succ(_) => unreachable!("offset removes successors"),
        };
        match successors {
            0 => f.write_str(&base),
            n => write!(f, "{}+{n}", parenthesize(&base)),
        }
    }
}

impl BinderInfo {
    /// The brackets around the binder.
    pub fn brackets(self) -> (&'static str, &'static str) {
        match self {
            Self::Default => ("(", ")"),
            Self::Implicit => ("{", "}"),
            Self::StrictImplicit => ("⦃", "⦄"),
            Self::InstImplicit => ("[", "]"),
        }
    }
}

/// The text of expression `id`, cut off with `…` after about `limit` bytes or
/// [`MAX_NESTING`] nested expressions. Variables bound outside it are
/// written `#N`, with `shift` added to N.
pub fn render(graph: &Graph, id: u64, shift: u64, limit: usize) -> Result<String> {
    let mut printer = Printer {
        graph,
        bound: Vec::new(),
        scope: HashMap::new(),
        shift,
        limit,
        text: String::new(),
        cut: false,
        nesting: 0,
    };
    printer.expr(id, false)?;
    Ok(printer.text)
}

/// `text` in parentheses if it contains a space or a `+`.
fn parenthesize(text: &impl ToString) -> String {
    let text = text.to_string();
    if text.contains([' ', '+']) {
        format!("({text})")
    } else {
        text
    }
}

/// Writes export expressions as text.
struct Printer<'a> {
    graph: &'a Graph,
    /// The names of the binders entered so far, innermost last.
    bound: Vec<Name>,
    /// How many binders entered so far have each name.
    scope: HashMap<Name, usize>,
    /// Added to the index of a variable bound outside the expression.
    shift: u64,
    limit: usize,
    text: String,
    /// Whether the text reached the limit; nothing more is written then.
    cut: bool,
    /// How many expressions enclose the one being written.
    nesting: usize,
}

impl Printer<'_> {
    fn write(&mut self, text: &str) {
        if !self.cut {
            self.text += text;
        }
    }

    /// Writes expression `id`, in parentheses if `atom` and it is not atomic.
    fn expr(&mut self, id: u64, atom: bool) -> Result<()> {
        if !self.cut && (self.text.len() >= self.limit || self.nesting == MAX_NESTING) {
            self.text += "…";
            self.cut = true;
        }
        if self.cut {
            return Ok(());
        }
        self.nesting += 1;
        let written = self.node(id, atom);
        self.nesting -= 1;
        written
    }

    fn level(&self, id: u64) -> Result<Level> {
        let level = self.graph.level(id, &mut Budget::large());
        level.ok_or_else(|| format!("invalid level {id}").into())
    }

    fn node(&mut self, id: u64, atom: bool) -> Result<()> {
        let row = self.graph.expr(id)?;
        let leaf = match row {
            Expr::Bvar(index) => {
                let depth = self.bound.len() as u64;
                Some(match index.checked_sub(depth) {
                    None => self.bound[(depth - 1 - index) as usize].to_string(),
                    Some(outside) => format!("#{}", outside + self.shift),
                })
            }
            Expr::Sort(level) => Some(match self.level(*level)? {
                Level::Zero => "Prop".to_owned(),
                level if level == Level::one() => "Type".to_owned(),
                level => {
                    let sort = format!("Sort {}", parenthesize(&level));
                    if atom { format!("({sort})") } else { sort }
                }
            }),
            Expr::Const { name, us } => {
                let name = self.graph.name(*name);
                Some(if us.is_empty() {
                    name.to_string()
                } else {
                    let levels: Vec<String> = us
                        .iter()
                        .map(|level| Ok(self.level(*level)?.to_string()))
                        .collect::<Result<_>>()?;
                    format!("{name}.{{{}}}", levels.join(", "))
                })
            }
            Expr::NatVal(digits) => Some(digits.clone()),
            Expr::StrVal(text) => Some(serde_json::to_string(text)?),
            Expr::Mdata { expr, .. } => return self.expr(*expr, atom),
            _ => None,
        };
        if let Some(leaf) = leaf {
            self.write(&leaf);
            return Ok(());
        }
        let wrap = atom && !matches!(row, Expr::Proj { .. });
        if wrap {
            self.write("(");
        }
        match row {
            Expr::App { function, arg } => {
                let curried = matches!(self.graph.expr(*function)?, Expr::App { .. });
                self.expr(*function, !curried)?;
                self.write(" ");
                self.expr(*arg, true)?;
            }
            Expr::Lam(b) | Expr::ForallE(b) => {
                let name = self.fresh(readable(self.graph.name(b.name)));
                let (open, close) = b.binder_info.brackets();
                let lambda = matches!(row, Expr::Lam(_));
                let keyword = if lambda { "fun " } else { "∀ " };
                self.write(&format!("{keyword}{open}{name} : "));
                self.expr(b.ty, false)?;
                self.write(&format!("{close}{}", if lambda { " => " } else { ", " }));
                self.body(name, b.body)?;
            }
            Expr::LetE {
                name,
                ty,
                value,
                body,
                nondep,
            } => {
                let name = self.fresh(readable(self.graph.name(*name)));
                let keyword = if *nondep { "have" } else { "let" };
                self.write(&format!("{keyword} {name} : "));
                self.expr(*ty, false)?;
                self.write(" := ");
                self.expr(*value, false)?;
                self.write("; ");
                self.body(name, *body)?;
            }
            Expr::Proj {
                structure,
                idx,
                value,
            } => {
                self.write("(");
                self.expr(*value, false)?;
                let structure = self.graph.name(*structure);
                self.write(&format!(" : {structure}).{}", idx + 1));
            }
            _ => unreachable!("leaves are written above"),
        }
        if wrap {
            self.write(")");
        }
        Ok(())
    }

    /// Writes `body` with the binder `name` in scope.
    fn body(&mut self, name: Name, body: u64) -> Result<()> {
        *self.scope.entry(name.clone()).or_default() += 1;
        self.bound.push(name);
        let written = self.expr(body, false);
        if let Some(name) = self.bound.pop() {
            self.scope.entry(name).and_modify(|count| *count -= 1);
        }
        written
    }

    /// `name`, or with a numbered suffix if it is bound already or names a
    /// constant, so that every variable is read back as the right binder.
    fn fresh(&self, name: Name) -> Name {
        let mut candidate = name.clone();
        for k in 1.. {
            let bound = self.scope.get(&candidate).is_some_and(|count| *count > 0);
            if !bound && !self.graph.is_constant(&candidate) {
                break;
            }
            candidate = name.clone();
            match candidate.0.last_mut() {
                Some(Part::Str(text)) => text.push_str(&format!("_{k}")),
                _ => candidate.0.push(Part::Str(format!("x_{k}"))),
            }
        }
        candidate
    }
}

/// A binder's name without the macro scopes that hygiene adds; `x` if that
/// leaves nothing.
fn readable(mut name: Name) -> Name {
    let scoped = name
        .0
        .iter()
        .position(|part| *part == Part::Str("_@".into()));
    name.0.truncate(scoped.unwrap_or(name.0.len()));
    if name.0.is_empty() {
        name.0.push(Part::Str("x".into()));
    }
    name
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
                    term = Term::app(term, self.atom()?);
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
            Token::Keyword("Type") => Term::Sort(Level::one()),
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
        level = level.succ();
    }
    Ok(level)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::{arena::Arena, export::tests::pair, export::tests::rows, typing};

    fn constant(text: &str) -> Term {
        Term::Const(Name::new(&[text]), Vec::new())
    }

    #[test]
    fn names_escape_parts_that_are_not_identifiers() {
        assert_eq!(Name::new(&["Nat", "add"]).to_string(), "Nat.add");
        let numbered = Name(vec![Part::Str("x".into()), Part::Num(1)]);
        assert_eq!(numbered.to_string(), "x.1");
        let escaped = Name::new(&["a b", "fun"]);
        assert_eq!(escaped.to_string(), "«a b».«fun»");
        assert_eq!(
            parse("«a b».«fun»").unwrap(),
            Term::Const(escaped, Vec::new())
        );
    }

    #[test]
    fn parsing_reads_application_binders_and_outer_variables() {
        let f_a_gb = Term::app(
            Term::app(constant("f"), constant("a")),
            Term::app(constant("g"), constant("b")),
        );
        assert_eq!(parse("f a (g b)").unwrap(), f_a_gb);
        let Term::Lam(binder) = parse("fun ⦃x : A⦄ => x #0").unwrap() else {
            panic!("a lambda");
        };
        assert_eq!(binder.info, BinderInfo::StrictImplicit);
        assert_eq!(*binder.body, Term::app(Term::Bvar(0), Term::Bvar(1)));
        let universe = |text| match parse(text).unwrap() {
            Term::Sort(level) => level,
            Term::Const(_, mut levels) => levels.remove(0),
            term => panic!("{term:?}"),
        };
        let u = || Box::new(Level::Param(Name::new(&["u"])));
        let one = || Box::new(Level::one());
        assert_eq!(universe("Sort (max u 1)"), Level::Max(u(), one()));
        assert_eq!(universe("c.{imax 1 u, 0}"), Level::IMax(one(), u()));
        assert_eq!(universe("Sort ((max u 1)+2)").to_string(), "(max u 1)+2");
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

    #[test]
    fn rendering_covers_binders_constants_levels_projections_and_literals() {
        let graph = rows(&[
            json!({"in": 1, "str": {"pre": 0, "str": "Prod"}}),
            json!({"in": 2, "str": {"pre": 0, "str": "u"}}),
            json!({"il": 1, "param": 2}),
            json!({"il": 2, "succ": 1}),
            json!({"il": 3, "max": [1, 2]}),
            json!({"ie": 0, "const": {"name": 1, "us": [1, 2]}}),
            json!({"ie": 1, "sort": 3}),
            json!({"ie": 2, "natVal": "7"}),
            json!({"ie": 3, "app": {"fn": 0, "arg": 1}}),
            json!({"ie": 4, "app": {"fn": 3, "arg": 2}}),
            json!({"ie": 5, "proj": {"typeName": 1, "idx": 0, "struct": 4}}),
            json!({"ie": 7, "bvar": 0}),
            json!({"ie": 8, "letE": {"name": 2, "type": 1, "value": 5, "body": 7, "nondep": false}}),
            json!({"ie": 9, "lam": {"name": 2, "type": 1, "body": 7, "binderInfo": "instImplicit"}}),
            json!({"def": {"name": 1, "type": 1, "value": 8}}),
        ]);
        assert_eq!(
            render(&graph, 8, 0, 200).unwrap(),
            "let u : Sort (max u (u+1)) := (Prod.{u, u+1} (Sort (max u (u+1))) 7 : Prod).1; u"
        );
        assert_eq!(
            render(&graph, 9, 0, 200).unwrap(),
            "fun [u : Sort (max u (u+1))] => u"
        );
        assert_eq!(render(&graph, 9, 0, 5).unwrap(), "fun [u : …");
        assert_eq!(render(&graph, 7, 2, 200).unwrap(), "#2");
    }

    #[test]
    fn inserted_text_prints_back_exactly() {
        let mut graph = pair();
        let text = "fun {x : Pair.{u}} => ∀ [«a b» : Sort (max u 1)], \
                    have y : Prop := (x : Pair).2; #0 «a b» y \"s\" 7";
        let id = graph.insert(&parse(text).unwrap(), 1).unwrap();
        assert_eq!(render(&graph, id, 0, 200).unwrap(), text);
    }

    #[test]
    fn printing_renames_shadowed_binders_and_binders_named_like_constants() {
        let mut graph = pair();
        let binder = |name: &str, body| {
            Term::Lam(Binder {
                name: Name::new(&[name]),
                info: BinderInfo::Default,
                ty: Box::new(Term::Sort(Level::Zero)),
                body: Box::new(body),
            })
        };
        let shadowed = binder("x", binder("x", Term::Bvar(1)));
        let id = graph.insert(&shadowed, 0).unwrap();
        assert_eq!(
            render(&graph, id, 0, 200).unwrap(),
            "fun (x : Prop) => fun (x_1 : Prop) => x"
        );
        let id = graph.insert(&binder("Pair", Term::Bvar(0)), 0).unwrap();
        assert_eq!(
            render(&graph, id, 0, 200).unwrap(),
            "fun (Pair_1 : Prop) => Pair_1"
        );
    }

    /// Every value, type and site subterm of every seed prints to text that
    /// parses and inserts back to the same term.
    #[test]
    fn text_round_trips_through_every_seed() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("arena/corpus");
        let mut checked = 0;
        for seed in Arena::open(&corpus).unwrap().seeds("").unwrap() {
            // As in the fuzz loop, seeds whose last row cannot be edited are skipped.
            let Ok(graph) = Graph::parse(&seed.bytes) else {
                continue;
            };
            let mut places = vec![(graph.value(), 0), (graph.ty(), 0)];
            for site in typing::sites(&graph).unwrap() {
                places.push((graph.subterm(&site.path).unwrap(), site.depth.into()));
            }
            let mut copy = graph.clone();
            for (id, depth) in places {
                let text = render(&graph, id, 0, 20_000).unwrap();
                if text.contains('…') {
                    continue;
                }
                let context = |error| format!("{}: {error}\n{text}", seed.name);
                let term = parse(&text).map_err(context).unwrap();
                let new = copy.insert(&term, depth).map_err(context).unwrap();
                assert_eq!(
                    render(&copy, new, 0, 20_000).unwrap(),
                    text,
                    "{}",
                    seed.name
                );
                checked += 1;
            }
        }
        assert!(checked > 300, "only {checked} terms were short enough");
    }
}
