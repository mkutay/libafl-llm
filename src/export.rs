//! Lean export files (format 3.1.0) as graphs of typed rows, and
//! copy-on-write edits of the last declaration's value.
//!
//! An export is one JSON row per line: names, universe levels and
//! expressions, each with an id, and declarations that refer to them. Rows
//! share children, so an export is a graph. An edit replaces one subterm of
//! the last declaration's value. New rows are appended after the existing
//! ones and only the path from the value to the subterm is rebuilt, so shared
//! rows, the declaration's type and every other declaration stay as they were.

use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    error, fmt,
    hash::Hash,
};

use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::{Map, Value};

use crate::{
    Result,
    term::{Binder, BinderInfo, Budget, Let, Level, Name, Part, Term},
};

/// An expression row. Children are expression ids, `Sort` and `us` hold
/// level ids, and names are name ids.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Expr {
    Bvar(u64),
    Sort(u64),
    Const {
        name: u64,
        us: Vec<u64>,
    },
    App {
        #[serde(rename = "fn")]
        function: u64,
        arg: u64,
    },
    Lam(Binding),
    ForallE(Binding),
    LetE {
        name: u64,
        #[serde(rename = "type")]
        ty: u64,
        value: u64,
        body: u64,
        nondep: bool,
    },
    NatVal(String),
    StrVal(String),
    /// Metadata, which the kernel ignores, around an expression. The data
    /// is kept as JSON text so that rows can be hashed.
    Mdata {
        #[serde(with = "json_text")]
        data: String,
        expr: u64,
    },
    Proj {
        #[serde(rename = "typeName")]
        structure: u64,
        idx: u64,
        #[serde(rename = "struct")]
        value: u64,
    },
}

/// The binder of a `lam` or `forallE` row.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    pub name: u64,
    #[serde(rename = "type")]
    pub ty: u64,
    pub body: u64,
    pub binder_info: BinderInfo,
}

/// An edge from an expression row to a child, written as in the export:
/// `app.fn`, `lam.body` and so on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    Function,
    Argument,
    LamType,
    LamBody,
    ForallType,
    ForallBody,
    LetType,
    LetValue,
    LetBody,
    ProjStruct,
    MdataExpr,
}

impl Step {
    const ALL: [Self; 11] = [
        Self::Function,
        Self::Argument,
        Self::LamType,
        Self::LamBody,
        Self::ForallType,
        Self::ForallBody,
        Self::LetType,
        Self::LetValue,
        Self::LetBody,
        Self::ProjStruct,
        Self::MdataExpr,
    ];

