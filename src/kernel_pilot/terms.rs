use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Result;

pub const TARGETS: &[&str] = &[
    "reflZero",
    "naturalIdentity",
    "universeIdentity",
    "dependentLet",
    "dependentProof",
    "projection",
    "matchNatural",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Case {
    pub id: String,
    pub family: String,
    pub target: String,
    pub expected: String,
    pub ndjson: String,
}

#[derive(Clone)]
struct Export {
    rows: Vec<Value>,
    names: BTreeMap<u64, String>,
}

impl Export {
    fn parse(source: &str) -> Result<Self> {
        let rows: Vec<Value> = source
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;
        let mut names = BTreeMap::from([(0, String::new())]);
        for row in &rows {
            if let Some(idx) = row["in"].as_u64() {
                let (part, tail) = if let Some(part) = row.get("str") {
                    (
                        part,
                        part["str"]
                            .as_str()
                            .ok_or("name segment missing")?
                            .to_owned(),
                    )
                } else if let Some(part) = row.get("num") {
                    (
                        part,
                        part["i"]
                            .as_u64()
                            .ok_or("numeric name segment missing")?
                            .to_string(),
                    )
                } else {
                    return Err("unsupported export name".into());
                };
                let prefix = names
                    .get(&part["pre"].as_u64().ok_or("name prefix missing")?)
                    .ok_or("name prefix missing")?;
                let name = if prefix.is_empty() {
                    tail
                } else {
                    format!("{prefix}.{tail}")
                };
                names.insert(idx, name);
            }
        }
        Ok(Self { rows, names })
    }

    fn target(&self, target: &str) -> Result<usize> {
        self.rows
            .iter()
            .position(|row| {
                ["def", "thm"].iter().any(|key| {
                    row[*key]["name"].as_u64().is_some_and(|id| {
                        self.names
                            .get(&id)
                            .is_some_and(|name| name == &format!("KernelPilot.{target}"))
                    })
                })
            })
            .ok_or_else(|| format!("missing target {target}").into())
    }

    fn kind(&self, index: usize) -> &'static str {
        if self.rows[index].get("thm").is_some() {
            "thm"
        } else {
            "def"
        }
    }

    fn name(&self, name: &str) -> Result<u64> {
        self.names
            .iter()
            .find_map(|(id, n)| (n == name).then_some(*id))
            .ok_or_else(|| format!("missing name {name}").into())
    }

    fn expression(&mut self, mut value: Value) -> u64 {
        // The exporter and Nanoda require one index per distinct expression.
        if let Some(index) = self.rows.iter().find_map(|row| {
            let index = row["ie"].as_u64()?;
            let mut existing = row.clone();
            existing.as_object_mut()?.remove("ie");
            (existing == value).then_some(index)
        }) {
            return index;
        }
        let index = self
            .rows
            .iter()
            .filter_map(|row| row["ie"].as_u64())
            .max()
            .map_or(0, |i| i + 1);
        value["ie"] = index.into();
        self.rows.push(value);
        index
    }

    fn change_value(
        &mut self,
        target: &str,
        build: impl FnOnce(&mut Self, u64, u64) -> Result<u64>,
    ) -> Result<()> {
        let index = self.target(target)?;
        let kind = self.kind(index);
        let mut row = self.rows.remove(index);
        let ty = row[kind]["type"]
            .as_u64()
            .ok_or("missing declaration type")?;
        let value = row[kind]["value"]
            .as_u64()
            .ok_or("missing declaration value")?;
        row[kind]["value"] = build(self, ty, value)?.into();
        self.rows.push(row);
        Ok(())
    }

    fn text(&self) -> Result<String> {
        let mut out = String::new();
        for row in &self.rows {
            out.push_str(&serde_json::to_string(row)?);
            out.push('\n');
        }
        Ok(out)
    }
}

fn case(export: Export, id: &str, family: &str, target: &str, expected: &str) -> Result<Case> {
    Ok(Case {
        id: id.into(),
        family: family.into(),
        target: target.into(),
        expected: expected.into(),
        ndjson: export.text()?,
    })
}

