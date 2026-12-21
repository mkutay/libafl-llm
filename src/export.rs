//! Lean export format 3.1.0. Rows can be shared, so an edit appends new
//! rows and copies only the path to the selected occurrence.

use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    error, fmt,
    hash::Hash,
    ops::Range,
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
    /// Mutable references to the children, with the steps that reach them.
    fn edges_mut(&mut self) -> Vec<(Step, &mut u64)> {
        use Step::*;
        match self {
            Self::App { function, arg } => vec![(Function, function), (Argument, arg)],
            Self::Lam(b) => vec![(LamType, &mut b.ty), (LamBody, &mut b.body)],
            Self::ForallE(b) => vec![(ForallType, &mut b.ty), (ForallBody, &mut b.body)],
            Self::LetE {
                ty, value, body, ..
            } => vec![(LetType, ty), (LetValue, value), (LetBody, body)],
            Self::Proj { value, .. } => vec![(ProjStruct, value)],
            Self::Mdata { expr, .. } => vec![(MdataExpr, expr)],
            _ => Vec::new(),
        }
    }

    /// The children and the steps that reach them, in export order.
    pub fn children(&self) -> Vec<(Step, u64)> {
        let mut row = self.clone();
        let children = row
            .edges_mut()
            .into_iter()
            .map(|(step, child)| (step, *child));
        children.collect()
    }

    pub fn child(&self, step: Step) -> Option<u64> {
        let mut children = self.children().into_iter();
        children.find(|(s, _)| *s == step).map(|(_, id)| id)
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
        for (_, child) in shape.edges_mut() {
            *child = 0;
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

impl NameRow {
    fn new(pre: u64, part: &Part) -> Self {
        match part {
            Part::Str(text) => Self::Str {
                pre,
                str: text.clone(),
            },
            Part::Num(i) => Self::Num { pre, i: *i },
        }
    }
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
        #[serde(rename = "meta")]
        _meta: IgnoredAny,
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
    Def(Edited),
    Thm(Edited),
    Opaque(Edited),
    Axiom(Constant),
    Quot(Constant),
    Inductive {
        types: Vec<InductiveRow>,
        ctors: Vec<ConstructorRow>,
        recs: Vec<Constant>,
    },
}

/// The fields needed for context and type inference.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Constant {
    name: u64,
    #[serde(rename = "type")]
    pub ty: u64,
    #[serde(default)]
    pub level_params: Vec<u64>,
}

#[derive(Deserialize)]
struct InductiveRow {
    #[serde(flatten)]
    header: Constant,
    #[serde(rename = "ctors")]
    _ctors: Vec<u64>,
    #[serde(rename = "numParams")]
    _num_params: u64,
    #[serde(rename = "numIndices")]
    _num_indices: u64,
}

#[derive(Deserialize)]
struct ConstructorRow {
    #[serde(flatten)]
    header: Constant,
    #[serde(rename = "numFields")]
    _num_fields: u64,
}

/// The fields written back when editing a value declaration.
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

    /// Only new rows go into the export, in dependency order.
    fn intern(&mut self, row: T, write: impl FnOnce(u64, &T) -> Result<()>) -> Result<u64> {
        if let Some(id) = self.find(&row) {
            return Ok(id);
        }
        let id = self
            .rows
            .last_key_value()
            .map_or(self.first, |(id, _)| id + 1);
        write(id, &row)?;
        if let Some(index) = self.index.get_mut() {
            index.insert(row.clone(), id);
        }
        self.rows.insert(id, row);
        Ok(id)
    }
}

/// Appends `line` as JSON and a newline.
fn write_line(bytes: &mut Vec<u8>, line: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *bytes, line)?;
    bytes.push(b'\n');
    Ok(())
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

#[derive(Clone)]
struct Target {
    declaration: usize,
    name: u64,
    kind: &'static str,
    fields: Edited,
}

/// An export with shared row tables and one selected value declaration.
#[derive(Clone)]
pub struct Graph {
    parent: Vec<u8>,
    /// Byte ranges of declaration lines, including their original line endings.
    declarations: Vec<Range<usize>>,
    values: Vec<Target>,
    selected: usize,
    names: Table<NameRow>,
    levels: Table<LevelRow>,
    exprs: Table<Expr>,
    /// Rows interned since parsing, in dependency order.
    added: Vec<u8>,
    /// Name id to declaration position and header.
    constants: BTreeMap<u64, (usize, Constant)>,
}

