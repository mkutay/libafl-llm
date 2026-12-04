//! Lean export graphs: edit sites, prompt context and copy-on-write edits.
//!
//! An edit replaces one subterm of the last declaration's value. New rows are
//! appended after the existing ones and only the path from the value to the
//! subterm is rebuilt, so shared nodes, the declaration's type and every other
//! declaration stay unchanged.

use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    error, fmt,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Result,
    term::{BinderInfo, Level, Name, Part, Term},
};

/// How deeply rendered expressions may nest before the text is cut off.
const MAX_NESTING: usize = 256;

/// A subterm of the last declaration's value with a known expected type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Site {
    /// Edges from the value to the subterm, each `lam.body` or `letE.value`.
    pub path: Vec<String>,
    /// The expression id of the expected type, valid in the site's scope.
    pub ty: u64,
    /// The number of bound variables in scope.
    pub depth: u32,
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

/// The rows of one kind by id, without their id field.
#[derive(Clone)]
struct Table {
    /// The field that holds a row's id in the export.
    key: &'static str,
    /// The first id that a row may have; lower ids are implicit.
    first: u64,
    rows: BTreeMap<u64, Value>,
    /// Ids by serialized row, built on first use.
    index: OnceCell<HashMap<String, u64>>,
}

impl Table {
    fn new(key: &'static str, first: u64) -> Self {
        Self {
            key,
            first,
            rows: BTreeMap::new(),
            index: OnceCell::new(),
        }
    }

    fn get(&self, id: u64) -> Option<&Value> {
        self.rows.get(&id)
    }

    fn index(&self) -> &HashMap<String, u64> {
        self.index.get_or_init(|| {
            let mut index = HashMap::new();
            for (id, row) in self.rows.iter().rev() {
                index.insert(row.to_string(), *id);
            }
            index
        })
    }

    fn find(&self, row: &Value) -> Option<u64> {
        self.index().get(&row.to_string()).copied()
    }

    /// The id of `row`; a new row is also appended to `added` with its id.
    fn intern(&mut self, row: Value, added: &mut Vec<Value>) -> u64 {
        if let Some(id) = self.find(&row) {
            return id;
        }
        let id = self
            .rows
            .last_key_value()
            .map_or(self.first, |(id, _)| id + 1);
        if let Some(index) = self.index.get_mut() {
            index.insert(row.to_string(), id);
        }
        let mut numbered = json!({self.key: id});
        numbered
            .as_object_mut()
            .expect("an object")
            .extend(row.as_object().expect("rows are objects").clone());
        added.push(numbered);
        self.rows.insert(id, row);
        id
    }
}

/// The rows of one export, with its last declaration ready to edit.
#[derive(Clone)]
pub struct Graph {
    /// Every line before the last declaration.
    prefix: Vec<u8>,
    declaration: Value,
    kind: &'static str,
    names: Table,
    levels: Table,
    expressions: Table,
    /// Rows to write after the prefix, in the order they were created.
    added: Vec<Value>,
    /// Declared constants by name id.
    declarations: BTreeMap<u64, Value>,
}

