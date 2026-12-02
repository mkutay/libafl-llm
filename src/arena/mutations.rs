//! Deterministic, scoped core edits inside already calibrated Arena parents.
pub(crate) mod replay;

use super::study::{self, Input, Options};
use crate::{Result, artifacts::sha256};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Clone)]
struct Site {
    path: Vec<String>,
    ty: u64,
    depth: u32,
    kind: &'static str,
}
#[derive(Clone)]
struct Graph {
    prefix: Vec<u8>,
    declaration: Value,
    kind: &'static str,
    expressions: BTreeMap<u64, Value>,
    added: Vec<Value>,
}

impl Graph {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let source = std::str::from_utf8(bytes)?.trim_end_matches(['\n', '\r']);
        let split = source.rfind('\n').map_or(0, |i| i + 1);
        let declaration: Value = serde_json::from_str(&source[split..])?;
        let kind = ["def", "thm", "opaque"]
            .into_iter()
            .find(|k| declaration.get(*k).is_some())
            .ok_or("last export row is not an ordinary declaration")?;
        let mut expressions = BTreeMap::new();
        for line in source[..split].lines() {
            let mut row: Value = serde_json::from_str(line)?;
            if let Some(id) = row["ie"].as_u64() {
                row.as_object_mut()
                    .ok_or("non-object expression")?
                    .remove("ie");
                expressions.insert(id, row);
            }
        }
        Ok(Self {
            prefix: source.as_bytes()[..split].to_vec(),
            declaration,
            kind,
            expressions,
            added: vec![],
        })
    }
    fn expr(&self, id: u64) -> Result<&Value> {
        self.expressions
            .get(&id)
            .ok_or_else(|| format!("missing expression {id}").into())
    }
    fn intern(&mut self, mut row: Value) -> u64 {
        if let Some(id) = self
            .expressions
            .iter()
            .find_map(|(id, r)| (r == &row).then_some(*id))
        {
            return id;
        }
        let id = self
            .expressions
            .last_key_value()
            .map_or(0, |(id, _)| id + 1);
        self.expressions.insert(id, row.clone());
        row["ie"] = id.into();
        self.added.push(row);
        id
    }
    fn walk(
        &self,
        value: u64,
        ty: u64,
        path: Vec<String>,
        depth: u32,
        result: &mut Vec<Site>,
    ) -> Result<()> {
        if depth > 64 || result.len() > 128 {
            return Ok(());
        }
        let value = self.expr(value)?;
        let expected = self.expr(ty)?;
        if value.get("lam").is_some() && expected.get("forallE").is_some() {
            let mut body_path = path.clone();
            body_path.push("lam.body".into());
            let body = value["lam"]["body"].as_u64().ok_or("lambda body missing")?;
            let body_ty = expected["forallE"]["body"]
                .as_u64()
                .ok_or("forall body missing")?;
            result.push(Site {
                path: body_path.clone(),
                ty: body_ty,
                depth: depth + 1,
                kind: "lambda_body",
            });
            self.walk(body, body_ty, body_path, depth + 1, result)?;
        }
        if value.get("letE").is_some() {
            let mut value_path = path;
            value_path.push("letE.value".into());
            let rhs = value["letE"]["value"].as_u64().ok_or("let value missing")?;
            let binder_ty = value["letE"]["type"].as_u64().ok_or("let type missing")?;
            result.push(Site {
                path: value_path.clone(),
                ty: binder_ty,
                depth,
                kind: "let_value",
            });
            self.walk(rhs, binder_ty, value_path, depth, result)?;
        }
        Ok(())
    }
    fn sites(&self) -> Result<Vec<Site>> {
        let value = self.declaration[self.kind]["value"]
            .as_u64()
            .ok_or("declaration value missing")?;
        let ty = self.declaration[self.kind]["type"]
            .as_u64()
            .ok_or("declaration type missing")?;
        let mut sites = vec![];
        self.walk(value, ty, vec![], 0, &mut sites)?;
        Ok(sites)
    }
    fn locate(&self, mut value: u64, path: &[String]) -> Result<u64> {
        for step in path {
            let (kind, field) = step.split_once('.').ok_or("invalid site step")?;
            value = self.expr(value)?[kind][field]
                .as_u64()
                .ok_or("missing site edge")?;
        }
        Ok(value)
    }
    fn replace(&mut self, value: u64, path: &[String], replacement: u64) -> Result<u64> {
        let Some((step, rest)) = path.split_first() else {
            return Ok(replacement);
        };
        let (kind, field) = step.split_once('.').ok_or("invalid site step")?;
        let mut parent = self.expr(value)?.clone();
        let child = parent[kind][field]
            .as_u64()
            .ok_or("missing ancestor edge")?;
        parent[kind][field] = self.replace(child, rest, replacement)?.into();
        Ok(self.intern(parent))
    }
    fn mutate(mut self, site: &Site, operator: &str) -> Result<Option<Vec<u8>>> {
        let root = self.declaration[self.kind]["value"]
            .as_u64()
            .ok_or("declaration value missing")?;
        let old = self.locate(root, &site.path)?;
        let replacement = match operator {
            "beta" => {
                let variable = self.intern(json!({"bvar":0}));
                let lambda = self.intern(
                    json!({"lam":{"name":0,"type":site.ty,"body":variable,"binderInfo":"default"}}),
                );
                self.intern(json!({"app":{"fn":lambda,"arg":old}}))
            }
            "let" => {
                let variable = self.intern(json!({"bvar":0}));
                self.intern(json!({"letE":{"name":0,"type":site.ty,"value":old,"body":variable,"nondep":false}}))
            }
            variable if variable.starts_with("var-") => {
                let index: u32 = variable[4..].parse()?;
                if index >= site.depth {
                    return Err("replacement variable would be out of scope".into());
                }
                self.intern(json!({"bvar":index}))
            }
            _ => return Err("unsupported local mutation".into()),
        };
        if replacement == old {
            return Ok(None);
        }
        Ok(Some(self.with_replacement(
            root,
            &site.path,
            replacement,
        )?))
    }

    fn with_replacement(mut self, root: u64, path: &[String], replacement: u64) -> Result<Vec<u8>> {
        self.declaration[self.kind]["value"] = self.replace(root, path, replacement)?.into();
        let mut bytes = self.prefix;
        for node in self.added {
            bytes.extend(serde_json::to_vec(&node)?);
            bytes.push(b'\n');
        }
        bytes.extend(serde_json::to_vec(&self.declaration)?);
        bytes.push(b'\n');
        Ok(bytes)
    }
}

