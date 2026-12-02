//! Data-driven integrity replay for archived, fixed local-expression studies.
use super::Graph;
use crate::{Result, artifacts::sha256};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

const REGISTRY: &[u8] = include_bytes!("../../../experiments/arena/archived-studies-v1.json");

#[derive(Deserialize)]
struct Registry {
    schema: String,
    studies: Vec<Archive>,
}
#[derive(Deserialize)]
struct Archive {
    study: String,
    plan_sha256: String,
    fixture_path: Vec<String>,
}

fn archive(plan: &Value) -> Result<Option<Archive>> {
    let registry: Registry = serde_json::from_slice(REGISTRY)?;
    if registry.schema != "arena-archived-studies-v1" {
        return Err("unsupported archive registry".into());
    }
    Ok(registry
        .studies
        .into_iter()
        .find(|s| plan["provenance"]["study"] == s.study))
}

fn fixture<'a>(plan: &'a Value, spec: &Archive) -> Result<&'a Value> {
    let mut value = &plan["provenance"];
    for key in &spec.fixture_path {
        value = value.get(key).ok_or("missing archived fixture")?;
    }
    Ok(value)
}

fn rows(plan: &Value) -> Result<&Vec<Value>> {
    plan["cases"]
        .as_array()
        .ok_or_else(|| "missing archived cases".into())
}

fn case<'a>(plan: &'a Value, id: &str) -> Result<&'a Value> {
    rows(plan)?
        .iter()
        .find(|c| c["id"] == id)
        .ok_or_else(|| format!("missing archived case {id}").into())
}

fn input(output: &Path, row: &Value) -> Result<Vec<u8>> {
    let id = row["id"].as_str().ok_or("missing archived case id")?;
    let bytes = fs::read(output.join("cases").join(id).join("input.ndjson"))?;
    if row["sha256"] != sha256(&bytes) {
        return Err("changed archived input".into());
    }
    Ok(bytes)
}

fn parent<'a>(fixture: &'a Value, id: &str) -> Result<&'a Value> {
    fixture["parents"]
        .as_array()
        .ok_or("missing fixture parents")?
        .iter()
        .find(|p| {
            p["id"]
                .as_str()
                .is_some_and(|name| id == format!("{name}-parent"))
        })
        .ok_or_else(|| format!("missing fixture parent {id}").into())
}
fn site<'a>(parent: &'a Value, id: &str) -> Result<&'a Value> {
    parent["sites"]
        .as_array()
        .ok_or("missing fixture sites")?
        .iter()
        .find(|s| s["id"] == id)
        .ok_or_else(|| format!("missing fixture site {id}").into())
}
fn locals<'a>(parent: &'a Value, site: &'a Value) -> Result<&'a Vec<Value>> {
    site.get("locals")
        .unwrap_or(&parent["locals"])
        .as_array()
        .ok_or_else(|| "missing site locals".into())
}
fn atoms<'a>(parent: &'a Value, site: &'a Value) -> Result<&'a serde_json::Map<String, Value>> {
    site.get("atoms")
        .unwrap_or(&parent["atoms"])
        .as_object()
        .ok_or_else(|| "missing site atoms".into())
}
fn path(site: &Value) -> Result<Vec<String>> {
    Ok(serde_json::from_value(site["path"].clone())?)
}
fn number(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| "missing expression index".into())
}

/// Verify scope and backward expression references, including under binders.
fn check_term(graph: &Graph, id: u64, depth: usize) -> Result<()> {
    let row = graph.expr(id)?;
    if row.get("const").is_some() || row.get("sort").is_some() {
        return Ok(());
    }
    if let Some(index) = row.get("bvar").and_then(Value::as_u64) {
        return if index < depth as u64 {
            Ok(())
        } else {
            Err("out-of-scope archived variable".into())
        };
    }
    let (node, edges): (&Value, &[(&str, usize)]) = if let Some(app) = row.get("app") {
        (app, &[("fn", 0), ("arg", 0)])
    } else if let Some(lam) = row.get("lam") {
        (lam, &[("type", 0), ("body", 1)])
    } else if let Some(forall) = row.get("forallE") {
        (forall, &[("type", 0), ("body", 1)])
    } else {
        return Err(format!("unsupported archived expression {id}").into());
    };
    for (edge, extra) in edges {
        let child = node[*edge]
            .as_u64()
            .filter(|child| *child < id)
            .ok_or("missing or forward archived expression reference")?;
        check_term(graph, child, depth + extra)?;
    }
    Ok(())
}

