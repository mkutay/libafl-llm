//! Lean export graphs: edit sites, prompt context and copy-on-write edits.
//!
//! An edit replaces one subterm of the last declaration's value. New
//! expression rows are appended after the existing ones and only the path from
//! the value to the subterm is rebuilt, so shared nodes, the declaration's type
//! and every other declaration stay unchanged.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Result, recipe::Recipe};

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

/// The rows of one export, with its last declaration ready to edit.
#[derive(Clone)]
pub struct Graph {
    /// Every line before the last declaration.
    prefix: Vec<u8>,
    declaration: Value,
    kind: &'static str,
    expressions: BTreeMap<u64, Value>,
    added: Vec<Value>,
    names: BTreeMap<u64, Value>,
    levels: BTreeMap<u64, Value>,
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
            expressions: BTreeMap::new(),
            added: Vec::new(),
            names: BTreeMap::new(),
            levels: BTreeMap::new(),
            declarations: BTreeMap::new(),
        };
        for line in text[..split].lines() {
            let mut row: Value = serde_json::from_str(line)?;
            if let Some(id) = row["in"].as_u64() {
                graph.names.insert(id, row.clone());
            }
            if let Some(id) = row["il"].as_u64() {
                graph.levels.insert(id, row.clone());
            }
            let constants = ["def", "thm", "opaque", "axiom"].map(|kind| &row[kind]);
            let inductives = ["types", "ctors", "recs"]
                .into_iter()
                .flat_map(|group| row["inductive"][group].as_array().into_iter().flatten());
            for constant in constants.into_iter().chain(inductives) {
                if let Some(id) = constant["name"].as_u64() {
                    graph.declarations.insert(id, constant.clone());
                }
            }
            if let Some(id) = row["ie"].as_u64() {
                row.as_object_mut()
                    .ok_or("expression row is not an object")?
                    .remove("ie");
                graph.expressions.insert(id, row);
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

    /// The export with `recipe` replacing the subterm at `site`, or `None` if
    /// the recipe reproduces the subterm.
    pub fn apply(mut self, site: &Site, recipe: &Recipe) -> Result<Option<Vec<u8>>> {
        if !self.sites()?.contains(site) {
            return Err("the site is not in this export".into());
        }
        let root = self.field("value")?;
        let old = self.subterm(root, &site.path)?;
        let new = self.build(recipe, old, site)?;
        if new == old {
            return Ok(None);
        }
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
            .constants(&[current, site.ty], 160)?
            .iter()
            .filter_map(|id| Some((*id, self.declarations.get(id)?)))
            .take(12)
        {
            let params: Vec<String> = declaration["levelParams"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|name| Some(self.name(name.as_u64()?)))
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

    /// Lean-like text for an expression, cut off after about `limit` bytes.
    /// Variables bound outside it are written `#N`, with `shift` added to N.
    pub fn render(&self, id: u64, shift: u64, limit: usize) -> Result<String> {
        let mut printer = Printer {
            graph: self,
            bound: Vec::new(),
            shift,
            limit,
            text: String::new(),
            cut: false,
        };
        printer.expr(id, false)?;
        Ok(printer.text)
    }

    /// The constants used by the expressions reachable from `roots`, visiting
    /// at most `limit` expressions.
    fn constants(&self, roots: &[u64], limit: usize) -> Result<BTreeSet<u64>> {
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

    fn field(&self, name: &str) -> Result<u64> {
        let id = self.declaration[self.kind][name].as_u64();
        id.ok_or_else(|| format!("the declaration has no {name}").into())
    }

    fn expr(&self, id: u64) -> Result<&Value> {
        self.expressions
            .get(&id)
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

    /// The id of an expression row, appending it unless an identical row exists.
    fn intern(&mut self, row: Value) -> u64 {
        if let Some((id, _)) = self
            .expressions
            .iter()
            .find(|(_, existing)| **existing == row)
        {
            return *id;
        }
        let id = self
            .expressions
            .last_key_value()
            .map_or(0, |(id, _)| id + 1);
        let mut numbered = row.clone();
        numbered["ie"] = id.into();
        self.added.push(numbered);
        self.expressions.insert(id, row);
        id
    }

    /// Builds the replacement; it only ever places subterms at the site's own scope.
    fn build(&mut self, recipe: &Recipe, old: u64, site: &Site) -> Result<u64> {
        Ok(match recipe {
            Recipe::Original => old,
            Recipe::Bvar(index) if *index < site.depth => self.intern(json!({"bvar": index})),
            Recipe::Bvar(_) => return Err("a variable is out of scope".into()),
            Recipe::App(function, argument) => {
                let function = self.build(function, old, site)?;
                let argument = self.build(argument, old, site)?;
                self.intern(json!({"app": {"fn": function, "arg": argument}}))
            }
            Recipe::Beta(inner) => {
                let argument = self.build(inner, old, site)?;
                let variable = self.intern(json!({"bvar": 0}));
                let identity = self.intern(json!({"lam": {"name": 0, "type": site.ty, "body": variable, "binderInfo": "default"}}));
                self.intern(json!({"app": {"fn": identity, "arg": argument}}))
            }
            Recipe::Let(inner) => {
                let value = self.build(inner, old, site)?;
                let variable = self.intern(json!({"bvar": 0}));
                self.intern(json!({"letE": {"name": 0, "type": site.ty, "value": value, "body": variable, "nondep": false}}))
            }
        })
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
        Ok(self.intern(row))
    }

    /// The dotted form of a name id; 0 is the anonymous name.
    fn name(&self, mut id: u64) -> String {
        let mut parts = Vec::new();
        while id != 0 && parts.len() < 64 {
            let Some(row) = self.names.get(&id) else {
                parts.push(format!("?{id}"));
                break;
            };
            let part = if row.get("str").is_some() {
                &row["str"]
            } else {
                &row["num"]
            };
            parts.push(
                part["str"]
                    .as_str()
                    .map_or_else(|| part["i"].to_string(), str::to_owned),
            );
            id = part["pre"].as_u64().unwrap_or(0);
        }
        parts.reverse();
        parts.join(".")
    }

    /// A binder's name without macro scopes; `x` if it is anonymous.
    fn binder(&self, id: u64) -> String {
        match self.name(id).split("._@").next() {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => "x".to_owned(),
        }
    }
}

/// Writes expressions as Lean-like text for prompts.
struct Printer<'a> {
    graph: &'a Graph,
    /// The names of the binders entered so far, innermost last.
    bound: Vec<String>,
    /// Added to the index of a variable bound outside the expression.
    shift: u64,
    limit: usize,
    text: String,
    /// Whether the text reached the limit; nothing more is written then.
    cut: bool,
}

impl Printer<'_> {
    fn write(&mut self, text: &str) {
        if !self.cut {
            self.text += text;
        }
    }

    /// Writes expression `id`, in parentheses if `atom` and it is not atomic.
    fn expr(&mut self, id: u64, atom: bool) -> Result<()> {
        if self.text.len() >= self.limit {
            self.write("…");
            self.cut = true;
            return Ok(());
        }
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
                    None => self.bound[(depth - 1 - index) as usize].clone(),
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
                    name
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
                let name = self.graph.binder(id_of(node, "name")?);
                let (open, close) = match kind.as_str() {
                    "lam" => ("fun (", ") => "),
                    "forallE" => ("∀ (", "), "),
                    _ => ("let ", "; "),
                };
                self.write(&format!("{open}{name} : "));
                self.expr(id_of(node, "type")?, false)?;
                if kind == "letE" {
                    self.write(" := ");
                    self.expr(id_of(node, "value")?, false)?;
                }
                self.write(close);
                self.bound.push(name);
                self.expr(id_of(node, "body")?, false)?;
                self.bound.pop();
            }
            "proj" => {
                self.expr(id_of(node, "struct")?, true)?;
                self.write(&format!(".{}", id_of(node, "idx")? + 1));
            }
            _ => return Err(format!("unknown expression kind {kind}").into()),
        }
        if wrap {
            self.write(")");
        }
        Ok(())
    }

    /// A universe level: `0`, `u`, `u+1`, `max u v` or `imax u v`.
    fn level(&self, mut id: u64) -> String {
        let mut successors = 0;
        while let Some(inner) = self
            .graph
            .levels
            .get(&id)
            .and_then(|row| row["succ"].as_u64())
        {
            successors += 1;
            id = inner;
        }
        if id == 0 {
            return successors.to_string();
        }
        let row = &self.graph.levels[&id];
        let base = if let Some(name) = row["param"].as_u64() {
            self.graph.name(name)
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

/// The expression ids an expression row refers to.
fn children(row: &Value) -> Vec<u64> {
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
    EDGES
        .iter()
        .filter_map(|(kind, field)| row[*kind][*field].as_u64())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn edits_append_rows_and_keep_the_prefix_type_and_scope() {
        let graph = Graph::parse(&identity()).unwrap();
        let site = innermost(&graph);
        let wrapper = Recipe::Beta(Box::new(Recipe::Original));
        let edited = graph.clone().apply(&site, &wrapper).unwrap().unwrap();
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
    fn identical_and_out_of_scope_edits_change_nothing() {
        let graph = Graph::parse(&identity()).unwrap();
        let site = innermost(&graph);
        assert_eq!(graph.clone().apply(&site, &Recipe::Bvar(0)).unwrap(), None);
        assert!(graph.clone().apply(&site, &Recipe::Bvar(2)).is_err());
        let foreign = Site { depth: 3, ..site };
        assert!(graph.apply(&foreign, &Recipe::Original).is_err());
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
            "let u : Sort (max u (u+1)) := (Prod.{u, u+1} (Sort (max u (u+1))) 7).1; u"
        );
    }
}
