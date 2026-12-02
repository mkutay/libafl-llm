use libafl_llm::arena::corpus;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn bundled() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("experiments/arena/corpus")
}

fn file_info(bytes: &[u8]) -> Value {
    let hash: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    json!({"bytes":bytes.len(),"sha256":hash})
}

// A small corpus assembled from the bundled upstream metadata and exact exports.
fn fixture(root: &Path) -> PathBuf {
    let original = bundled();
    let catalog: Value =
        serde_json::from_slice(&fs::read(original.join("corpus.json")).unwrap()).unwrap();
    let seeds: Value =
        serde_json::from_slice(&fs::read(original.join("seeds.json")).unwrap()).unwrap();
    let mut chosen = Vec::new();
    let records = catalog["tests"].as_array().unwrap();
    for row in records
        .iter()
        .filter(|r| {
            r["seed_candidate"] == true
                && r["availability"] == "published_bundle"
                && r["name"].as_str().unwrap().starts_with("tutorial/")
        })
        .take(2)
    {
        chosen.push(row.clone());
    }
    chosen.push(
        records
            .iter()
            .find(|r| r["name"] == "tutorial/002_badDef")
            .unwrap()
            .clone(),
    );
    chosen.push(
        records
            .iter()
            .find(|r| r["availability"] == "omitted_large")
            .unwrap()
            .clone(),
    );
    chosen.push(
        records
            .iter()
            .find(|r| r["availability"] == "not_distributed")
            .unwrap()
            .clone(),
    );
    chosen.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let output = root.join("corpus");
    fs::create_dir_all(output.join("source")).unwrap();
    fs::create_dir_all(output.join("inputs")).unwrap();
    let source = fs::read(original.join("source/README.md")).unwrap();
    fs::write(output.join("source/README.md"), &source).unwrap();
    for row in &chosen {
        if let Some(path) = row["input"].as_str() {
            let target = output.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::copy(original.join(path), target).unwrap();
        }
    }
    let results = serde_json::to_vec(&json!({"meta":catalog["upstream_meta"],"tests":chosen.iter().map(|r|r["upstream"].clone()).collect::<Vec<_>>() })).unwrap();
    fs::write(output.join("results.json"), &results).unwrap();
    let mut small_catalog = catalog;
    small_catalog["tests"] = chosen.clone().into();
    small_catalog["artifacts"]["results.json"] = file_info(&results);
    small_catalog["source_files"] = json!({"README.md":file_info(&source)});
    fs::write(
        output.join("corpus.json"),
        serde_json::to_vec_pretty(&small_catalog).unwrap(),
    )
    .unwrap();
    let mut small_seeds = seeds;
    small_seeds["seeds"] = small_seeds["seeds"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|seed| chosen.iter().any(|row| row["name"] == seed["name"]))
        .cloned()
        .collect::<Vec<_>>()
        .into();
    fs::write(
        output.join("seeds.json"),
        serde_json::to_vec_pretty(&small_seeds).unwrap(),
    )
    .unwrap();
    output
}

#[test]
fn shipped_unpacked_corpus_verifies_without_archives() {
    let report = corpus::verify(&bundled()).unwrap();
    assert_eq!(report["catalog_tests"], 278);
    assert_eq!(report["available_tests"], 242);
    assert_eq!(report["seed_candidates"], 122);
}

#[test]
fn changed_extra_or_missing_source_and_input_files_fail_verification() {
    let temp = tempfile::tempdir().unwrap();
    let dir = fixture(temp.path());
    corpus::verify(&dir).unwrap();
    let source = dir.join("source/README.md");
    let before = fs::read(&source).unwrap();
    fs::write(&source, "modified").unwrap();
    assert!(corpus::verify(&dir).is_err());
    fs::write(&source, before).unwrap();
    fs::write(dir.join("inputs/extra.ndjson"), "extra").unwrap();
    assert!(corpus::verify(&dir).is_err());
    fs::remove_file(dir.join("inputs/extra.ndjson")).unwrap();
    let catalog: Value =
        serde_json::from_slice(&fs::read(dir.join("corpus.json")).unwrap()).unwrap();
    let input = catalog["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|r| r["input"].as_str())
        .unwrap();
    fs::remove_file(dir.join(input)).unwrap();
    assert!(corpus::verify(&dir).is_err());
}

#[test]
fn original_labels_and_seed_policy_are_bound_to_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let dir = fixture(temp.path());
    let path = dir.join("corpus.json");
    let bytes = fs::read(&path).unwrap();
    let mut catalog: Value = serde_json::from_slice(&bytes).unwrap();
    catalog["tests"][0]["expected_original"] =
        if catalog["tests"][0]["expected_original"] == "accept" {
            "reject"
        } else {
            "accept"
        }
        .into();
    assert_ne!(
        catalog["tests"][0]["expected_original"],
        catalog["tests"][0]["upstream"]["outcome"]
    );
    fs::write(&path, serde_json::to_vec(&catalog).unwrap()).unwrap();
    assert!(corpus::verify(&dir).is_err());
    fs::write(&path, bytes).unwrap();
    let original = fs::read(&path).unwrap();
    let mut catalog: Value = serde_json::from_slice(&original).unwrap();
    catalog["tests"][0]
        .as_object_mut()
        .unwrap()
        .remove("mutant_expected");
    fs::write(&path, serde_json::to_vec(&catalog).unwrap()).unwrap();
    assert!(corpus::verify(&dir).is_err());
    fs::write(&path, original).unwrap();
    let path = dir.join("seeds.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["policy"]["exported_axioms"] = "allowed".into();
    fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(corpus::verify(&dir).is_err());
}

#[test]
fn seed_selection_is_frozen_and_cannot_overwrite_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let dir = fixture(temp.path());
    let selection = temp.path().join("selection.json");
    let report = corpus::select_seeds(&dir, Some("tutorial"), &selection).unwrap();
    assert_eq!(report["selected_seeds"], 2);
    assert!(corpus::verify_selection(&dir, &selection).is_ok());
    let mut data: Value = serde_json::from_slice(&fs::read(&selection).unwrap()).unwrap();
    data["seeds"].as_array_mut().unwrap().pop();
    fs::write(&selection, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(corpus::verify_selection(&dir, &selection).is_err());
    assert!(corpus::select_seeds(&dir, None, &selection).is_err());
    assert!(corpus::select_seeds(&dir, None, &dir.join("inputs/selection.json")).is_err());
}