fn check_site(parent: &Value, site: &Value, graph: &Graph, original: &[u8]) -> Result<()> {
    let path = path(site)?;
    let (last, ancestors) = path.split_last().ok_or("empty archived site path")?;
    let root = number(&parent["value"])?;
    let mut id = root;
    let mut binders = Vec::new();
    for edge in ancestors {
        if edge == "lam.body" {
            binders.push(id);
        }
        let next = graph.locate(id, std::slice::from_ref(edge))?;
        if next >= id {
            return Err("forward reference on archived site path".into());
        }
        id = next;
    }
    let locals = locals(parent, site)?;
    let atoms = atoms(parent, site)?;
    if binders.len() != locals.len() {
        return Err("changed archived telescope depth".into());
    }
    for (index, (binder, local)) in binders.iter().zip(locals).enumerate() {
        let lam = &graph.expr(*binder)?["lam"];
        let ty = number(&local["binder_type"])?;
        let atom = atoms
            .get(local["name"].as_str().ok_or("missing local name")?)
            .and_then(Value::as_u64)
            .ok_or("missing local atom")?;
        if lam["type"] != ty
            || ty >= *binder
            || local.get("binder").is_some_and(|value| value != binder)
            || local
                .get("binder_name")
                .is_some_and(|value| *value != lam["name"])
            || graph.expr(atom)?["bvar"] != (locals.len() - index - 1) as u64
        {
            return Err("changed archived binder identity".into());
        }
        check_term(graph, ty, index)?;
    }
    let app = &graph.expr(id)?["app"];
    let head_id = app["fn"]
        .as_u64()
        .filter(|head| *head < id)
        .ok_or("invalid reflexivity head")?;
    let head = &graph.expr(head_id)?["app"];
    let witness = number(&site["witness"])?;
    let carrier = number(&site["carrier"])?;
    let refl = number(&parent["refl"])?;
    if last != "app.arg"
        || app["arg"] != witness
        || witness >= id
        || head["arg"] != carrier
        || head["fn"] != refl
        || carrier >= head_id
        || refl >= head_id
    {
        return Err("changed archived expression occurrence".into());
    }
    check_term(graph, carrier, locals.len())?;
    check_term(graph, witness, locals.len())?;
    for value in atoms.values() {
        check_term(graph, number(value)?, locals.len())?;
    }
    if graph.clone().with_replacement(root, &path, witness)? != original {
        return Err("archived identity replacement changed the parent".into());
    }
    Ok(())
}

fn lower(term: &Value, atoms: &serde_json::Map<String, Value>, graph: &mut Graph) -> Result<u64> {
    if let Some(name) = term.as_str() {
        return number(atoms.get(name).ok_or("unknown archived atom")?);
    }
    let (head, args) = term
        .as_array()
        .and_then(|parts| parts.split_first())
        .ok_or("invalid archived term")?;
    let mut id = lower(head, atoms, graph)?;
    for arg in args {
        let child = lower(arg, atoms, graph)?;
        id = graph.intern(json!({"app":{"fn":id,"arg":child}}));
    }
    Ok(id)
}

fn expanded_size(graph: &Graph, id: u64) -> Result<usize> {
    let row = graph.expr(id)?;
    let children = if let Some(app) = row.get("app") {
        [&app["fn"], &app["arg"]]
    } else if let Some(lam) = row.get("lam") {
        [&lam["type"], &lam["body"]]
    } else if ["const", "bvar", "sort"]
        .iter()
        .any(|tag| row.get(*tag).is_some())
    {
        return Ok(1);
    } else {
        return Err("unsupported archived expression size".into());
    };
    let mut size = 1;
    for child in children {
        let child = child
            .as_u64()
            .filter(|c| *c < id)
            .ok_or("invalid archived term reference")?;
        size += expanded_size(graph, child)?;
    }
    Ok(size)
}

fn regenerate(
    graph: &Graph,
    parent: &Value,
    site: &Value,
    term: &Value,
) -> Result<(Vec<u8>, usize)> {
    let mut graph = graph.clone();
    let id = lower(term, atoms(parent, site)?, &mut graph)?;
    check_term(&graph, id, locals(parent, site)?.len())?;
    let size = expanded_size(&graph, id)?;
    Ok((
        graph.with_replacement(number(&parent["value"])?, &path(site)?, id)?,
        size,
    ))
}