impl Graph {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::editable(bytes)?.ok_or_else(|| "export has no value declaration".into())
    }

    /// Start with the final value declaration selected, if there is one.
    pub(crate) fn editable(bytes: &[u8]) -> Result<Option<Self>> {
        let mut graph = Self {
            parent: bytes.to_vec(),
            declarations: Vec::new(),
            values: Vec::new(),
            selected: 0,
            names: Table::new(1),
            levels: Table::new(1),
            exprs: Table::new(0),
            added: Vec::new(),
            constants: BTreeMap::new(),
        };
        let mut offset = 0;
        for line in std::str::from_utf8(bytes)?.split_inclusive('\n') {
            let start = offset;
            offset += line.len();
            if line.trim().is_empty() {
                continue;
            }
            let row = serde_json::from_str(line).map_err(|error| {
                let start: String = line.chars().take(120).collect();
                format!("unreadable export row {start}: {error}")
            })?;
            match row {
                Line::Expr(line) => drop(graph.exprs.rows.insert(line.ie, line.row)),
                Line::Level(line) => drop(graph.levels.rows.insert(line.il, line.row)),
                Line::Name(line) => drop(graph.names.rows.insert(line.id, line.row)),
                Line::Declaration(row) => graph.declare(row, start..offset)?,
                Line::Meta { .. } => {}
            }
        }
        let Some(last) = graph.values.len().checked_sub(1) else {
            return Ok(None);
        };
        graph.selected = last;
        Ok(Some(graph))
    }

    fn declare(&mut self, row: DeclarationRow, range: Range<usize>) -> Result<()> {
        let declaration = self.declarations.len();
        self.declarations.push(range);
        let mut add = |constant: Constant| {
            self.constants
                .insert(constant.name, (declaration, constant));
        };
        let (kind, fields) = match row {
            DeclarationRow::Def(row) => ("def", row),
            DeclarationRow::Thm(row) => ("thm", row),
            DeclarationRow::Opaque(row) => ("opaque", row),
            DeclarationRow::Axiom(header) | DeclarationRow::Quot(header) => {
                add(header);
                return Ok(());
            }
            DeclarationRow::Inductive { types, ctors, recs } => {
                for row in types {
                    add(row.header);
                }
                for row in ctors {
                    add(row.header);
                }
                for header in recs {
                    add(header);
                }
                return Ok(());
            }
        };
        let name = fields
            .rest
            .get("name")
            .and_then(Value::as_u64)
            .ok_or("missing declaration name")?;
        add(Constant {
            name,
            ty: fields.ty,
            level_params: fields.level_params.clone(),
        });
        self.values.push(Target {
            declaration,
            name,
            kind,
            fields,
        });
        Ok(())
    }

    /// Value declarations in export order.
    pub fn value_declarations(
        &self,
    ) -> impl DoubleEndedIterator<Item = Name> + ExactSizeIterator + '_ {
        self.values.iter().map(|target| self.name(target.name))
    }

    pub fn select(&mut self, name: &Name) -> Result<()> {
        let selected = self
            .value_declarations()
            .rposition(|candidate| candidate == *name)
            .ok_or_else(|| format!("no value declaration named {name}"))?;
        self.selected = selected;
        Ok(())
    }

    fn target(&self) -> &Target {
        &self.values[self.selected]
    }

    pub(crate) fn target_id(&self) -> u64 {
        self.target().name
    }

    /// The expression id of the selected declaration's value.
    pub fn value(&self) -> u64 {
        self.target().fields.value
    }

    /// The expression id of the selected declaration's type.
    pub fn ty(&self) -> u64 {
        self.target().fields.ty
    }

    /// The universe parameters of the selected declaration.
    pub fn universes(&self) -> Vec<Name> {
        self.names(&self.target().fields.level_params)
    }

    pub fn expr(&self, id: u64) -> Result<&Expr> {
        let row = self.exprs.get(id);
        row.ok_or_else(|| format!("missing expression {id}").into())
    }

    /// A name id as a name; 0 is the anonymous name.
    pub fn name(&self, mut id: u64) -> Name {
        let mut parts = Vec::new();
        while id != 0 && parts.len() <= self.names.rows.len() {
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

    /// Visit binders outermost first. The Lean frontend needs the binder
    /// rows (including let values), while scope queries need their types.
    pub(crate) fn follow(&self, path: &[Step], mut bind: impl FnMut(u64, &Expr)) -> Result<u64> {
        let mut id = self.value();
        for &step in path {
            let row = self.expr(id)?;
            let child = row
                .child(step)
                .ok_or_else(|| format!("expression {id} has no {step}"))?;
            if step.binds() {
                bind(id, row);
            }
            id = child;
        }
        Ok(id)
    }

    /// The expression at `path` from the selected declaration's value.
    pub fn subterm(&self, path: &[Step]) -> Result<u64> {
        self.follow(path, |_, _| {})
    }

    /// The types of the binders that `path` enters, outermost first.
    pub fn scope(&self, path: &[Step]) -> Result<Vec<u64>> {
        let mut types = Vec::new();
        self.follow(path, |_, row| types.extend(row.binder_type()))?;
        Ok(types)
    }

    /// The constant whose name has this id.
    pub(crate) fn constant_named(&self, id: u64) -> Option<&Constant> {
        let (position, constant) = self.constants.get(&id)?;
        (*position < self.target().declaration).then_some(constant)
    }

    fn constant_id(&self, name: &Name) -> Option<u64> {
        self.find_name(name)
            .filter(|id| self.constant_named(*id).is_some())
    }

    pub fn is_constant(&self, name: &Name) -> bool {
        self.constant_id(name).is_some()
    }

    /// The names of these name ids.
    pub fn names(&self, ids: &[u64]) -> Vec<Name> {
        ids.iter().map(|id| self.name(*id)).collect()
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
        let constant = |name: &Name| {
            self.constant_id(name)
                .ok_or_else(|| OutOfScope(format!("unknown constant {name}")))
        };
        let row = match term {
            Term::Bvar(index) if *index < depth + inner => Expr::Bvar(*index),
            Term::Bvar(_) => return Err(OutOfScope("a variable is out of scope".into()).into()),
            // Its loose variables refer to the place, so it cannot go under new binders.
            Term::Row(id) if inner == 0 => return self.expr(*id).map(|_| *id),
            Term::Row(_) => return Err("an existing expression is placed under a binder".into()),
            Term::Sort(level) => Expr::Sort(self.insert_level(level)?),
            Term::Const(name, levels) => Expr::Const {
                name: constant(name)?,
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
                    name: self.insert_name(&binder.name)?,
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
                name: self.insert_name(&binding.name)?,
                ty: self.place(&binding.ty, depth, inner)?,
                value: self.place(&binding.value, depth, inner)?,
                body: self.place(&binding.body, depth, inner + 1)?,
                nondep: binding.nondep,
            },
            Term::Nat(digits) => Expr::NatVal(digits.clone()),
            Term::Str(text) => Expr::StrVal(text.clone()),
            Term::Proj(structure, idx, value) => Expr::Proj {
                structure: constant(structure)?,
                idx: *idx,
                value: self.place(value, depth, inner)?,
            },
        };
        self.intern(row)
    }

    fn intern(&mut self, row: Expr) -> Result<u64> {
        self.exprs.intern(row, |ie, row| {
            write_line(&mut self.added, &ExprLine { ie, row })
        })
    }

    fn insert_level(&mut self, level: &Level) -> Result<u64> {
        let row = match level {
            Level::Zero => return Ok(0),
            Level::Succ(inner) => LevelRow::Succ(self.insert_level(inner)?),
            Level::Max(a, b) => LevelRow::Max([self.insert_level(a)?, self.insert_level(b)?]),
            Level::IMax(a, b) => LevelRow::Imax([self.insert_level(a)?, self.insert_level(b)?]),
            Level::Param(name) => {
                let params = &self.target().fields.level_params;
                let id = self.find_name(name).filter(|id| params.contains(id));
                LevelRow::Param(id.ok_or_else(|| OutOfScope(format!("unknown universe {name}")))?)
            }
        };
        self.levels.intern(row, |il, row| {
            write_line(&mut self.added, &LevelLine { il, row })
        })
    }

    fn insert_name(&mut self, name: &Name) -> Result<u64> {
        name.0.iter().try_fold(0, |pre, part| {
            self.names.intern(NameRow::new(pre, part), |id, row| {
                write_line(&mut self.added, &NameLine { id, row })
            })
        })
    }

    fn find_name(&self, name: &Name) -> Option<u64> {
        let mut parts = name.0.iter();
        parts.try_fold(0, |pre, part| self.names.find(&NameRow::new(pre, part)))
    }

    /// The export with expression `new`, added for the place at `path`, in
    /// place of the subterm there, or `None` if `new` equals the subterm up
    /// to binder names.
    pub fn replace(mut self, path: &[Step], new: u64) -> Result<Option<Vec<u8>>> {
        if self.alpha_equal(self.subterm(path)?, new)? {
            return Ok(None);
        }
        let value = self.rebuild(self.value(), path, new)?;
        let target = &mut self.values[self.selected];
        target.fields.value = value;
        let line = &self.declarations[target.declaration];
        let later = &self.declarations[target.declaration + 1..];
        let mut bytes = Vec::with_capacity(self.parent.len() + self.added.len());
        bytes.extend_from_slice(&self.parent[..line.start]);
        // Move the intervening rows ahead of the edit, preserving all row ids.
        let mut start = line.end;
        for declaration in later {
            bytes.extend_from_slice(&self.parent[start..declaration.start]);
            start = declaration.end;
        }
        bytes.extend_from_slice(&self.parent[start..]);
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(&self.added);
        write_line(&mut bytes, &BTreeMap::from([(target.kind, &target.fields)]))?;
        for declaration in later {
            bytes.extend_from_slice(&self.parent[declaration.clone()]);
        }
        Ok(Some(bytes))
    }

    /// The helper accepts extra rows for inferred types after the parent.
    pub(crate) fn with_added_rows(&self) -> Vec<u8> {
        let mut bytes = self.parent.clone();
        if !self.added.is_empty() && !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(&self.added);
        bytes
    }

    /// Copies the expressions from `id` along `path`, so that shared rows stay
    /// unchanged, and puts `replacement` at its end.
    fn rebuild(&mut self, id: u64, path: &[Step], replacement: u64) -> Result<u64> {
        let Some((step, rest)) = path.split_first() else {
            return Ok(replacement);
        };
        let mut row = self.expr(id)?.clone();
        let mut edges = row.edges_mut().into_iter();
        let (_, child) = edges
            .find(|(s, _)| s == step)
            .ok_or_else(|| format!("expression {id} has no {step}"))?;
        *child = self.rebuild(*child, rest, replacement)?;
        self.intern(row)
    }

    /// Whether two expressions are equal up to binder names.
    pub(crate) fn alpha_equal(&self, a: u64, b: u64) -> Result<bool> {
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
    use serde_json::json;

    use super::*;
    use crate::{term::tests::binder, typing};

    pub(crate) fn rows(rows: &[Value]) -> Graph {
        let bytes: String = rows.iter().map(|row| format!("{row}\n")).collect();
        Graph::parse(bytes.as_bytes()).unwrap()
    }

    /// `def id : ∀ (α : Type), α → α := fun α a => a`.
    pub(crate) fn identity() -> Graph {
        rows(&[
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

    fn lambda(ty: Term, body: Term) -> Term {
        Term::Lam(Binder {
            name: Name::default(),
            info: BinderInfo::Default,
            ty: Box::new(ty),
            body: Box::new(body),
        })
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
        assert_eq!(Step::LetValue.to_string(), "letE.value");
        assert_eq!(graph.subterm(&[Step::LamBody, Step::LamBody]).unwrap(), 1);
        assert_eq!(
            graph.scope(&[Step::LamBody, Step::LamBody]).unwrap(),
            [0, 1]
        );
        assert_eq!(
            serde_json::to_value([Step::Function, Step::ProjStruct]).unwrap(),
            json!(["app.fn", "proj.struct"])
        );
        assert!(Graph::parse(b"{\"ie\": 0, \"bogus\": 1}\n{\"def\": {}}\n").is_err());
    }

    #[test]
    fn declarations_require_the_fields_of_their_kind() {
        let last = json!({"def": {"name": 2, "type": 0, "value": 0}});
        for incomplete in [
            json!({"def": {"name": 1, "type": 0}}),
            json!({"opaque": {"name": 1, "type": 0}}),
            json!({"inductive": {"types": [{"name": 1, "type": 0}], "ctors": [], "recs": []}}),
        ] {
            let bytes = format!("{incomplete}\n{last}\n");
            assert!(Graph::parse(bytes.as_bytes()).is_err(), "{incomplete}");
        }
        let graph = rows(&[
            json!({"in": 1, "str": {"pre": 0, "str": "f"}}),
            json!({"ie": 0, "sort": 0}),
            json!({"opaque": {"name": 1, "type": 0, "value": 0}}),
            last,
        ]);
        assert!(graph.is_constant(&Name::new(&["f"])));
    }

    #[test]
    fn edits_append_rows_and_keep_the_prefix_type_and_scope() {
        let graph = identity();
        let path = [Step::LamBody, Step::LamBody];
        let wrapper = Term::app(lambda(Term::Bvar(1), Term::Bvar(0)), Term::Row(1));
        let edited = edit(&graph, &path, 2, &wrapper).unwrap().unwrap();
        assert!(edited.starts_with(&graph.parent[..graph.declarations[0].start]));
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
    fn editing_a_middle_value_preserves_rows_and_other_declarations_verbatim() {
        let prefix = r#"{"meta": {}}
{"in": 1, "str":{"pre":0,"str":"before"}}
{"in": 2, "str":{"pre":0,"str":"middle"}}
{"il": 1, "succ":0}
{"ie": 0, "sort":1}
{"ie": 1, "sort":0}
{"def": {"name":1,"type":0,"value":1}}
"#;
        let middle = r#"{"opaque":{"name":2,"type":0,"value":1,"levelParams":[],"all":[2]}}
"#;
        let rows = r#"{"in": 3, "str":{"pre":0,"str":"after"}}
{"il": 2, "succ":1}
{"ie": 2, "bvar":0}
"#
        .replace('\n', "\r\n");
        let after = r#"{"thm": { "name":3, "type":0, "value":1 }}
"#;
        let more = r#"{"in": 4, "str":{"pre":0,"str":"last"}}
{"ie": 3, "sort":2}
"#;
        let last = r#"{"axiom": { "name":4, "type":3 }}"#;
        let parent = format!("{prefix}{middle}{rows}{after}{more}{last}");
        let mut graph = Graph::parse(parent.as_bytes()).unwrap();
        let name = Name::new(&["middle"]);
        graph.select(&name).unwrap();
        let term = Term::Lam(binder(
            "fresh",
            Term::Sort(Level::one().succ().succ()),
            Term::Bvar(0),
        ));
        let bytes = edit(&graph, &[], 0, &term).unwrap().unwrap();
        // The binder reuses bvar 0 and the new level builds on level 2, both from later rows.
        let added = r#"{"in":5,"str":{"pre":0,"str":"fresh"}}
{"il":3,"succ":2}
{"ie":4,"sort":3}
{"ie":5,"lam":{"name":5,"type":4,"body":2,"binderInfo":"default"}}
{"opaque":{"type":0,"value":5,"levelParams":[],"all":[2],"name":2}}
"#;
        assert_eq!(
            bytes,
            format!("{prefix}{rows}{more}{added}{after}{last}").as_bytes()
        );
        let mut parsed = Graph::parse(&bytes).unwrap();
        assert!(parsed.value_declarations().eq(graph.value_declarations()));
        assert_eq!(parsed.value(), 1);
        parsed.select(&name).unwrap();
        assert_eq!(
            parsed.decode(parsed.value(), &mut Budget::small()),
            Some(term)
        );
        parsed.select(&Name::new(&["before"])).unwrap();
        assert_eq!(parsed.value(), 1);
    }

    #[test]
    fn selection_limits_constants_and_universes_to_the_target_scope() {
        let mut graph = rows(&[
            json!({"in":1,"str":{"pre":0,"str":"a"}}),
            json!({"in":2,"str":{"pre":0,"str":"f"}}),
            json!({"in":3,"str":{"pre":0,"str":"g"}}),
            json!({"in":4,"str":{"pre":0,"str":"u"}}),
            json!({"in":5,"str":{"pre":0,"str":"v"}}),
            json!({"ie":0,"sort":0}),
            json!({"axiom":{"name":1,"type":0}}),
            json!({"def":{"name":2,"type":0,"value":0,"levelParams":[4]}}),
            json!({"opaque":{"name":3,"type":0,"value":0,"levelParams":[5]}}),
        ]);
        let [a, f, g, u, v] = ["a", "f", "g", "u", "v"].map(|s| Name::new(&[s]));
        assert!(graph.is_constant(&f));
        assert_eq!(graph.universes(), std::slice::from_ref(&v));
        graph.select(&f).unwrap();
        assert!(graph.is_constant(&a));
        assert_eq!(graph.universes(), std::slice::from_ref(&u));
        graph.insert(&Term::Sort(Level::Param(u)), 0).unwrap();
        for term in [
            Term::Const(f, vec![]),
            Term::Const(g, vec![]),
            Term::Sort(Level::Param(v)),
        ] {
            assert!(graph.insert(&term, 0).unwrap_err().is::<OutOfScope>());
        }
        assert!(graph.select(&a).is_err());
    }

    #[test]
    fn edits_that_only_rename_binders_or_leave_their_scope_change_nothing() {
        let graph = identity();
        let inner = [Step::LamBody, Step::LamBody];
        let same = |i| edit(&graph, &inner, 2, &Term::Bvar(i)).unwrap();
        assert_eq!(same(0), None);
        assert!(same(1).is_some());
        let renamed = Term::Lam(binder("b", Term::Bvar(0), Term::Bvar(0)));
        assert_eq!(edit(&graph, &[Step::LamBody], 1, &renamed).unwrap(), None);
        assert!(edit(&graph, &inner, 2, &Term::Bvar(2)).is_err());
        let row_under_binder = lambda(Term::Bvar(0), Term::Row(1));
        assert!(edit(&graph, &inner, 2, &row_under_binder).is_err());
    }

    /// `axiom Pair.{u} : Sort u` with `Pair.{u}` already used, and a
    /// declaration with universe `u`.
    fn pair() -> Graph {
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
    fn universes_are_the_parameters_of_the_selected_declaration() {
        assert_eq!(pair().universes(), [Name::new(&["u"])]);
        assert!(identity().universes().is_empty());
    }

    #[test]
    fn inserting_reuses_rows_and_adds_names_levels_and_expressions() {
        let mut graph = pair();
        assert_eq!(
            graph
                .insert(
                    &Term::Const(Name::new(&["Pair"]), vec![Level::Param(Name::new(&["u"]))]),
                    0
                )
                .unwrap(),
            2
        );
        assert!(graph.added.is_empty(), "an existing row is reused");
        let level = Level::Max(
            Box::new(Level::Param(Name::new(&["u"]))),
            Box::new(Level::one()),
        );
        let term = Term::Lam(binder("x", Term::Sort(level), Term::Bvar(0)));
        graph.insert(&term, 0).unwrap();
        let added = String::from_utf8(graph.added.clone()).unwrap();
        for key in ["{\"in\":", "{\"il\":", "{\"ie\":"] {
            assert!(added.contains(key), "{key} in {added}");
        }
    }

    #[test]
    fn unknown_constants_universes_and_variables_are_out_of_scope() {
        let foo = Name::new(&["Foo"]);
        for (term, depth) in [
            (Term::Const(foo.clone(), vec![]), 0),
            (
                Term::Const(Name::new(&["Pair"]), vec![Level::Param(Name::new(&["v"]))]),
                0,
            ),
            (Term::Bvar(1), 1),
            (Term::Proj(foo, 0, Box::new(Term::Sort(Level::Zero))), 0),
        ] {
            let error = pair().insert(&term, depth).unwrap_err();
            assert!(error.is::<OutOfScope>(), "{term:?}: {error}");
        }
    }

    #[test]
    fn identity_wrappers_parse_back_at_every_site_under_binders() {
        let graph = identity();
        let sites = typing::sites(&graph).unwrap();
        assert_eq!(sites.len(), 5);
        for site in sites {
            let original = graph.subterm(&site.path).unwrap();
            let wrapper = Term::app(lambda(site.ty, Term::Bvar(0)), Term::Row(original));
            let bytes = edit(&graph, &site.path, site.depth.into(), &wrapper).unwrap();
            let parsed = Graph::parse(&bytes.unwrap()).unwrap();
            assert_eq!(parsed.ty(), graph.ty());
            assert_eq!(parsed.constants.len(), graph.constants.len());
            assert!(parsed.exprs.rows.len() > graph.exprs.rows.len());
        }
    }
}
