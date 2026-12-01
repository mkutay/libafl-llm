use crate::{
    Result,
    artifacts::sha256,
    kernel_study::{self, Input, Options},
};
use serde_json::{Value, json};
use std::{fs, path::Path};

pub fn calibrate(
    corpus: &Path,
    selection: &Path,
    lean: &Path,
    nanoda: &Path,
    output: &Path,
    options: Options,
) -> Result<Value> {
    let selected = super::verify_selection(corpus, selection)?;
    let catalog: Value = serde_json::from_slice(&fs::read(corpus.join("corpus.json"))?)?;
    let mut cases = vec![];
    for (index, seed) in selected["seeds"]
        .as_array()
        .ok_or("missing selected seeds")?
        .iter()
        .enumerate()
    {
        let name = seed["name"].as_str().ok_or("missing seed name")?;
        let bytes = fs::read(corpus.join(seed["input"].as_str().ok_or("missing seed path")?))?;
        if seed["sha256"] != sha256(&bytes) {
            return Err("changed selected seed bytes".into());
        }
        cases.push(Input{id:if index==0 {"seed".into()} else {format!("seed-{index:04}")},family:"seed".into(),target:name.into(),bytes,expected:Some("accept".into()),origin:json!({"kind":"arena_original","parent_test":name,"parent_sha256":seed["sha256"],"export_metadata":seed["export_metadata"]})});
    }
    for (index, name) in [
        "tutorial/002_badDef",
        "tutorial/009_forallSortBad",
        "tutorial/010_nonTypeType",
        "tutorial/012_nonPropThm",
        "tutorial/014_selfProof",
        "tutorial/019_tut06_bad01",
    ]
    .iter()
    .enumerate()
    {
        let row = catalog["tests"]
            .as_array()
            .ok_or("missing Arena catalog")?
            .iter()
            .find(|r| r["name"] == *name)
            .ok_or("Arena calibration control missing")?;
        if row["expected_original"] != "reject"
            || !row["export"]["axioms"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            return Err("Arena negative control has incompatible assumptions".into());
        }
        let bytes = fs::read(
            corpus.join(
                row["input"]
                    .as_str()
                    .ok_or("negative control unavailable")?,
            ),
        )?;
        cases.push(Input{id:format!("negative-{index:02}"),family:"negative_control".into(),target:(*name).into(),bytes,expected:Some("reject".into()),origin:json!({"kind":"arena_original","parent_test":name,"parent_sha256":row["upstream"]["sha256"]})});
    }
    let first = std::str::from_utf8(&cases[0].bytes)?
        .lines()
        .next()
        .ok_or("missing seed metadata")?;
    cases.push(Input {
        id: "parser-control".into(),
        family: "parser_control".into(),
        target: "malformed_body".into(),
        bytes: format!("{first}\n{{\n").into_bytes(),
        expected: Some("parse_failure".into()),
        origin: json!({"kind":"constructed_parser_control"}),
    });
    kernel_study::run(
        lean,
        nanoda,
        output,
        &cases,
        options,
        json!({"study":"arena_calibration","arena_revision":selected["arena_revision"],"corpus_manifest_sha256":sha256(&fs::read(corpus.join("corpus.json"))?),"selection_sha256":sha256(&fs::read(selection)?),"selection":selected}),
    )
}