pub fn generate(seed: &str, depth: u32) -> Result<Vec<Case>> {
    if !(1..=64).contains(&depth) {
        return Err("kernel depth must be 1..64".into());
    }
    let base = Export::parse(seed)?;
    if base.rows.iter().any(|row| row.get("axiom").is_some()) {
        return Err("pilot seed must have no exported axioms".into());
    }
    let mut cases = vec![case(base.clone(), "seed", "seed", "all", "accept")?];
    let mut renamed = base.clone();
    for row in &mut renamed.rows {
        if row.get("in").is_some() && row["str"]["str"] == "n" {
            row["str"]["str"] = "renamed_n".into();
        }
    }
    cases.push(case(renamed, "alpha-n", "alpha", "all", "accept")?);
    let mut reordered = base.clone();
    let mut declarations = vec![];
    for target in TARGETS {
        let index = reordered.target(target)?;
        declarations.push(reordered.rows.remove(index));
    }
    declarations.reverse();
    reordered.rows.extend(declarations);
    cases.push(case(
        reordered,
        "reverse-independent",
        "declaration_order",
        "all",
        "accept",
    )?);
    for target in TARGETS {
        for form in ["beta", "let", "mixed"] {
            for d in [1, depth] {
                if d == 1
                    && depth == 1
                    && cases.iter().any(|c| c.id == format!("{target}-{form}-1"))
                {
                    continue;
                }
                let mut export = base.clone();
                export.change_value(target, |export, ty, mut value| {
                    let name = export.name("KernelPilot")?;
                    let variable = export.expression(json!({"bvar":0}));
                    for i in 0..d {
                        if form == "let" || (form == "mixed" && i % 2 == 1) {
                            value = export.expression(json!({"letE":{"name":name,"type":ty,"value":value,"body":variable,"nondep":false}}));
                        } else {
                            let lam = export.expression(json!({"lam":{"name":name,"type":ty,"body":variable,"binderInfo":"default"}}));
                            value = export.expression(json!({"app":{"fn":lam,"arg":value}}));
                        }
                    }
                    Ok(value)
                })?;
                cases.push(case(
                    export,
                    &format!("{target}-{form}-{d}"),
                    form,
                    target,
                    "accept",
                )?);
            }
        }
        for form in ["loose_bvar", "non_function_application", "wrong_type"] {
            let mut export = base.clone();
            export.change_value(target, |export, _, _| {
                let zero_name = export.name("Nat.zero")?;
                let zero = export.expression(json!({"const":{"name":zero_name,"us":[]}}));
                Ok(match form {
                    "loose_bvar" => export.expression(json!({"bvar":0})),
                    "non_function_application" => {
                        export.expression(json!({"app":{"fn":zero,"arg":zero}}))
                    }
                    _ => zero,
                })
            })?;
            cases.push(case(
                export,
                &format!("{target}-{form}"),
                form,
                target,
                "reject",
            )?);
        }
    }
    let mut false_claim = base.clone();
    let false_name = false_claim.name("KernelPilot.unequalClaim")?;
    let false_type = false_claim.expression(json!({"const":{"name":false_name,"us":[]}}));
    let index = false_claim.target("reflZero")?;
    false_claim.rows[index]["thm"]["type"] = false_type.into();
    // Move the changed declaration behind the newly introduced expression.
    let declaration = false_claim.rows.remove(index);
    false_claim.rows.push(declaration);
    cases.push(case(
        false_claim,
        "false-statement",
        "false_statement",
        "reflZero",
        "reject",
    )?);
    cases.push(Case {
        id: "malformed-json".into(),
        family: "parser_control".into(),
        target: "none".into(),
        expected: "parse_failure".into(),
        ndjson: "{\n".into(),
    });
    Ok(cases)
}

pub fn calibrated(seed: &str, depth: u32) -> Result<Vec<Case>> {
    let mut cases = generate(seed, depth)?;
    // The official reader discards the metadata line. Put malformed JSON in
    // an actual body record so all three parsers reach the intended failure.
    let header = seed.lines().next().ok_or("missing export metadata")?;
    if serde_json::from_str::<Value>(header)?["meta"].is_null() {
        return Err("missing export metadata".into());
    }
    cases.last_mut().ok_or("missing parser control")?.ndjson = format!("{header}\n{{\n");
    Ok(cases)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_numeric_name_components_can_prefix_string_components() {
        let export = Export::parse(concat!(
            "{\"in\":1,\"str\":{\"pre\":0,\"str\":\"_hyg\"}}\n",
            "{\"in\":2,\"num\":{\"pre\":1,\"i\":0}}\n",
            "{\"in\":3,\"str\":{\"pre\":2,\"str\":\"n\"}}\n"
        ))
        .unwrap();
        assert_eq!(export.name("_hyg.0.n").unwrap(), 3);
        assert!(Export::parse("{\"in\":1,\"num\":{\"pre\":2,\"i\":0}}\n").is_err());
    }

    #[test]
    fn interned_nodes_are_reused_and_back_references_precede_uses() {
        let mut export =
            Export::parse("{\"in\":1,\"str\":{\"pre\":0,\"str\":\"x\"}}\n{\"ie\":0,\"bvar\":0}\n")
                .unwrap();
        assert_eq!(export.expression(json!({"bvar":0})), 0);
        assert_eq!(export.expression(json!({"sort":0})), 1);
        let text = export.text().unwrap();
        assert!(text.find("\"bvar\"").unwrap() < text.find("\"sort\"").unwrap());
        assert_eq!(text.lines().count(), 3);
    }
}
