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

    /// The original subterm and its local context, as export tables: the
    /// expected type, the binders in scope and the types of the constants used.
    pub fn context(&self, site: &Site) -> Result<(Value, Value)> {
        let mut current = self.field("value")?;
        let mut binders = Vec::new();
        for step in &site.path {
            let row = self.expr(current)?;
            if step == "lam.body" {
                let name = self.name(row["lam"]["name"].as_u64().unwrap_or(0));
                binders.push(json!({"name": name, "type": row["lam"]["type"]}));
            }
            current = self.child(current, step)?;
        }
        let original = self.excerpt(&[current], 96)?;
        let nearby = self.excerpt(&[current, site.ty], 160)?;
        let constants: BTreeSet<u64> = nearby["expressions"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, row)| row["const"]["name"].as_u64())
            .collect();
        let mut roots = vec![site.ty];
        roots.extend(binders.iter().filter_map(|binder| binder["type"].as_u64()));
        let mut dependencies = Vec::new();
        for (id, declaration) in constants
            .iter()
            .filter_map(|id| Some((id, self.declarations.get(id)?)))
            .take(12)
        {
            if let Some(ty) = declaration["type"].as_u64() {
                roots.push(ty);
                let universes = &declaration["levelParams"];
                dependencies.push(
                    json!({"name": self.name(*id), "type": ty, "universe_params": universes}),
                );
            }
        }
        let context = json!({
            "expected_type": site.ty,
            "binders": binders,
            "dependencies": dependencies,
            "tables": self.excerpt(&roots, 160)?,
            "note": "Each binder type is in the scope where its binder is introduced; dependency types have their own universe parameters.",
        });
        Ok((original, context))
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

    /// The rows reachable from `roots`, keeping at most `limit` expressions.
    fn excerpt(&self, roots: &[u64], limit: usize) -> Result<Value> {
        let mut expressions = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut levels = BTreeSet::new();
        let mut pending: Vec<u64> = roots.iter().rev().copied().collect();
        let mut truncated = false;
        while let Some(id) = pending.pop() {
            if expressions.contains_key(&id) {
                continue;
            }
            if expressions.len() == limit {
                truncated = true;
                break;
            }
            let row = self.expr(id)?;
            for kind in ["lam", "forallE", "letE", "const"] {
                names.extend(row[kind]["name"].as_u64());
            }
            names.extend(row["proj"]["typeName"].as_u64());
            levels.extend(row["sort"].as_u64());
            levels.extend(
                row["const"]["us"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_u64),
            );
            pending.extend(children(row).into_iter().rev());
            expressions.insert(id, row.clone());
        }
        let mut level_rows = BTreeMap::new();
        let mut pending: Vec<u64> = levels.into_iter().collect();
        while let Some(id) = pending.pop() {
            let Some(row) = self.levels.get(&id) else {
                continue;
            };
            if level_rows.insert(id, row.clone()).is_some() {
                continue;
            }
            names.extend(row["param"].as_u64());
            pending.extend(row["succ"].as_u64());
            for key in ["max", "imax"] {
                pending.extend(
                    row[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_u64),
                );
            }
        }
        let names: BTreeMap<u64, String> = names
            .into_iter()
            .filter(|id| *id != 0)
            .map(|id| (id, self.name(id)))
            .collect();
        Ok(
            json!({"roots": roots, "expressions": expressions, "names": names, "levels": level_rows, "truncated": truncated}),
        )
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
    fn context_lists_the_expected_type_and_binders_in_order() {
        let graph = Graph::parse(&identity()).unwrap();
        let (original, context) = graph.context(&innermost(&graph)).unwrap();
        assert_eq!(original["expressions"]["1"], json!({"bvar": 0}));
        assert_eq!(context["expected_type"], 2);
        assert_eq!(
            context["binders"],
            json!([{"name": "α", "type": 0}, {"name": "a", "type": 1}])
        );
        assert_eq!(context["tables"]["truncated"], false);
        assert_eq!(
            children(&json!({"proj": {"typeName": 1, "idx": 0, "struct": 7}})),
            [7]
        );
    }
}