fn prepare(baseline: &Path, max_sites: usize) -> Result<(Vec<Input>, Value)> {
    if !(1..=128).contains(&max_sites) {
        return Err("max sites must be 1..128".into());
    }
    let report = study::analyze(baseline)?;
    if report["checks_passed"] != true {
        return Err("baseline calibration must pass before local mutation".into());
    }
    let plan: Value = serde_json::from_slice(&fs::read(baseline.join("plan.json"))?)?;
    let ready: BTreeSet<_> = report["ready_seeds"]
        .as_array()
        .ok_or("missing ready seeds")?
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    let mut candidates = vec![];
    let mut skipped = vec![];
    for row in plan["cases"]
        .as_array()
        .ok_or("missing baseline cases")?
        .iter()
        .filter(|c| c["family"] == "seed")
    {
        let id = row["id"].as_str().ok_or("missing baseline case id")?;
        if !ready.contains(id) {
            continue;
        }
        let bytes = fs::read(baseline.join("cases").join(id).join("input.ndjson"))?;
        match Graph::parse(&bytes).and_then(|graph| graph.sites().map(|sites| (graph, sites))) {
            Ok((graph, mut sites)) if !sites.is_empty() => {
                sites.sort_by_key(|s| {
                    (
                        s.kind != "let_value",
                        std::cmp::Reverse(s.depth),
                        s.path.clone(),
                    )
                });
                candidates.push((row.clone(), bytes, graph, sites.remove(0)));
            }
            Ok(_) => skipped.push(json!({"case":id,"reason":"no_supported_internal_typed_site"})),
            Err(e) => skipped.push(json!({"case":id,"reason":e.to_string()})),
        }
    }
    candidates.sort_by_key(|(row, _, _, site)| {
        (
            site.kind != "let_value",
            std::cmp::Reverse(site.depth),
            row["id"].as_str().unwrap().to_owned(),
        )
    });
    let eligible = candidates.len();
    candidates.truncate(max_sites);
    if candidates.is_empty() {
        return Err("no local typed mutation sites".into());
    }
    let mut cases = vec![];
    let mut attempts = vec![];
    let mut sites = vec![];
    let mut hashes = BTreeSet::new();
    for (row, bytes, graph, site) in candidates {
        let id = row["id"].as_str().unwrap();
        let target = row["target"].as_str().ok_or("missing baseline target")?;
        hashes.insert(sha256(&bytes));
        cases.push(Input {
            id: id.into(),
            family: "seed".into(),
            target: target.into(),
            bytes: bytes.clone(),
            expected: Some("accept".into()),
            origin: row["origin"].clone(),
        });
        sites.push(json!({"parent":id,"target":target,"path":site.path,"expected_type":site.ty,"scope_depth":site.depth,"kind":site.kind}));
        let mut operators = vec!["beta".to_owned(), "let".to_owned()];
        if site.depth > 0 {
            operators.push("var-0".into());
            if site.depth > 1 {
                operators.push(format!("var-{}", site.depth - 1));
            }
        }
        for operator in operators {
            let serial = attempts.len();
            let mut record = json!({"parent":id,"target":target,"operator":operator,"site_path":site.path,"expected_type":site.ty,"scope_depth":site.depth});
            match graph.clone().mutate(&site, &operator)? {
                None => record["disposition"] = "unchanged".into(),
                Some(child) if !hashes.insert(sha256(&child)) => {
                    record["disposition"] = "duplicate".into()
                }
                Some(child) => {
                    let child_id = format!("mutation-{serial:04}");
                    record["disposition"] = "evaluated".into();
                    record["case"] = child_id.clone().into();
                    record["sha256"] = sha256(&child).into();
                    let expected = if matches!(operator.as_str(), "beta" | "let") {
                        Some("accept".into())
                    } else {
                        None
                    };
                    cases.push(Input{id:child_id,family:"mutation".into(),target:target.into(),bytes:child,expected,origin:json!({"kind":"structured_local_core_edit","parent_case":id,"parent_test":target,"parent_sha256":sha256(&bytes),"operator":operator,"site_path":site.path,"expected_type":site.ty,"scope_depth":site.depth,"site_kind":site.kind})});
                }
            }
            attempts.push(record);
        }
    }
    for row in plan["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["family"] != "seed")
    {
        let id = row["id"].as_str().unwrap();
        cases.push(Input {
            id: id.into(),
            family: row["family"].as_str().unwrap().into(),
            target: row["target"].as_str().unwrap().into(),
            bytes: fs::read(baseline.join("cases").join(id).join("input.ndjson"))?,
            expected: row["expected"].as_str().map(str::to_owned),
            origin: row["origin"].clone(),
        });
    }
    let proposal = json!({"schema":"arena-local-mutation-plan-v1","max_sites":max_sites,"baseline_plan_sha256":sha256(&fs::read(baseline.join("plan.json"))?),"baseline_index_sha256":sha256(&fs::read(baseline.join("index.json"))?),"eligible_parents":eligible,"unsupported_parents":skipped,"sites":sites,"attempts":attempts,"cases":cases.iter().map(|c|json!({"id":c.id,"sha256":sha256(&c.bytes),"expected":c.expected})).collect::<Vec<_>>(),"planned_checker_executions_at_two_repeats":cases.len()*6,"model_requests":0});
    Ok((cases, proposal))
}

pub fn write_plan(baseline: &Path, max_sites: usize, output: &Path) -> Result<Value> {
    let (_, proposal) = prepare(baseline, max_sites)?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, &proposal)?;
    file.persist_noclobber(output).map_err(|e| e.error)?;
    Ok(proposal)
}