impl Graph {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes)?.trim_end_matches(['\n', '\r']);
        let split = text.rfind('\n').map_or(0, |i| i + 1);
        let declaration: Value = serde_json::from_str(&text[split..])?;
        let kind = ["def", "thm", "opaque"]
            .into_iter()
            .find(|kind| declaration.get(*kind).is_some())
            .ok_or("the last export row is not a definition, theorem or opaque constant")?;
        let mut graph = Self {
            prefix: text.as_bytes()[..split].to_vec(),
            declaration,
            kind,
            names: Table::new("in", 1),
            levels: Table::new("il", 1),
            expressions: Table::new("ie", 0),
            added: Vec::new(),
            declarations: BTreeMap::new(),
        };
        for line in text[..split].lines() {
            let mut row: Value = serde_json::from_str(line)?;
            let constants = ["def", "thm", "opaque", "axiom", "quot"].map(|kind| &row[kind]);
            let inductives = ["types", "ctors", "recs"]
                .into_iter()
                .flat_map(|group| row["inductive"][group].as_array().into_iter().flatten());
            for constant in constants.into_iter().chain(inductives) {
                if let Some(id) = constant["name"].as_u64() {
                    graph.declarations.insert(id, constant.clone());
                }
            }
            for table in [&mut graph.names, &mut graph.levels, &mut graph.expressions] {
                if let Some(id) = row.get(table.key).and_then(Value::as_u64) {
                    row.as_object_mut()
                        .ok_or("a row is not an object")?
                        .remove(table.key);
                    table.rows.insert(id, row);
                    break;
                }
            }
        }
        Ok(graph)
    }

    /// Sites reached through leading lambdas, paired with the foralls of the
    /// declared type, and through let values.
    pub fn sites(&self) -> Result<Vec<Site>> {
        let mut sites = Vec::new();
        self.walk(
            self.field("value")?,
            self.field("type")?,
            &[],
            0,
            &mut sites,
        )?;
        Ok(sites)
    }

    fn walk(
        &self,
        value: u64,
        ty: u64,
        path: &[String],
        depth: u32,
        sites: &mut Vec<Site>,
    ) -> Result<()> {
        if depth > 64 || sites.len() > 128 {
            return Ok(());
        }
        let (row, ty_row) = (self.expr(value)?, self.expr(ty)?);
        let mut visit = |step: &str, value: u64, ty: u64, depth: u32| {
            let mut path = path.to_vec();
            path.push(step.to_owned());
            sites.push(Site {
                path: path.clone(),
                ty,
                depth,
            });
            self.walk(value, ty, &path, depth, sites)
        };
        if let (Some(body), Some(body_ty)) = (
            row["lam"]["body"].as_u64(),
            ty_row["forallE"]["body"].as_u64(),
        ) {
            visit("lam.body", body, body_ty, depth + 1)?;
        }
        if let (Some(value), Some(value_ty)) =
            (row["letE"]["value"].as_u64(), row["letE"]["type"].as_u64())
        {
            visit("letE.value", value, value_ty, depth)?;
        }
        Ok(())
    }

    /// The expression id of the subterm at `site`.
    pub fn original(&self, site: &Site) -> Result<u64> {
        if !self.sites()?.contains(site) {
            return Err("the site is not in this export".into());
        }
        self.subterm(self.field("value")?, &site.path)
    }

    /// The export with expression `new`, added for the scope of `site`, in
    /// place of the subterm there, or `None` if `new` equals the subterm up
    /// to binder names.
    pub fn replace(mut self, site: &Site, new: u64) -> Result<Option<Vec<u8>>> {
        if self.alpha_equal(self.original(site)?, new)? {
            return Ok(None);
        }
        let root = self.field("value")?;
        self.declaration[self.kind]["value"] = self.rebuild(root, &site.path, new)?.into();
        let mut bytes = self.prefix;
        for row in self.added.iter().chain([&self.declaration]) {
            bytes.extend(serde_json::to_vec(row)?);
            bytes.push(b'\n');
        }
        Ok(Some(bytes))
    }

    /// The original subterm and its local context, as Lean-like text: the
    /// expected type, the binders in scope and the types of the constants
    /// that the subterm and its type use. A variable bound outside the
    /// subterm is written `#N`, its de Bruijn index at the site.
    pub fn context(&self, site: &Site) -> Result<(String, String)> {
        let mut current = self.field("value")?;
        let mut binders = Vec::new();
        for step in &site.path {
            let row = &self.expr(current)?["lam"];
            if step == "lam.body" {
                binders.push((id_of(row, "name")?, id_of(row, "type")?));
            }
            current = self.child(current, step)?;
        }
        let original = self.render(current, 0, 1200)?;
        let mut context = format!("Expected type: {}\n", self.render(site.ty, 0, 600)?);
        if !binders.is_empty() {
            context += "Bound variables, nearest first:\n";
        }
        let depth = binders.len();
        for (i, (name, ty)) in binders.iter().enumerate().rev() {
            // Binder i's type lies outside binders i and later, so its free
            // variables are shifted to their index at the site.
            let ty = self.render(*ty, (depth - i) as u64, 400)?;
            context += &format!("#{} {} : {ty}\n", depth - 1 - i, self.binder(*name));
        }
        let mut constants = Vec::new();
        for (id, declaration) in self
            .used_constants(&[current, site.ty], 160)?
            .iter()
            .filter_map(|id| Some((*id, self.declarations.get(id)?)))
            .take(12)
        {
            let params: Vec<String> = declaration["levelParams"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|name| Some(self.name(name.as_u64()?).to_string()))
                .collect();
            let universes = if params.is_empty() {
                String::new()
            } else {
                format!(".{{{}}}", params.join(", "))
            };
            let ty = self.render(id_of(declaration, "type")?, 0, 400)?;
            constants.push(format!("{}{universes} : {ty}\n", self.name(id)));
        }
        if !constants.is_empty() {
            context += "Constants used:\n";
            context += &constants.concat();
        }
        Ok((original, context))
    }

    /// The text of an expression (see [`crate::term`]), cut off with `…`
    /// after about `limit` bytes or [`MAX_NESTING`] nested expressions.
    /// Variables bound outside it are written `#N`, with `shift` added to N.
    pub fn render(&self, id: u64, shift: u64, limit: usize) -> Result<String> {
        let mut printer = Printer {
            graph: self,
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

    /// Every declared constant with its number of universe parameters.
    pub fn environment(&self) -> Vec<(Name, usize)> {
        let params = |constant: &Value| constant["levelParams"].as_array().map_or(0, Vec::len);
        let constants = self.declarations.iter();
        constants
            .map(|(id, constant)| (self.name(*id), params(constant)))
            .collect()
    }

    /// The universe parameters of the last declaration.
    pub fn universes(&self) -> Vec<Name> {
        let params = self.declaration[self.kind]["levelParams"].as_array();
        let ids = params.into_iter().flatten().filter_map(Value::as_u64);
        ids.map(|id| self.name(id)).collect()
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
            Term::Bvar(index) if *index < depth + inner => json!({"bvar": index}),
            Term::Bvar(_) => return Err(OutOfScope("a variable is out of scope".into()).into()),
            // Its loose variables refer to the place, so it cannot go under new binders.
            Term::Row(id) if inner == 0 => return self.expr(*id).map(|_| *id),
            Term::Row(_) => return Err("an existing expression is placed under a binder".into()),
            Term::Sort(level) => json!({"sort": self.insert_level(level)?}),
            Term::Const(name, levels) => {
                let name = self.constant(name)?;
                let levels = levels
                    .iter()
                    .map(|level| self.insert_level(level))
                    .collect::<Result<Vec<_>>>()?;
                json!({"const": {"name": name, "us": levels}})
            }
            Term::App(function, argument) => json!({"app": {
                "fn": self.place(function, depth, inner)?,
                "arg": self.place(argument, depth, inner)?,
            }}),
            Term::Lam(binder) | Term::Pi(binder) => {
                let kind = if matches!(term, Term::Lam(_)) {
                    "lam"
                } else {
                    "forallE"
                };
                json!({kind: {
                    "name": self.insert_name(&binder.name),
                    "type": self.place(&binder.ty, depth, inner)?,
                    "body": self.place(&binder.body, depth, inner + 1)?,
                    "binderInfo": binder.info.export(),
                }})
            }
            Term::Let(binding) => json!({"letE": {
                "name": self.insert_name(&binding.name),
                "type": self.place(&binding.ty, depth, inner)?,
                "value": self.place(&binding.value, depth, inner)?,
                "body": self.place(&binding.body, depth, inner + 1)?,
                "nondep": binding.nondep,
            }}),
            Term::Nat(digits) => json!({"natVal": digits}),
            Term::Str(text) => json!({"strVal": text}),
            Term::Proj(structure, idx, value) => json!({"proj": {
                "typeName": self.constant(structure)?,
                "idx": idx,
                "struct": self.place(value, depth, inner)?,
            }}),
        };
        Ok(self.expressions.intern(row, &mut self.added))
    }

    fn insert_level(&mut self, level: &Level) -> Result<u64> {
        let row = match level {
            Level::Zero => return Ok(0),
            Level::Succ(inner) => json!({"succ": self.insert_level(inner)?}),
            Level::Max(left, right) => {
                json!({"max": [self.insert_level(left)?, self.insert_level(right)?]})
            }
            Level::IMax(left, right) => {
                json!({"imax": [self.insert_level(left)?, self.insert_level(right)?]})
            }
            Level::Param(name) => {
                let params = &self.declaration[self.kind]["levelParams"];
                let id = self
                    .find_name(name)
                    .filter(|id| {
                        params
                            .as_array()
                            .is_some_and(|ps| ps.contains(&(*id).into()))
                    })
                    .ok_or_else(|| OutOfScope(format!("unknown universe {name}")))?;
                json!({"param": id})
            }
        };
        Ok(self.levels.intern(row, &mut self.added))
    }

    fn insert_name(&mut self, name: &Name) -> u64 {
        name.0.iter().fold(0, |prefix, part| {
            let row = match part {
                Part::Str(text) => json!({"str": {"pre": prefix, "str": text}}),
                Part::Num(n) => json!({"num": {"pre": prefix, "i": n}}),
            };
            self.names.intern(row, &mut self.added)
        })
    }

    /// The name id of a declared constant.
    fn constant(&self, name: &Name) -> Result<u64> {
        self.find_name(name)
            .filter(|id| self.declarations.contains_key(id))
            .ok_or_else(|| OutOfScope(format!("unknown constant {name}")).into())
    }

    fn find_name(&self, name: &Name) -> Option<u64> {
        name.0.iter().try_fold(0, |prefix, part| {
            self.names.find(&match part {
                Part::Str(text) => json!({"str": {"pre": prefix, "str": text}}),
                Part::Num(n) => json!({"num": {"pre": prefix, "i": n}}),
            })
        })
    }

    /// The constants used by the expressions reachable from `roots`, visiting
    /// at most `limit` expressions.
    fn used_constants(&self, roots: &[u64], limit: usize) -> Result<BTreeSet<u64>> {
        let (mut seen, mut constants) = (BTreeSet::new(), BTreeSet::new());
        let mut pending = roots.to_vec();
        while let Some(id) = pending.pop() {
            if seen.len() == limit {
                break;
            }
            if seen.insert(id) {
                let row = self.expr(id)?;
                constants.extend(row["const"]["name"].as_u64());
                pending.extend(children(row));
            }
        }
        Ok(constants)
    }

    /// Whether two expressions are equal up to binder names.
    fn alpha_equal(&self, a: u64, b: u64) -> Result<bool> {
        let (mut pending, mut seen) = (vec![(a, b)], HashSet::new());
        while let Some((a, b)) = pending.pop() {
            if a == b || !seen.insert((a, b)) {
                continue;
            }
            let (left, right) = (self.expr(a)?, self.expr(b)?);
            if shape(left) != shape(right) {
                return Ok(false);
            }
            pending.extend(children(left).into_iter().zip(children(right)));
        }
        Ok(true)
    }

    fn field(&self, name: &str) -> Result<u64> {
        let id = self.declaration[self.kind][name].as_u64();
        id.ok_or_else(|| format!("the declaration has no {name}").into())
    }

    fn expr(&self, id: u64) -> Result<&Value> {
        self.expressions
            .get(id)
            .ok_or_else(|| format!("missing expression {id}").into())
    }

    fn child(&self, id: u64, step: &str) -> Result<u64> {
        let (kind, field) = step.split_once('.').ok_or("invalid site step")?;
        let child = self.expr(id)?[kind][field].as_u64();
        child.ok_or_else(|| format!("expression {id} has no {step}").into())
    }

    fn subterm(&self, root: u64, path: &[String]) -> Result<u64> {
        path.iter().try_fold(root, |id, step| self.child(id, step))
    }

    /// Copies the ancestors of the edited subterm, leaving shared nodes untouched.
    fn rebuild(&mut self, id: u64, path: &[String], replacement: u64) -> Result<u64> {
        let Some((step, rest)) = path.split_first() else {
            return Ok(replacement);
        };
        let (kind, field) = step.split_once('.').ok_or("invalid site step")?;
        let child = self.rebuild(self.child(id, step)?, rest, replacement)?;
        let mut row = self.expr(id)?.clone();
        row[kind][field] = child.into();
        Ok(self.expressions.intern(row, &mut self.added))
    }

    /// A name id as a name; 0 is the anonymous name.
    fn name(&self, mut id: u64) -> Name {
        let mut parts = Vec::new();
        while id != 0 && parts.len() < 64 {
            let Some(row) = self.names.get(id) else {
                parts.push(Part::Str(format!("?{id}")));
                break;
            };
            let (part, node) = match (row.get("str"), row.get("num")) {
                (Some(node), _) => (node["str"].as_str().map(|s| Part::Str(s.to_owned())), node),
                (_, Some(node)) => (node["i"].as_u64().map(Part::Num), node),
                _ => (None, row),
            };
            parts.push(part.unwrap_or_else(|| Part::Str(format!("?{id}"))));
            id = node["pre"].as_u64().unwrap_or(0);
        }
        parts.reverse();
        Name(parts)
    }

    /// A binder's name without macro scopes; `x` if that leaves nothing.
    fn binder(&self, id: u64) -> Name {
        let mut name = self.name(id);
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

    fn is_constant(&self, name: &Name) -> bool {
        self.find_name(name)
            .is_some_and(|id| self.declarations.contains_key(&id))
    }
}

/// Writes expressions as the text of [`crate::term`].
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

    fn node(&mut self, id: u64, atom: bool) -> Result<()> {
        let row = self.graph.expr(id)?;
        let (kind, node) = row
            .as_object()
            .and_then(|row| row.iter().next())
            .ok_or("empty expression row")?;
        let leaf = match kind.as_str() {
            "bvar" => {
                let index = node.as_u64().ok_or("invalid bound variable")?;
                let depth = self.bound.len() as u64;
                Some(match index.checked_sub(depth) {
                    None => self.bound[(depth - 1 - index) as usize].to_string(),
                    Some(outside) => format!("#{}", outside + self.shift),
                })
            }
            "sort" => Some(match self.level(node.as_u64().ok_or("invalid sort")?) {
                level if level == "0" => "Prop".to_owned(),
                level if level == "1" => "Type".to_owned(),
                level => {
                    let sort = format!("Sort {}", parenthesize(level));
                    if atom { format!("({sort})") } else { sort }
                }
            }),
            "const" => {
                let levels: Vec<String> = node["us"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|level| Some(self.level(level.as_u64()?)))
                    .collect();
                let name = self.graph.name(id_of(node, "name")?);
                Some(if levels.is_empty() {
                    name.to_string()
                } else {
                    format!("{name}.{{{}}}", levels.join(", "))
                })
            }
            "natVal" => Some(
                node.as_str()
                    .map_or_else(|| node.to_string(), str::to_owned),
            ),
            "strVal" => Some(node.to_string()),
            "mdata" => return self.expr(id_of(node, "expr")?, atom),
            _ => None,
        };
        if let Some(leaf) = leaf {
            self.write(&leaf);
            return Ok(());
        }
        let wrap = atom && kind != "proj";
        if wrap {
            self.write("(");
        }
        match kind.as_str() {
            "app" => {
                let function = id_of(node, "fn")?;
                let curried = self.graph.expr(function)?.get("app").is_some();
                self.expr(function, !curried)?;
                self.write(" ");
                self.expr(id_of(node, "arg")?, true)?;
            }
            "lam" | "forallE" | "letE" => {
                let name = self.fresh(self.graph.binder(id_of(node, "name")?));
                if kind == "letE" {
                    let nondep = node["nondep"].as_bool().unwrap_or(false);
                    self.write(&format!(
                        "{} {name} : ",
                        if nondep { "have" } else { "let" }
                    ));
                    self.expr(id_of(node, "type")?, false)?;
                    self.write(" := ");
                    self.expr(id_of(node, "value")?, false)?;
                    self.write("; ");
                } else {
                    let info = node["binderInfo"]
                        .as_str()
                        .and_then(BinderInfo::from_export);
                    let (open, close) = info.ok_or("invalid binder info")?.brackets();
                    let lambda = kind == "lam";
                    self.write(&format!(
                        "{}{open}{name} : ",
                        if lambda { "fun " } else { "∀ " }
                    ));
                    self.expr(id_of(node, "type")?, false)?;
                    self.write(&format!("{close}{}", if lambda { " => " } else { ", " }));
                }
                *self.scope.entry(name.clone()).or_default() += 1;
                self.bound.push(name);
                self.expr(id_of(node, "body")?, false)?;
                if let Some(name) = self.bound.pop() {
                    self.scope.entry(name).and_modify(|count| *count -= 1);
                }
            }
            "proj" => {
                self.write("(");
                self.expr(id_of(node, "struct")?, false)?;
                let structure = self.graph.name(id_of(node, "typeName")?);
                self.write(&format!(" : {structure}).{}", id_of(node, "idx")? + 1));
            }
            _ => return Err(format!("unknown expression kind {kind}").into()),
        }
        if wrap {
            self.write(")");
        }
        Ok(())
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

    /// A universe level: `0`, `u`, `u+1`, `max u v` or `imax u v`.
    fn level(&self, mut id: u64) -> String {
        let mut successors = 0;
        while let Some(inner) = self
            .graph
            .levels
            .get(id)
            .and_then(|row| row["succ"].as_u64())
        {
            successors += 1;
            id = inner;
        }
        if id == 0 {
            return successors.to_string();
        }
        let Some(row) = self.graph.levels.get(id) else {
            return format!("?{id}");
        };
        let base = if let Some(name) = row["param"].as_u64() {
            self.graph.name(name).to_string()
        } else {
            let (operator, pair) = match row.get("max") {
                Some(pair) => ("max", pair),
                None => ("imax", &row["imax"]),
            };
            let pair: Vec<String> = pair
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| Some(parenthesize(self.level(level.as_u64()?))))
                .collect();
            format!("{operator} {}", pair.join(" "))
        };
        match successors {
            0 => base,
            n => format!("{}+{n}", parenthesize(base)),
        }
    }
}