/// Reconstruct every saved edit and every bounded opportunity from the frozen plan.
pub(crate) fn verify(output: &Path, plan: &Value, plan_bytes: &[u8]) -> Result<()> {
    let spec = archive(plan)?.ok_or("unknown archived study")?;
    if sha256(plan_bytes) != spec.plan_sha256 {
        return Err("changed archived study plan".into());
    }
    let fixture = fixture(plan, &spec)?;
    let mut graphs = BTreeMap::new();
    for parent in fixture["parents"]
        .as_array()
        .ok_or("missing archived parents")?
    {
        let id = format!(
            "{}-parent",
            parent["id"].as_str().ok_or("missing parent id")?
        );
        let row = case(plan, &id)?;
        let bytes = input(output, row)?;
        let graph = Graph::parse(&bytes)?;
        if row["family"] != "seed"
            || row["target"] != parent["target"]
            || row["expected"] != "accept"
            || sha256(&bytes) != parent["sha256"]
            || graph.kind != "thm"
            || graph.declaration["thm"]["type"] != parent["theorem_type"]
            || graph.declaration["thm"]["value"] != parent["value"]
        {
            return Err("changed archived parent".into());
        }
        for site in parent["sites"].as_array().ok_or("missing archived sites")? {
            check_site(parent, site, &graph, &bytes)?;
        }
        graphs.insert(id, (graph, bytes));
    }
    for row in rows(plan)? {
        let origin = &row["origin"];
        let kind = origin["kind"].as_str().unwrap_or("");
        if ![
            "omit_final_theorem",
            "reflexivity_witness",
            "bounded_witness_application",
        ]
        .contains(&kind)
        {
            continue;
        }
        let parent_id = origin["parent_case"]
            .as_str()
            .ok_or("missing archived parent case")?;
        let descriptor = parent(fixture, parent_id)?;
        let (graph, _) = graphs
            .get(parent_id)
            .ok_or("missing archived parent graph")?;
        if origin["parent_sha256"] != descriptor["sha256"] || row["target"] != descriptor["target"]
        {
            return Err("changed archived parent provenance".into());
        }
        let expected = if kind == "omit_final_theorem" {
            graph.prefix.clone()
        } else {
            let location = site(
                descriptor,
                origin["site"].as_str().ok_or("missing archived site")?,
            )?;
            if origin["path"] != location["path"] {
                return Err("changed archived site path".into());
            }
            let term = origin
                .get("term")
                .or_else(|| origin.get("arguments"))
                .ok_or("missing archived term")?;
            regenerate(graph, descriptor, location, term)?.0
        };
        if expected != input(output, row)? {
            return Err("archived edit differs from its reconstructed bytes".into());
        }
    }
    if let Some(attempts) = plan["provenance"].get("attempts") {
        let mut seen = BTreeMap::new();
        for id in plan["coverage_baseline"]
            .as_array()
            .ok_or("missing archived baseline")?
        {
            let id = id.as_str().ok_or("invalid baseline id")?;
            let row = case(plan, id)?;
            seen.insert(sha256(&input(output, row)?), id.to_owned());
        }
        for attempt in attempts.as_array().ok_or("invalid archived attempts")? {
            let parent_id = attempt["parent_case"]
                .as_str()
                .ok_or("missing attempt parent")?;
            let descriptor = parent(fixture, parent_id)?;
            let location = site(
                descriptor,
                attempt["site"].as_str().ok_or("missing attempt site")?,
            )?;
            let (graph, parent_bytes) = graphs.get(parent_id).ok_or("missing attempt graph")?;
            let limit = expanded_size(graph, number(&location["witness"])?)?
                + usize::try_from(number(&plan["provenance"]["extra_nodes"])?)?;
            let (bytes, size) = regenerate(graph, descriptor, location, &attempt["term"])?;
            let hash = sha256(&bytes);
            if attempt["sha256"] != hash
                || attempt["expanded_nodes"] != size as u64
                || attempt["limit"] != limit as u64
                || !attempt["expected"].is_null()
            {
                return Err("changed archived attempt".into());
            }
            if size > limit {
                if attempt["disposition"] != "out_of_bound" {
                    return Err("changed attempt disposition".into());
                }
            } else if &bytes == parent_bytes {
                if attempt["disposition"] != "unchanged" {
                    return Err("changed attempt disposition".into());
                }
            } else if let Some(previous) = seen.get(&hash) {
                if attempt["disposition"] != "duplicate" || attempt["same_as"] != *previous {
                    return Err("changed duplicate attempt".into());
                }
            } else {
                let id = attempt["case"]
                    .as_str()
                    .ok_or("missing evaluated attempt case")?;
                if attempt["disposition"] != "evaluated" || input(output, case(plan, id)?)? != bytes
                {
                    return Err("changed evaluated attempt".into());
                }
                seen.insert(hash, id.to_owned());
            }
        }
    }
    Ok(())
}