pub fn run(
    baseline: &Path,
    proposal_path: &Path,
    lean: &Path,
    nanoda: &Path,
    output: &Path,
    options: Options,
) -> Result<Value> {
    let saved: Value = serde_json::from_slice(&fs::read(proposal_path)?)?;
    let (cases, proposal) = prepare(
        baseline,
        saved["max_sites"]
            .as_u64()
            .ok_or("missing site budget")?
            .try_into()?,
    )?;
    if saved != proposal {
        return Err("local mutation proposal differs from regenerated candidates".into());
    }
    study::run(
        lean,
        nanoda,
        output,
        &cases,
        options,
        json!({"study":"arena_local_mutations","proposal":proposal,"proposal_sha256":sha256(&fs::read(proposal_path)?)}),
    )
}

pub(crate) fn verify(output: &Path, plan: &Value) -> Result<()> {
    for case in plan["cases"]
        .as_array()
        .ok_or("missing mutation cases")?
        .iter()
        .filter(|r| r["family"] == "mutation")
    {
        let origin = &case["origin"];
        let parent = origin["parent_case"]
            .as_str()
            .ok_or("missing mutation parent")?;
        if parent.contains('/') || parent.contains("..") {
            return Err("invalid mutation parent".into());
        }
        let bytes = fs::read(output.join("cases").join(parent).join("input.ndjson"))?;
        if origin["parent_sha256"] != sha256(&bytes) {
            return Err("changed mutation parent".into());
        }
        let path: Vec<String> = serde_json::from_value(origin["site_path"].clone())?;
        let site = Site {
            path,
            ty: origin["expected_type"]
                .as_u64()
                .ok_or("missing site type")?,
            depth: origin["scope_depth"]
                .as_u64()
                .ok_or("missing scope depth")?
                .try_into()?,
            kind: "verified",
        };
        let regenerated = Graph::parse(&bytes)?
            .mutate(
                &site,
                origin["operator"].as_str().ok_or("missing operator")?,
            )?
            .ok_or("unchanged recorded mutation")?;
        if case["sha256"] != sha256(&regenerated) {
            return Err("mutation differs from scoped transformation".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn seed() -> Vec<u8> {
        let rows = [
            json!({"meta":{"format":{"version":"3.1.0"}}}),
            json!({"il":1,"succ":0}),
            json!({"ie":0,"sort":1}),
            json!({"ie":1,"bvar":0}),
            json!({"ie":2,"bvar":1}),
            json!({"ie":3,"forallE":{"name":0,"type":1,"body":2,"binderInfo":"default"}}),
            json!({"ie":4,"forallE":{"name":0,"type":0,"body":3,"binderInfo":"default"}}),
            json!({"ie":5,"lam":{"name":0,"type":1,"body":1,"binderInfo":"default"}}),
            json!({"ie":6,"lam":{"name":0,"type":0,"body":5,"binderInfo":"default"}}),
            json!({"def":{"name":0,"type":4,"value":6}}),
        ];
        rows.into_iter()
            .map(|r| format!("{r}\n"))
            .collect::<String>()
            .into_bytes()
    }
    #[test]
    fn internal_wrapper_preserves_prefix_type_and_outer_variable_indices() {
        let bytes = seed();
        let graph = Graph::parse(&bytes).unwrap();
        let site = graph
            .sites()
            .unwrap()
            .into_iter()
            .find(|s| s.depth == 2)
            .unwrap();
        let child = graph.clone().mutate(&site, "beta").unwrap().unwrap();
        assert!(child.starts_with(&graph.prefix));
        let mutated = Graph::parse(&child).unwrap();
        assert_eq!(mutated.declaration["def"]["type"], 4);
        let root = mutated.declaration["def"]["value"].as_u64().unwrap();
        let replacement = mutated.locate(root, &site.path).unwrap();
        let app = mutated.expr(replacement).unwrap();
        let lambda = mutated.expr(app["app"]["fn"].as_u64().unwrap()).unwrap();
        assert_eq!(lambda["lam"]["type"], 2);
        assert_eq!(app["app"]["arg"], 1);
        assert!(graph.clone().mutate(&site, "var-0").unwrap().is_none());
        assert!(graph.mutate(&site, "var-2").is_err());
    }
}