/// `text` in parentheses if it contains a space or a `+`.
fn parenthesize(text: String) -> String {
    if text.contains([' ', '+']) {
        format!("({text})")
    } else {
        text
    }
}

/// The expression, name or index that `field` of `node` refers to.
fn id_of(node: &Value, field: &str) -> Result<u64> {
    let id = node[field].as_u64();
    id.ok_or_else(|| format!("missing {field} in {node}").into())
}

/// The fields through which an expression row refers to other expressions.
const EDGES: [(&str, &str); 11] = [
    ("app", "fn"),
    ("app", "arg"),
    ("lam", "type"),
    ("lam", "body"),
    ("forallE", "type"),
    ("forallE", "body"),
    ("letE", "type"),
    ("letE", "value"),
    ("letE", "body"),
    ("proj", "struct"),
    ("mdata", "expr"),
];

/// An expression row without its children and, for a binder, its name.
fn shape(row: &Value) -> Value {
    let mut shape = row.clone();
    if let Some((kind, node)) = shape.as_object_mut().and_then(|row| row.iter_mut().next())
        && let Some(node) = node.as_object_mut()
    {
        if ["lam", "forallE", "letE"].contains(&kind.as_str()) {
            node.remove("name");
        }
        for (edge, field) in EDGES {
            if edge == kind {
                node.remove(field);
            }
        }
    }
    shape
}