    /// The row kind and field, as in the export.
    pub fn name(self) -> &'static str {
        match self {
            Self::Function => "app.fn",
            Self::Argument => "app.arg",
            Self::LamType => "lam.type",
            Self::LamBody => "lam.body",
            Self::ForallType => "forallE.type",
            Self::ForallBody => "forallE.body",
            Self::LetType => "letE.type",
            Self::LetValue => "letE.value",
            Self::LetBody => "letE.body",
            Self::ProjStruct => "proj.struct",
            Self::MdataExpr => "mdata.expr",
        }
    }

    /// Whether the step enters the scope of a binder.
    pub fn binds(self) -> bool {
        matches!(self, Self::LamBody | Self::ForallBody | Self::LetBody)
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl Serialize for Step {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for Step {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        let step = Self::ALL.into_iter().find(|step| step.name() == name);
        step.ok_or_else(|| serde::de::Error::custom(format!("unknown step {name}")))
    }
}

impl Expr {
    /// The children and the steps that reach them, in the order of the export.
    pub fn children(&self) -> Vec<(Step, u64)> {
        match self {
            Self::App { function, arg } => {
                vec![(Step::Function, *function), (Step::Argument, *arg)]
            }
            Self::Lam(b) => vec![(Step::LamType, b.ty), (Step::LamBody, b.body)],
            Self::ForallE(b) => vec![(Step::ForallType, b.ty), (Step::ForallBody, b.body)],
            Self::LetE {
                ty, value, body, ..
            } => vec![
                (Step::LetType, *ty),
                (Step::LetValue, *value),
                (Step::LetBody, *body),
            ],
            Self::Proj { value, .. } => vec![(Step::ProjStruct, *value)],
            Self::Mdata { expr, .. } => vec![(Step::MdataExpr, *expr)],
            _ => Vec::new(),
        }
    }

    pub fn child(&self, step: Step) -> Option<u64> {
        let mut children = self.children().into_iter();
        children.find(|(s, _)| *s == step).map(|(_, id)| id)
    }

    fn child_mut(&mut self, step: Step) -> Option<&mut u64> {
        match (self, step) {
            (Self::App { function, .. }, Step::Function) => Some(function),
            (Self::App { arg, .. }, Step::Argument) => Some(arg),
            (Self::Lam(b), Step::LamType) | (Self::ForallE(b), Step::ForallType) => Some(&mut b.ty),
            (Self::Lam(b), Step::LamBody) | (Self::ForallE(b), Step::ForallBody) => {
                Some(&mut b.body)
            }
            (Self::LetE { ty, .. }, Step::LetType) => Some(ty),
            (Self::LetE { value, .. }, Step::LetValue) => Some(value),
            (Self::LetE { body, .. }, Step::LetBody) => Some(body),
            (Self::Proj { value, .. }, Step::ProjStruct) => Some(value),
            (Self::Mdata { expr, .. }, Step::MdataExpr) => Some(expr),
            _ => None,
        }
    }

    /// The type of the variable that a body step puts in scope.
    pub fn binder_type(&self) -> Option<u64> {
        match self {
            Self::Lam(b) | Self::ForallE(b) => Some(b.ty),
            Self::LetE { ty, .. } => Some(*ty),
            _ => None,
        }
    }

    /// The row without children or binder name. Two expressions are equal up
    /// to binder names when their shapes and their children are.
    fn shape(&self) -> Self {
        let mut shape = self.clone();
        for (step, _) in self.children() {
            if let Some(child) = shape.child_mut(step) {
                *child = 0;
            }
        }
        match &mut shape {
            Self::Lam(b) | Self::ForallE(b) => b.name = 0,
            Self::LetE { name, .. } => *name = 0,
            _ => {}
        }
        shape
    }
}

/// Serializes a JSON value kept as text.
mod json_text {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser};
    use serde_json::Value;

    pub fn serialize<S: Serializer>(text: &str, serializer: S) -> Result<S::Ok, S::Error> {
        let value: Value = serde_json::from_str(text).map_err(ser::Error::custom)?;
        value.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        let value = Value::deserialize(deserializer)?;
        serde_json::to_string(&value).map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum LevelRow {
    Succ(u64),
    Max([u64; 2]),
    Imax([u64; 2]),
    Param(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum NameRow {
    Str { pre: u64, str: String },
    Num { pre: u64, i: u64 },
}

/// One line of an export.
#[derive(Deserialize)]
#[serde(untagged)]
enum Line {
    Expr(ExprLine<Expr>),
    Level(LevelLine<LevelRow>),
    Name(NameLine<NameRow>),
    Declaration(DeclarationRow),
    Meta {
        #[allow(dead_code)]
        meta: IgnoredAny,
    },
}

#[derive(Serialize, Deserialize)]
struct ExprLine<T> {
    ie: u64,
    #[serde(flatten)]
    row: T,
}

#[derive(Serialize, Deserialize)]
struct LevelLine<T> {
    il: u64,
    #[serde(flatten)]
    row: T,
}

#[derive(Serialize, Deserialize)]
struct NameLine<T> {
    #[serde(rename = "in")]
    id: u64,
    #[serde(flatten)]
    row: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum DeclarationRow {
    Def(Valued),
    Thm(Valued),
    Opaque(Valued),
    Axiom(Header),
    Quot(Header),
    Inductive {
        types: Vec<InductiveRow>,
        ctors: Vec<ConstructorRow>,
        recs: Vec<Header>,
    },
}

/// The fields that every declared constant has.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    name: u64,
    #[serde(rename = "type")]
    ty: u64,
    #[serde(default)]
    level_params: Vec<u64>,
}

#[derive(Deserialize)]
struct Valued {
    #[serde(flatten)]
    header: Header,
    value: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InductiveRow {
    #[serde(flatten)]
    header: Header,
    ctors: Vec<u64>,
    num_params: u64,
    num_indices: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConstructorRow {
    #[serde(flatten)]
    header: Header,
    num_fields: u64,
}

/// A constant declared before the last declaration.
#[derive(Clone, Debug)]
pub(crate) struct Constant {
    pub ty: u64,
    pub level_params: Vec<u64>,
    pub kind: Kind,
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
    /// A definition or theorem, whose value the kernel can unfold.
    Definition {
        value: u64,
    },
    /// An opaque constant, an axiom, a quotient constant or a recursor.
    Other,
    Inductive {
        constructors: Vec<u64>,
        params: u64,
        indices: u64,
    },
    Constructor {
        fields: u64,
    },
}

/// The last declaration, whose value is edited.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Last {
    Def(Edited),
    Thm(Edited),
    Opaque(Edited),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edited {
    #[serde(rename = "type")]
    ty: u64,
    value: u64,
    #[serde(default)]
    level_params: Vec<u64>,
    /// The other fields, written back unchanged.
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl Last {
    fn edited(&self) -> &Edited {
        match self {
            Self::Def(edited) | Self::Thm(edited) | Self::Opaque(edited) => edited,
        }
    }

    fn edited_mut(&mut self) -> &mut Edited {
        match self {
            Self::Def(edited) | Self::Thm(edited) | Self::Opaque(edited) => edited,
        }
    }
}

/// The rows of one kind by id.
#[derive(Clone)]
struct Table<T> {
    /// The first id a row may have: the anonymous name and level zero are implicit.
    first: u64,
    rows: BTreeMap<u64, T>,
    /// Ids by row, built on first use. A repeated row maps to its first id.
    index: OnceCell<HashMap<T, u64>>,
}

impl<T: Clone + Eq + Hash> Table<T> {
    fn new(first: u64) -> Self {
        Self {
            first,
            rows: BTreeMap::new(),
            index: OnceCell::new(),
        }
    }

    fn get(&self, id: u64) -> Option<&T> {
        self.rows.get(&id)
    }

    fn find(&self, row: &T) -> Option<u64> {
        let index = self.index.get_or_init(|| {
            let rows = self.rows.iter().rev();
            rows.map(|(id, row)| (row.clone(), *id)).collect()
        });
        index.get(row).copied()
    }

    /// The id of `row`, and whether it had to be added.
    fn intern(&mut self, row: T) -> (u64, bool) {
        if let Some(id) = self.find(&row) {
            return (id, false);
        }
        let id = self
            .rows
            .last_key_value()
            .map_or(self.first, |(id, _)| id + 1);
        if let Some(index) = self.index.get_mut() {
            index.insert(row.clone(), id);
        }
        self.rows.insert(id, row);
        (id, true)
    }
}

/// A row created since parsing.
#[derive(Clone, Copy)]
enum Added {
    Name(u64),
    Level(u64),
    Expr(u64),
}

/// A replacement names a variable, constant or universe that is not in scope.
#[derive(Debug)]
pub struct OutOfScope(pub String);

impl fmt::Display for OutOfScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl error::Error for OutOfScope {}

/// The rows of one export, with its last declaration ready to edit.
#[derive(Clone)]
pub struct Graph {
    /// Every line before the last declaration; edits keep it byte for byte.
    prefix: Vec<u8>,
    last: Last,
    names: Table<NameRow>,
    levels: Table<LevelRow>,
    exprs: Table<Expr>,
    /// Rows to write after the prefix, in the order they were created.
    added: Vec<Added>,
    /// Constants declared before the last declaration, by name id.
    constants: BTreeMap<u64, Constant>,
}

impl Graph {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes)?.trim_end_matches(['\n', '\r']);
        let split = text.rfind('\n').map_or(0, |i| i + 1);
        let last = serde_json::from_str(&text[split..]).map_err(|error| {
            format!("the last export row is not a definition, theorem or opaque constant: {error}")
        })?;
        let mut graph = Self {
            prefix: text.as_bytes()[..split].to_vec(),
            last,
            names: Table::new(1),
            levels: Table::new(1),
            exprs: Table::new(0),
            added: Vec::new(),
            constants: BTreeMap::new(),
        };
        for line in text[..split].lines() {
            let row = serde_json::from_str(line).map_err(|error| {
                let start: String = line.chars().take(120).collect();
                format!("unreadable export row {start}: {error}")
            })?;
            match row {
                Line::Expr(line) => drop(graph.exprs.rows.insert(line.ie, line.row)),
                Line::Level(line) => drop(graph.levels.rows.insert(line.il, line.row)),
                Line::Name(line) => drop(graph.names.rows.insert(line.id, line.row)),
                Line::Declaration(row) => graph.declare(row),
                Line::Meta { .. } => {}
            }
        }
        Ok(graph)
    }

    fn declare(&mut self, row: DeclarationRow) {
        let mut add = |header: Header, kind| {
            let constant = Constant {
                ty: header.ty,
                level_params: header.level_params,
                kind,
            };
            self.constants.insert(header.name, constant);
        };
        match row {
            DeclarationRow::Def(valued) | DeclarationRow::Thm(valued) => add(
                valued.header,
                Kind::Definition {
                    value: valued.value,
                },
            ),
            DeclarationRow::Opaque(Valued { header, .. })
            | DeclarationRow::Axiom(header)
            | DeclarationRow::Quot(header) => add(header, Kind::Other),
            DeclarationRow::Inductive { types, ctors, recs } => {
                for row in types {
                    let kind = Kind::Inductive {
                        constructors: row.ctors,
                        params: row.num_params,
                        indices: row.num_indices,
                    };
                    add(row.header, kind);
                }
                for row in ctors {
                    let kind = Kind::Constructor {
                        fields: row.num_fields,
                    };
                    add(row.header, kind);
                }
                for header in recs {
                    add(header, Kind::Other);
                }
            }
        }
    }

    /// The expression id of the last declaration's value.
    pub fn value(&self) -> u64 {
        self.last.edited().value
    }

    /// The expression id of the last declaration's type.
    pub fn ty(&self) -> u64 {
        self.last.edited().ty
    }

    pub fn expr(&self, id: u64) -> Result<&Expr> {
        let row = self.exprs.get(id);
        row.ok_or_else(|| format!("missing expression {id}").into())
    }

    /// A name id as a name; 0 is the anonymous name.
    pub fn name(&self, mut id: u64) -> Name {
        let mut parts = Vec::new();
        while id != 0 && parts.len() < 64 {
            let Some(row) = self.names.get(id) else {
                parts.push(Part::Str(format!("?{id}")));
                break;
            };
            let (part, pre) = match row {
                NameRow::Str { pre, str } => (Part::Str(str.clone()), *pre),
                NameRow::Num { pre, i } => (Part::Num(*i), *pre),
            };
            parts.push(part);
            id = pre;
        }
        parts.reverse();
        Name(parts)
    }

    /// The universe level with this id.
    pub(crate) fn level(&self, id: u64, budget: &mut Budget) -> Option<Level> {
        budget.visit(|budget| {
            if id == 0 {
                return Some(Level::Zero);
            }
            Some(match self.levels.get(id)? {
                LevelRow::Succ(l) => self.level(*l, budget)?.succ(),
                LevelRow::Max([a, b]) => Level::Max(
                    Box::new(self.level(*a, budget)?),
                    Box::new(self.level(*b, budget)?),
                ),
                LevelRow::Imax([a, b]) => Level::IMax(
                    Box::new(self.level(*a, budget)?),
                    Box::new(self.level(*b, budget)?),
                ),
                LevelRow::Param(name) => Level::Param(self.name(*name)),
            })
        })
    }

    /// The expression with this id as a term, within `budget`. Metadata is dropped.
    pub(crate) fn decode(&self, id: u64, budget: &mut Budget) -> Option<Term> {
        budget.visit(|budget| {
            let sub = |id, budget: &mut Budget| self.decode(id, budget).map(Box::new);
            Some(match self.exprs.get(id)? {
                Expr::Bvar(index) => Term::Bvar(*index),
                Expr::Sort(level) => Term::Sort(self.level(*level, budget)?),
                Expr::Const { name, us } => {
                    let levels = us.iter().map(|level| self.level(*level, budget));
                    Term::Const(self.name(*name), levels.collect::<Option<_>>()?)
                }
                Expr::App { function, arg } => {
                    Term::App(sub(*function, budget)?, sub(*arg, budget)?)
                }
                row @ (Expr::Lam(b) | Expr::ForallE(b)) => {
                    let binder = Binder {
                        name: self.name(b.name),
                        info: b.binder_info,
                        ty: sub(b.ty, budget)?,
                        body: sub(b.body, budget)?,
                    };
                    if matches!(row, Expr::Lam(_)) {
                        Term::Lam(binder)
                    } else {
                        Term::Pi(binder)
                    }
                }
                Expr::LetE {
                    name,
                    ty,
                    value,
                    body,
                    nondep,
                } => Term::Let(Let {
                    name: self.name(*name),
                    ty: sub(*ty, budget)?,
                    value: sub(*value, budget)?,
                    body: sub(*body, budget)?,
                    nondep: *nondep,
                }),
                Expr::NatVal(digits) => Term::Nat(digits.clone()),
                Expr::StrVal(text) => Term::Str(text.clone()),
                Expr::Mdata { expr, .. } => *sub(*expr, budget)?,
                Expr::Proj {
                    structure,
                    idx,
                    value,
                } => Term::Proj(self.name(*structure), *idx, sub(*value, budget)?),
            })
        })
    }

    /// The expression with this id as a term, if it is small enough to copy whole.
    pub fn term(&self, id: u64) -> Option<Term> {
        self.decode(id, &mut Budget::large())
    }

    /// The expression at `path` from the last declaration's value.
    pub fn subterm(&self, path: &[Step]) -> Result<u64> {
        path.iter().try_fold(self.value(), |id, step| {
            let child = self.expr(id)?.child(*step);
            child.ok_or_else(|| format!("expression {id} has no {step}").into())
        })
    }

    /// The types of the binders that `path` enters, outermost first.
    pub fn scope(&self, path: &[Step]) -> Result<Vec<u64>> {
        let (mut id, mut binders) = (self.value(), Vec::new());
        for step in path {
            let row = self.expr(id)?;
            if step.binds() {
                binders.extend(row.binder_type());
            }
            id = row
                .child(*step)
                .ok_or_else(|| format!("expression {id} has no {step}"))?;
        }
        Ok(binders)
    }

    /// The head of application `id` and its arguments in order.
    pub fn spine(&self, mut id: u64) -> Result<(u64, Vec<u64>)> {
        let mut arguments = Vec::new();
        while let Expr::App { function, arg } = self.expr(id)? {
            arguments.push(*arg);
            id = *function;
        }
        arguments.reverse();
        Ok((id, arguments))
    }

    pub(crate) fn constant(&self, name: &Name) -> Option<&Constant> {
        self.constants.get(&self.find_name(name)?)
    }

    /// The constant whose name has this id.
    pub(crate) fn constant_named(&self, id: u64) -> Option<&Constant> {
        self.constants.get(&id)
    }

    pub fn is_constant(&self, name: &Name) -> bool {
        self.constant(name).is_some()
    }

    /// The names of these name ids.
    pub fn names(&self, ids: &[u64]) -> Vec<Name> {
        ids.iter().map(|id| self.name(*id)).collect()
    }

    /// Every declared constant with its number of universe parameters.
    pub fn environment(&self) -> Vec<(Name, usize)> {
        let constants = self.constants.iter();
        constants
            .map(|(id, constant)| (self.name(*id), constant.level_params.len()))
            .collect()
    }

    /// The universe parameters of the last declaration.
    pub fn universes(&self) -> Vec<Name> {
        self.names(&self.last.edited().level_params)
    }

    /// The universe parameters and value of the definition or theorem `name`.
    pub(crate) fn definition(&self, name: &Name) -> Option<(Vec<Name>, u64)> {
        let constant = self.constant(name)?;
        let Kind::Definition { value } = constant.kind else {
            return None;
        };
        Some((self.names(&constant.level_params), value))
    }

    /// The name ids of the constants used by the expressions reachable from
    /// `roots`, visiting at most `limit` expressions.
    pub(crate) fn used_constants(&self, roots: &[u64], limit: usize) -> Result<BTreeSet<u64>> {
        let (mut seen, mut constants) = (BTreeSet::new(), BTreeSet::new());
        let mut pending = roots.to_vec();
        while let Some(id) = pending.pop() {
            if seen.len() == limit {
                break;
            }
            if seen.insert(id) {
                let row = self.expr(id)?;
                if let Expr::Const { name, .. } = row {
                    constants.insert(*name);
                }
                pending.extend(row.children().into_iter().map(|(_, child)| child));
            }
        }
        Ok(constants)
    }

    /// Adds `term`, written for a place under `depth` binders, and returns
    /// its expression id. Existing names, levels and expressions are reused.
    /// A variable, constant or universe that is not in scope there is an
    /// [`OutOfScope`] error.
    pub fn insert(&mut self, term: &Term, depth: u64) -> Result<u64> {
        self.place(term, depth, 0)
    }

    /// Adds `term` under `inner` binders of its own inside the place.
    fn place(&mut self, term: &Term, depth: u64, inner: u64) -> Result<u64> {
        let row = match term {
            Term::Bvar(index) if *index < depth + inner => Expr::Bvar(*index),
            Term::Bvar(_) => return Err(OutOfScope("a variable is out of scope".into()).into()),
            // Its loose variables refer to the place, so it cannot go under new binders.
            Term::Row(id) if inner == 0 => return self.expr(*id).map(|_| *id),
            Term::Row(_) => return Err("an existing expression is placed under a binder".into()),
            Term::Sort(level) => Expr::Sort(self.insert_level(level)?),
            Term::Const(name, levels) => Expr::Const {
                name: self.constant_id(name)?,
                us: levels
                    .iter()
                    .map(|level| self.insert_level(level))
                    .collect::<Result<_>>()?,
            },
            Term::App(function, argument) => Expr::App {
                function: self.place(function, depth, inner)?,
                arg: self.place(argument, depth, inner)?,
            },
            Term::Lam(binder) | Term::Pi(binder) => {
                let binding = Binding {
                    name: self.insert_name(&binder.name),
                    ty: self.place(&binder.ty, depth, inner)?,
                    body: self.place(&binder.body, depth, inner + 1)?,
                    binder_info: binder.info,
                };
                if matches!(term, Term::Lam(_)) {
                    Expr::Lam(binding)
                } else {
                    Expr::ForallE(binding)
                }
            }
            Term::Let(binding) => Expr::LetE {
                name: self.insert_name(&binding.name),
                ty: self.place(&binding.ty, depth, inner)?,
                value: self.place(&binding.value, depth, inner)?,
                body: self.place(&binding.body, depth, inner + 1)?,
                nondep: binding.nondep,
            },
            Term::Nat(digits) => Expr::NatVal(digits.clone()),
            Term::Str(text) => Expr::StrVal(text.clone()),
            Term::Proj(structure, idx, value) => Expr::Proj {
                structure: self.constant_id(structure)?,
                idx: *idx,
                value: self.place(value, depth, inner)?,
            },
        };
        Ok(self.intern(row))
    }

    fn intern(&mut self, row: Expr) -> u64 {
        let (id, added) = self.exprs.intern(row);
        if added {
            self.added.push(Added::Expr(id));
        }
        id
    }

    fn insert_level(&mut self, level: &Level) -> Result<u64> {
        let row = match level {
            Level::Zero => return Ok(0),
            Level::Succ(inner) => LevelRow::Succ(self.insert_level(inner)?),
            Level::Max(a, b) => LevelRow::Max([self.insert_level(a)?, self.insert_level(b)?]),
            Level::IMax(a, b) => LevelRow::Imax([self.insert_level(a)?, self.insert_level(b)?]),
            Level::Param(name) => {
                let params = &self.last.edited().level_params;
                let id = self.find_name(name).filter(|id| params.contains(id));
                LevelRow::Param(id.ok_or_else(|| OutOfScope(format!("unknown universe {name}")))?)
            }
        };
        let (id, added) = self.levels.intern(row);
        if added {
            self.added.push(Added::Level(id));
        }
        Ok(id)
    }

    fn insert_name(&mut self, name: &Name) -> u64 {
        name.0.iter().fold(0, |pre, part| {
            let row = match part {
                Part::Str(text) => NameRow::Str {
                    pre,
                    str: text.clone(),
                },
                Part::Num(i) => NameRow::Num { pre, i: *i },
            };
            let (id, added) = self.names.intern(row);
            if added {
                self.added.push(Added::Name(id));
            }
            id
        })
    }

    /// The name id of a declared constant.
    fn constant_id(&self, name: &Name) -> Result<u64> {
        self.find_name(name)
            .filter(|id| self.constants.contains_key(id))
            .ok_or_else(|| OutOfScope(format!("unknown constant {name}")).into())
    }

    fn find_name(&self, name: &Name) -> Option<u64> {
        name.0.iter().try_fold(0, |pre, part| {
            self.names.find(&match part {
                Part::Str(text) => NameRow::Str {
                    pre,
                    str: text.clone(),
                },
                Part::Num(i) => NameRow::Num { pre, i: *i },
            })
        })
    }

    /// The export with expression `new`, added for the place at `path`, in
    /// place of the subterm there, or `None` if `new` equals the subterm up
    /// to binder names.
    pub fn replace(mut self, path: &[Step], new: u64) -> Result<Option<Vec<u8>>> {
        if self.alpha_equal(self.subterm(path)?, new)? {
            return Ok(None);
        }
        let value = self.rebuild(self.value(), path, new)?;
        self.last.edited_mut().value = value;
        let mut bytes = std::mem::take(&mut self.prefix);
        for added in &self.added {
            let line = match *added {
                Added::Name(id) => serde_json::to_vec(&NameLine {
                    id,
                    row: &self.names.rows[&id],
                }),
                Added::Level(il) => serde_json::to_vec(&LevelLine {
                    il,
                    row: &self.levels.rows[&il],
                }),
                Added::Expr(ie) => serde_json::to_vec(&ExprLine {
                    ie,
                    row: &self.exprs.rows[&ie],
                }),
            };
            bytes.extend(line?);
            bytes.push(b'\n');
        }
        bytes.extend(serde_json::to_vec(&self.last)?);
        bytes.push(b'\n');
        Ok(Some(bytes))
    }

    /// Copies the expressions from `id` along `path`, so that shared rows stay
    /// unchanged, and puts `replacement` at its end.
    fn rebuild(&mut self, id: u64, path: &[Step], replacement: u64) -> Result<u64> {
        let Some((step, rest)) = path.split_first() else {
            return Ok(replacement);
        };
        let mut row = self.expr(id)?.clone();
        let child = row
            .child_mut(*step)
            .ok_or_else(|| format!("expression {id} has no {step}"))?;
        *child = self.rebuild(*child, rest, replacement)?;
        Ok(self.intern(row))
    }

    /// Whether two expressions are equal up to binder names.
    fn alpha_equal(&self, a: u64, b: u64) -> Result<bool> {
        let (mut pending, mut seen) = (vec![(a, b)], HashSet::new());
        while let Some((a, b)) = pending.pop() {
            if a == b || !seen.insert((a, b)) {
                continue;
            }
            let (left, right) = (self.expr(a)?, self.expr(b)?);
            if left.shape() != right.shape() {
                return Ok(false);
            }
            let children = left.children().into_iter().zip(right.children());
            pending.extend(children.map(|((_, a), (_, b))| (a, b)));
        }
        Ok(true)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::{arena::Arena, text, typing};

    pub(crate) fn rows(rows: &[Value]) -> Graph {
        let bytes: String = rows.iter().map(|row| format!("{row}\n")).collect();
        Graph::parse(bytes.as_bytes()).unwrap()
    }

    /// `def id : ∀ (α : Type), α → α := fun α a => a`.
    fn identity() -> Graph {
        rows(&[
            json!({"meta": {"format": {"version": "3.1.0"}}}),
            json!({"in": 1, "str": {"pre": 0, "str": "α"}}),
            json!({"in": 2, "str": {"pre": 0, "str": "a"}}),
            json!({"il": 1, "succ": 0}),
            json!({"ie": 0, "sort": 1}),
            json!({"ie": 1, "bvar": 0}),
            json!({"ie": 2, "bvar": 1}),
            json!({"ie": 3, "forallE": {"name": 2, "type": 1, "body": 2, "binderInfo": "default"}}),
            json!({"ie": 4, "forallE": {"name": 1, "type": 0, "body": 3, "binderInfo": "default"}}),
            json!({"ie": 5, "lam": {"name": 2, "type": 1, "body": 1, "binderInfo": "default"}}),
            json!({"ie": 6, "lam": {"name": 1, "type": 0, "body": 5, "binderInfo": "default"}}),
            json!({"def": {"name": 0, "type": 4, "value": 6}}),
        ])
    }

    fn edit(graph: &Graph, path: &[Step], depth: u64, term: &Term) -> Result<Option<Vec<u8>>> {
        let mut graph = graph.clone();
        let new = graph.insert(term, depth)?;
        graph.replace(path, new)
    }

    #[test]
    fn rows_are_typed_and_paths_print_as_in_the_export() {
        let graph = identity();
        assert_eq!(graph.value(), 6);
        assert_eq!(graph.ty(), 4);
        let Expr::Lam(binding) = graph.expr(6).unwrap() else {
            panic!("a lambda");
        };
        assert_eq!((binding.ty, binding.body), (0, 5));
        assert_eq!(graph.subterm(&[Step::LamBody, Step::LamBody]).unwrap(), 1);
        assert_eq!(
            graph.scope(&[Step::LamBody, Step::LamBody]).unwrap(),
            [0, 1]
        );
        assert_eq!(Step::LetValue.to_string(), "letE.value");
        assert_eq!(
            serde_json::to_value([Step::Function, Step::ProjStruct]).unwrap(),
            json!(["app.fn", "proj.struct"])
        );
        assert!(Graph::parse(b"{\"ie\": 0, \"bogus\": 1}\n{\"def\": {}}\n").is_err());
    }

    #[test]
    fn edits_append_rows_and_keep_the_prefix_type_and_scope() {
        let graph = identity();
        let path = [Step::LamBody, Step::LamBody];
        let wrapper = Term::identity(Term::Bvar(1), Term::Row(1));
        let edited = edit(&graph, &path, 2, &wrapper).unwrap().unwrap();
        assert!(edited.starts_with(&graph.prefix));
        let edited = Graph::parse(&edited).unwrap();
        assert_eq!(edited.ty(), 4);
        let Expr::App { function, arg } = edited.expr(edited.subterm(&path).unwrap()).unwrap()
        else {
            panic!("an application");
        };
        assert_eq!(*arg, 1, "the original subterm is shared, not copied");
        let Expr::Lam(binding) = edited.expr(*function).unwrap() else {
            panic!("a lambda");
        };
        assert_eq!(binding.ty, 2, "the binder has the site's type");
        assert_eq!(
            edited.expr(6).unwrap(),
            graph.expr(6).unwrap(),
            "rows are unchanged"
        );
    }

    #[test]
    fn edits_that_only_rename_binders_or_leave_their_scope_change_nothing() {
        let graph = identity();
        let inner = [Step::LamBody, Step::LamBody];
        let same = |text| edit(&graph, &inner, 2, &text::parse(text).unwrap()).unwrap();
        assert_eq!(same("#0"), None);
        assert!(same("#1").is_some());
        let renamed = text::parse("fun (b : #0) => b").unwrap();
        assert_eq!(edit(&graph, &[Step::LamBody], 1, &renamed).unwrap(), None);
        assert!(edit(&graph, &inner, 2, &Term::Bvar(2)).is_err());
        let row_under_binder = Term::lam(Term::Bvar(0), Term::Row(1));
        assert!(edit(&graph, &inner, 2, &row_under_binder).is_err());
    }

    /// `axiom Pair.{u} : Sort u` with `Pair.{u}` already used, and a
    /// declaration with universe `u`.
    pub(crate) fn pair() -> Graph {
        rows(&[
            json!({"in": 1, "str": {"pre": 0, "str": "Pair"}}),
            json!({"in": 2, "str": {"pre": 0, "str": "u"}}),
            json!({"in": 3, "str": {"pre": 0, "str": "f"}}),
            json!({"il": 1, "param": 2}),
            json!({"ie": 0, "sort": 1}),
            json!({"axiom": {"name": 1, "levelParams": [2], "type": 0}}),
            json!({"ie": 1, "sort": 0}),
            json!({"ie": 2, "const": {"name": 1, "us": [1]}}),
            json!({"def": {"name": 3, "levelParams": [2], "type": 1, "value": 1}}),
        ])
    }

    #[test]
    fn inserting_reuses_rows_and_adds_names_levels_and_expressions() {
        let mut graph = pair();
        assert_eq!(
            graph.insert(&text::parse("Pair.{u}").unwrap(), 0).unwrap(),
            2
        );
        assert!(graph.added.is_empty(), "an existing row is reused");
        let term = text::parse("fun (x : Sort (max u 1)) => x").unwrap();
        graph.insert(&term, 0).unwrap();
        let kinds = |kind: fn(&Added) -> bool| graph.added.iter().any(kind);
        assert!(
            kinds(|row| matches!(row, Added::Name(_))),
            "the binder's name"
        );
        assert!(kinds(|row| matches!(row, Added::Level(_))), "new levels");
        assert!(
            kinds(|row| matches!(row, Added::Expr(_))),
            "new expressions"
        );
    }

    #[test]
    fn unknown_constants_universes_and_variables_are_out_of_scope() {
        for (text, depth) in [
            ("Foo", 0),
            ("Pair.{v}", 0),
            ("#1", 1),
            ("(Prop : Foo).1", 0),
        ] {
            let error = pair()
                .insert(&text::parse(text).unwrap(), depth)
                .unwrap_err();
            assert!(
                error.downcast_ref::<OutOfScope>().is_some(),
                "{text}: {error}"
            );
        }
    }

    /// Every seed's added rows and edited declaration read back as written:
    /// an identity wrapper at each site makes an export that parses to the
    /// same rows, plus the new ones.
    #[test]
    fn edited_exports_parse_back_for_every_seed() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("arena/corpus");
        let mut edited = 0;
        for seed in Arena::open(&corpus).unwrap().seeds("tutorial/").unwrap() {
            let Ok(graph) = Graph::parse(&seed.bytes) else {
                continue;
            };
            for site in typing::sites(&graph).unwrap().iter().take(4) {
                let original = graph.subterm(&site.path).unwrap();
                let wrapper = Term::identity(site.ty.clone(), Term::Row(original));
                let bytes = edit(&graph, &site.path, site.depth.into(), &wrapper).unwrap();
                let parsed = Graph::parse(&bytes.unwrap()).unwrap();
                assert_eq!(parsed.ty(), graph.ty(), "{}", seed.name);
                assert_eq!(parsed.constants.len(), graph.constants.len());
                assert!(parsed.exprs.rows.len() > graph.exprs.rows.len());
                edited += 1;
            }
        }
        assert!(edited > 100, "only {edited} edits");
    }
}