/// Preserve pair comparisons in historical coverage reports.
pub(crate) fn pairs(
    plan: &Value,
    checker_report: &Value,
    repeats: u64,
    reached: impl Fn(&str, u64) -> Result<BTreeSet<usize>>,
) -> Result<Option<Value>> {
    if archive(plan)?.is_none() {
        return Ok(None);
    }
    let mut pairs: Vec<(String, String, String, String)> = Vec::new();
    for row in rows(plan)?
        .iter()
        .filter(|row| row["family"] == "witness_control" && row["expected"] == "accept")
    {
        let origin = &row["origin"];
        let site = origin["site"].as_str().ok_or("missing pair site")?;
        let parent = origin["parent_case"]
            .as_str()
            .ok_or("missing pair parent")?;
        let dependency = rows(plan)?
            .iter()
            .find(|r| r["family"] == "dependency_control" && r["origin"]["parent_case"] == parent)
            .and_then(|r| r["id"].as_str())
            .ok_or("missing pair dependencies")?;
        let index = pairs.iter().position(|p| p.0 == site).unwrap_or_else(|| {
            pairs.push((site.into(), String::new(), String::new(), dependency.into()));
            pairs.len() - 1
        });
        let target = match origin["form"].as_str() {
            Some("direct") => &mut pairs[index].1,
            Some("computed") => &mut pairs[index].2,
            _ => return Err("unknown archived pair form".into()),
        };
        if !target.is_empty() {
            return Err("duplicate archived pair form".into());
        }
        *target = row["id"].as_str().ok_or("missing pair case")?.into();
    }
    let verdicts = checker_report["comparisons"]
        .as_array()
        .ok_or("missing checker verdicts")?;
    let mut accepted = BTreeSet::new();
    for verdict in verdicts {
        if ["official", "nanoda", "con-leche"]
            .iter()
            .all(|c| verdict["observed"][c] == "accepted")
        {
            accepted.insert((
                verdict["case"].as_str().ok_or("missing verdict case")?,
                verdict["repeat"].as_u64().ok_or("missing verdict repeat")?,
            ));
        }
    }
    let mut result = Vec::new();
    for (site, direct, computed, dependencies) in pairs {
        if direct.is_empty() || computed.is_empty() {
            return Err("incomplete archived pair".into());
        }
        for repeat in 1..=repeats {
            let eligible = [&direct, &computed, &dependencies]
                .iter()
                .all(|id| accepted.contains(&(id.as_str(), repeat)));
            let mut row = json!({"site":site,"repeat":repeat,"direct":direct,"computed":computed,
                "dependencies":dependencies,"eligible":eligible,"computed_only":null,"direct_only":null});
            if eligible {
                let background = reached(&dependencies, repeat)?;
                let d = reached(&direct, repeat)?;
                let c = reached(&computed, repeat)?;
                row["computed_only"] = json!(
                    c.difference(&d)
                        .filter(|id| !background.contains(*id))
                        .collect::<Vec<_>>()
                );
                row["direct_only"] = json!(
                    d.difference(&c)
                        .filter(|id| !background.contains(*id))
                        .collect::<Vec<_>>()
                );
            }
            result.push(row);
        }
    }
    Ok(Some(json!(result)))
}

pub(crate) fn recognized(plan: &Value) -> Result<bool> {
    Ok(archive(plan)?.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_expression_checks_reject_forward_references_and_unbound_variables() {
        let data = b"{\"ie\":0,\"bvar\":0}\n{\"ie\":1,\"app\":{\"fn\":2,\"arg\":0}}\n{\"ie\":2,\"const\":{\"name\":1,\"us\":[]}}\n{\"thm\":{\"value\":1,\"type\":2}}\n";
        let graph = Graph::parse(data).unwrap();
        assert!(check_term(&graph, 0, 1).is_ok());
        assert!(check_term(&graph, 0, 0).is_err());
        assert!(check_term(&graph, 1, 1).is_err());
    }

    #[test]
    fn archived_pair_comparison_subtracts_dependencies_and_keeps_missing_evidence_null() {
        let plan = json!({"provenance":{"study":"arena_witness_controls_v1"},"cases":[
            {"id":"background","family":"dependency_control","origin":{"parent_case":"parent"}},
            {"id":"direct","family":"witness_control","expected":"accept",
             "origin":{"site":"site","parent_case":"parent","form":"direct"}},
            {"id":"computed","family":"witness_control","expected":"accept",
             "origin":{"site":"site","parent_case":"parent","form":"computed"}}
        ]});
        let verdicts: Vec<_> = ["background", "direct", "computed"].iter().map(|id|
            json!({"case":id,"repeat":1,"observed":{"official":"accepted","nanoda":"accepted","con-leche":"accepted"}})
        ).collect();
        let result = pairs(&plan, &json!({"comparisons":verdicts}), 2, |id, _| {
            Ok(match id {
                "background" => BTreeSet::from([3, 4]),
                "direct" => BTreeSet::from([1, 2, 3]),
                "computed" => BTreeSet::from([2, 4, 5]),
                _ => panic!("ineligible pair was measured"),
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(result[0]["computed_only"], json!([5]));
        assert_eq!(result[0]["direct_only"], json!([1]));
        assert_eq!(result[1]["eligible"], false);
        assert!(result[1]["computed_only"].is_null());
    }
}