/// The expression ids an expression row refers to.
fn children(row: &Value) -> Vec<u64> {
    EDGES
        .iter()
        .filter_map(|(kind, field)| row[*kind][*field].as_u64())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::{arena::Arena, term};

    /// `def id : ∀ (α : Type), α → α := fun α a => a`.
    fn identity() -> Vec<u8> {
        [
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
        ]
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>()
        .into_bytes()
    }

    fn innermost(graph: &Graph) -> Site {
        graph
            .sites()
            .unwrap()
            .into_iter()
            .find(|site| site.depth == 2)
            .unwrap()
    }

    #[test]
    fn sites_pair_lambda_bodies_with_forall_bodies() {
        let sites = Graph::parse(&identity()).unwrap().sites().unwrap();
        let paths: Vec<_> = sites
            .iter()
            .map(|site| (site.path.len(), site.ty, site.depth))
            .collect();
        assert_eq!(paths, [(1, 3, 1), (2, 2, 2)]);
    }

    /// Adds `term` at `site` and returns the edited export, if it changed.
    fn edit(graph: &Graph, site: &Site, term: &Term) -> Result<Option<Vec<u8>>> {
        let mut graph = graph.clone();
        let new = graph.insert(term, site.depth.into())?;
        graph.replace(site, new)
    }

    #[test]
    fn edits_append_rows_and_keep_the_prefix_type_and_scope() {
        let graph = Graph::parse(&identity()).unwrap();
        let site = innermost(&graph);
        let wrapper = Term::App(
            Box::new(Term::Lam(term::Binder {
                name: Name::default(),
                info: BinderInfo::Default,
                ty: Box::new(Term::Row(site.ty)),
                body: Box::new(Term::Bvar(0)),
            })),
            Box::new(Term::Row(graph.original(&site).unwrap())),
        );
        let edited = edit(&graph, &site, &wrapper).unwrap().unwrap();
        assert!(edited.starts_with(&graph.prefix));
        let edited = Graph::parse(&edited).unwrap();
        assert_eq!(edited.declaration["def"]["type"], 4);
        let root = edited.field("value").unwrap();
        let app = edited
            .expr(edited.subterm(root, &site.path).unwrap())
            .unwrap();
        let identity = edited.expr(app["app"]["fn"].as_u64().unwrap()).unwrap();
        assert_eq!(
            identity["lam"]["type"], 2,
            "the wrapper's binder has the site's type"
        );
        assert_eq!(
            app["app"]["arg"], 1,
            "the original subterm is shared, not copied"
        );
        assert_eq!(
            edited.expr(6).unwrap(),
            graph.expr(6).unwrap(),
            "existing rows are unchanged"
        );
    }

    #[test]
    fn edits_that_only_rename_binders_or_leave_their_scope_change_nothing() {
        let graph = Graph::parse(&identity()).unwrap();
        let site = innermost(&graph);
        let same = |text| edit(&graph, &site, &term::parse(text).unwrap()).unwrap();
        assert_eq!(same("#0"), None);
        let outer = Site {
            path: vec!["lam.body".into()],
            ty: 3,
            depth: 1,
        };
        let renamed = term::parse("fun (b : #0) => b").unwrap();
        assert_eq!(edit(&graph, &outer, &renamed).unwrap(), None);
        assert!(same("#1").is_some());
        assert!(edit(&graph, &site, &term::parse("#2").unwrap()).is_err());
        let row_under_binder = term::parse("fun (b : #0) => b").map(|term| match term {
            Term::Lam(binder) => Term::Lam(term::Binder {
                body: Box::new(Term::Row(1)),
                ..binder
            }),
            term => term,
        });
        assert!(edit(&graph, &site, &row_under_binder.unwrap()).is_err());
        let foreign = Site { depth: 3, ..site };
        assert!(edit(&graph, &foreign, &Term::Bvar(0)).is_err());
    }

    #[test]
    fn context_names_bound_variables_by_their_index_at_the_site() {
        let graph = Graph::parse(&identity()).unwrap();
        let (original, context) = graph.context(&innermost(&graph)).unwrap();
        assert_eq!(original, "#0");
        assert_eq!(
            context,
            "Expected type: #1\nBound variables, nearest first:\n#0 a : #1\n#1 α : Type\n"
        );
        assert_eq!(
            graph.render(4, 0, 100).unwrap(),
            "∀ (α : Type), ∀ (a : α), α"
        );
        assert_eq!(
            graph.render(6, 0, 100).unwrap(),
            "fun (α : Type) => fun (a : α) => a"
        );
        assert_eq!(graph.render(6, 0, 5).unwrap(), "fun (α : …");
    }

    #[test]
    fn rendering_covers_constants_levels_projections_and_literals() {
        let rows = [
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
            json!({"ie": 6, "letE": {"name": 2, "type": 1, "value": 5, "body": 6, "nondep": false}}),
            json!({"ie": 7, "bvar": 0}),
            json!({"ie": 8, "letE": {"name": 2, "type": 1, "value": 5, "body": 7, "nondep": false}}),
            json!({"def": {"name": 1, "type": 1, "value": 8}}),
        ];
        let bytes: String = rows.iter().map(|row| format!("{row}\n")).collect();
        let graph = Graph::parse(bytes.as_bytes()).unwrap();
        assert_eq!(
            graph.render(8, 0, 200).unwrap(),
            "let u : Sort (max u (u+1)) := (Prod.{u, u+1} (Sort (max u (u+1))) 7 : Prod).1; u"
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
            let root = graph.field("value").unwrap();
            let mut places = vec![(root, 0), (graph.field("type").unwrap(), 0)];
            for site in graph.sites().unwrap() {
                places.push((graph.subterm(root, &site.path).unwrap(), site.depth.into()));
            }
            let mut copy = graph.clone();
            for (id, depth) in places {
                let text = graph.render(id, 0, 20_000).unwrap();
                if text.contains('…') {
                    continue;
                }
                let context = |error| format!("{}: {error}\n{text}", seed.name);
                let term = term::parse(&text).map_err(context).unwrap();
                let new = copy.insert(&term, depth).map_err(context).unwrap();
                assert_eq!(copy.render(new, 0, 20_000).unwrap(), text, "{}", seed.name);
                checked += 1;
            }
        }
        assert!(checked > 300, "only {checked} terms were short enough");
    }

    /// `axiom Pair.{u} : Sort u` with `Pair.{u}` already used, and a
    /// declaration with universe `u`.
    fn pair() -> Graph {
        let rows = [
            json!({"in": 1, "str": {"pre": 0, "str": "Pair"}}),
            json!({"in": 2, "str": {"pre": 0, "str": "u"}}),
            json!({"in": 3, "str": {"pre": 0, "str": "f"}}),
            json!({"il": 1, "param": 2}),
            json!({"ie": 0, "sort": 1}),
            json!({"axiom": {"name": 1, "levelParams": [2], "type": 0}}),
            json!({"ie": 1, "sort": 0}),
            json!({"ie": 2, "const": {"name": 1, "us": [1]}}),
            json!({"def": {"name": 3, "levelParams": [2], "type": 1, "value": 1}}),
        ];
        let bytes: String = rows.iter().map(|row| format!("{row}\n")).collect();
        Graph::parse(bytes.as_bytes()).unwrap()
    }

    #[test]
    fn inserted_text_reuses_rows_and_prints_back_exactly() {
        let mut graph = pair();
        assert_eq!(
            graph.insert(&term::parse("Pair.{u}").unwrap(), 0).unwrap(),
            2
        );
        assert!(graph.added.is_empty(), "an existing row is reused");
        let text = "fun {x : Pair.{u}} => ∀ [«a b» : Sort (max u 1)], \
                    have y : Prop := (x : Pair).2; #0 «a b» y \"s\" 7";
        let id = graph.insert(&term::parse(text).unwrap(), 1).unwrap();
        assert_eq!(graph.render(id, 0, 200).unwrap(), text);
        assert!(
            graph.added.iter().any(|row| row["in"].is_u64()),
            "new binder names"
        );
        assert!(
            graph.added.iter().any(|row| row["il"].is_u64()),
            "new levels"
        );
    }

    #[test]
    fn printing_renames_shadowed_binders_and_binders_named_like_constants() {
        let mut graph = pair();
        let binder = |name: &str, body| {
            Term::Lam(term::Binder {
                name: Name(vec![Part::Str(name.into())]),
                info: BinderInfo::Default,
                ty: Box::new(Term::Sort(Level::Zero)),
                body: Box::new(body),
            })
        };
        let shadowed = binder("x", binder("x", Term::Bvar(1)));
        let id = graph.insert(&shadowed, 0).unwrap();
        let text = graph.render(id, 0, 200).unwrap();
        assert_eq!(text, "fun (x : Prop) => fun (x_1 : Prop) => x");
        let id = graph.insert(&binder("Pair", Term::Bvar(0)), 0).unwrap();
        assert_eq!(
            graph.render(id, 0, 200).unwrap(),
            "fun (Pair_1 : Prop) => Pair_1"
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
                .insert(&term::parse(text).unwrap(), depth)
                .unwrap_err();
            assert!(
                error.downcast_ref::<OutOfScope>().is_some(),
                "{text}: {error}"
            );
        }
    }
}
