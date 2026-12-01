use flate2::{Compression, write::GzEncoder};
use libafl_llm::arena::corpus;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const REV: &str = "1111111111111111111111111111111111111111";

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn archive(path: &Path, entries: &[(&str, &[u8])]) {
    let gzip = GzEncoder::new(fs::File::create(path).unwrap(), Compression::fast());
    let mut tar = tar::Builder::new(gzip);
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, *bytes).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
}

fn export(extra: &str) -> String {
    format!(
        "{{\"meta\":{{\"format\":{{\"version\":\"3.1.0\"}},\"lean\":{{\"version\":\"4.35.0\",\"githash\":\"fixture\"}}}}}}\n{extra}"
    )
}

fn fixture(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let good = export("{\"in\":1,\"str\":{\"pre\":0,\"str\":\"p\"}}\n");
    let bad = export("{\"ie\":0,\"bvar\":999}\n");
    let either = export("{\"ie\":0,\"sort\":0}\n");
    let axiom = export(
        "{\"in\":1,\"str\":{\"pre\":0,\"str\":\"testAxiom\"}}\n{\"axiom\":{\"name\":1,\"type\":0}}\n",
    );
    let cases = [
        ("tutorial/good", "accept", good.as_bytes()),
        ("bugs/bad", "reject", bad.as_bytes()),
        ("corner/either", "either", either.as_bytes()),
        ("tutorial/axiom", "accept", axiom.as_bytes()),
        ("large", "accept", b"missing".as_slice()),
    ];
    let results = root.join("results.json");
    fs::write(&results,serde_json::to_vec(&json!({"meta":{"git_revision":REV,"timestamp":"fixture"},"tests":cases.iter().map(|(name,outcome,bytes)|json!({"name":name,"outcome":outcome,"size":if *name=="large" {20_000_000} else {bytes.len()},"sha256":hash(bytes),"description":"synthetic transport fixture, not Lean semantic validation","yaml_file":format!("tests/{name}.yaml")})).collect::<Vec<_>>(),"results":[],"checkers":[]})).unwrap()).unwrap();
    let tests = root.join("tests.tar.gz");
    archive(
        &tests,
        &[
            ("good/tutorial/good.ndjson", good.as_bytes()),
            ("bad/bugs/bad.ndjson", bad.as_bytes()),
            ("good/tutorial/axiom.ndjson", axiom.as_bytes()),
        ],
    );
    let source = root.join("source.tar.gz");
    archive(
        &source,
        &[
            (
                &format!("lean-kernel-arena-{REV}/README.md"),
                b"fixture source\n",
            ),
            (
                &format!("lean-kernel-arena-{REV}/tests/corner.ndjson"),
                either.as_bytes(),
            ),
        ],
    );
    (results, tests, source)
}

#[test]
fn imports_published_and_exact_source_exports_without_inheriting_mutant_oracles() {
    let temp = tempfile::tempdir().unwrap();
    let (results, tests, source) = fixture(temp.path());
    let output = temp.path().join("corpus");
    let report = corpus::import(&results, &tests, &source, &output).unwrap();
    assert_eq!(report["catalog_tests"], 5);
    assert_eq!(report["available_tests"], 4);
    assert_eq!(report["seed_candidates"], 1);
    let corpus: Value =
        serde_json::from_slice(&fs::read(output.join("corpus.json")).unwrap()).unwrap();
    let either = corpus["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "corner/either")
        .unwrap();
    assert_eq!(either["availability"], "source_snapshot");
    assert_eq!(either["role"], "exploratory");
    assert!(either["mutant_expected"].is_null());
    let seeds: Value =
        serde_json::from_slice(&fs::read(output.join("seeds.json")).unwrap()).unwrap();
    assert_eq!(seeds["seeds"][0]["name"], "tutorial/good");
    assert_eq!(seeds["seeds"][0]["local_calibration"], "pending");
    let before = fs::read(output.join("report.json")).unwrap();
    corpus::verify(&output).unwrap();
    assert_eq!(before, fs::read(output.join("report.json")).unwrap());
    assert!(corpus::import(&results, &tests, &source, &output).is_err());
}

#[test]
fn refuses_mixed_snapshots_and_conflicting_expected_labels() {
    let temp = tempfile::tempdir().unwrap();
    let (results, tests, source) = fixture(temp.path());
    let mut data: Value = serde_json::from_slice(&fs::read(&results).unwrap()).unwrap();
    data["tests"][0]["sha256"] = "0".repeat(64).into();
    fs::write(&results, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(corpus::import(&results, &tests, &source, &temp.path().join("bad-hash")).is_err());
    let (results, tests, source) = fixture(temp.path());
    let mut data: Value = serde_json::from_slice(&fs::read(&results).unwrap()).unwrap();
    data["tests"][0]["outcome"] = "reject".into();
    fs::write(&results, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(corpus::import(&results, &tests, &source, &temp.path().join("bad-label")).is_err());
}

#[test]
fn detects_changed_exports_sources_manifests_and_extra_files() {
    let temp = tempfile::tempdir().unwrap();
    let (results, tests, source) = fixture(temp.path());
    let output = temp.path().join("corpus");
    corpus::import(&results, &tests, &source, &output).unwrap();
    let input = output.join("inputs/tutorial/good.ndjson");
    let original = fs::read(&input).unwrap();
    fs::write(&input, b"changed").unwrap();
    assert!(corpus::verify(&output).is_err());
    fs::write(&input, original).unwrap();
    let code = output.join("source/README.md");
    fs::write(&code, b"changed").unwrap();
    assert!(corpus::verify(&output).is_err());
    fs::write(&code, b"fixture source\n").unwrap();
    let manifest = output.join("seeds.json");
    let original = fs::read(&manifest).unwrap();
    fs::write(&manifest, b"{}").unwrap();
    assert!(corpus::verify(&output).is_err());
    fs::write(&manifest, original).unwrap();
    fs::write(output.join("inputs/unrecorded.ndjson"), b"{}").unwrap();
    assert!(corpus::verify(&output).is_err());
}

#[test]
fn rejects_archive_traversal_and_links() {
    let temp = tempfile::tempdir().unwrap();
    let (results, tests, source) = fixture(temp.path());
    // Construct the header directly because tar::Builder rejects traversal paths.
    let gzip = GzEncoder::new(fs::File::create(&tests).unwrap(), Compression::fast());
    let mut writer = gzip;
    let mut header = tar::Header::new_gnu();
    header.as_mut_bytes()[..14].copy_from_slice(b"../escape-file");
    header.set_size(1);
    header.set_mode(0o644);
    header.set_cksum();
    writer.write_all(header.as_bytes()).unwrap();
    writer.write_all(&[0u8; 512]).unwrap();
    writer.write_all(&[0u8; 1024]).unwrap();
    writer.finish().unwrap();
    assert!(corpus::import(&results, &tests, &source, &temp.path().join("traversal")).is_err());
    assert!(!temp.path().join("escape-file").exists());
    let (results, tests, source) = fixture(temp.path());
    let gzip = GzEncoder::new(fs::File::create(&tests).unwrap(), Compression::fast());
    let mut tar = tar::Builder::new(gzip);
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_link_name("/etc/passwd").unwrap();
    header.set_cksum();
    tar.append_data(&mut header, "good/link.ndjson", &[][..])
        .unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    assert!(corpus::import(&results, &tests, &source, &temp.path().join("links")).is_err());
}

#[test]
fn cli_imports_and_verifies_without_network_and_rejects_unsafe_fetch_options() {
    let temp = tempfile::tempdir().unwrap();
    let (results, tests, source) = fixture(temp.path());
    let output = temp.path().join("corpus");
    let binary = env!("CARGO_BIN_EXE_libafl-llm");
    let result = std::process::Command::new(binary)
        .args(["arena", "import", "--results"])
        .arg(results)
        .arg("--tests-archive")
        .arg(tests)
        .arg("--source-archive")
        .arg(source)
        .arg("--output-dir")
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        std::process::Command::new(binary)
            .args(["arena", "verify", "--input-dir"])
            .arg(&output)
            .status()
            .unwrap()
            .success()
    );
    let result = std::process::Command::new(binary)
        .args([
            "arena",
            "fetch",
            "--base-url",
            "file:///tmp/arena",
            "--output-dir",
        ])
        .arg(temp.path().join("invalid-fetch"))
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(!temp.path().join("invalid-fetch").exists());
    fs::write(output.join("inputs/tutorial/good.ndjson"), b"changed").unwrap();
    assert_eq!(
        std::process::Command::new(binary)
            .args(["arena", "verify", "--input-dir"])
            .arg(output)
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn rejects_wrong_source_revision_and_corrupt_compression() {
    let temp = tempfile::tempdir().unwrap();
    let (results, tests, source) = fixture(temp.path());
    archive(
        &source,
        &[("lean-kernel-arena-wrong/README.md", b"wrong revision")],
    );
    assert!(corpus::import(&results, &tests, &source, &temp.path().join("wrong-source")).is_err());
    let (results, tests, source) = fixture(temp.path());
    let file = fs::OpenOptions::new().write(true).open(&tests).unwrap();
    file.set_len(fs::metadata(&tests).unwrap().len() - 4)
        .unwrap();
    assert!(corpus::import(&results, &tests, &source, &temp.path().join("truncated")).is_err());
}

#[test]
fn retains_unsupported_or_unreadable_exports_without_making_them_seeds() {
    let temp = tempfile::tempdir().unwrap();
    let (results, tests, source) = fixture(temp.path());
    let good = b"{\"meta\":{\"format\":{\"version\":\"3.0.0\"}}}\n";
    let bad = b"not JSON\n";
    let axiom = export(
        "{\"in\":1,\"str\":{\"pre\":0,\"str\":\"testAxiom\"}}\n{\"axiom\":{\"name\":1,\"type\":0}}\n",
    );
    let mut data: Value = serde_json::from_slice(&fs::read(&results).unwrap()).unwrap();
    for (i, bytes) in [(0, good.as_slice()), (1, bad.as_slice())] {
        data["tests"][i]["size"] = bytes.len().into();
        data["tests"][i]["sha256"] = hash(bytes).into();
    }
    fs::write(&results, serde_json::to_vec(&data).unwrap()).unwrap();
    archive(
        &tests,
        &[
            ("good/tutorial/good.ndjson", good),
            ("bad/bugs/bad.ndjson", bad),
            ("good/tutorial/axiom.ndjson", axiom.as_bytes()),
        ],
    );
    let output = temp.path().join("corpus");
    let report = corpus::import(&results, &tests, &source, &output).unwrap();
    assert_eq!(report["available_tests"], 4);
    assert_eq!(report["seed_candidates"], 0);
    assert_eq!(
        fs::read(output.join("inputs/bugs/bad.ndjson")).unwrap(),
        bad
    );
}

#[test]
fn freezes_group_selection_without_overwriting_corpus_or_existing_files() {
    let temp = tempfile::tempdir().unwrap();
    let (results, tests, source) = fixture(temp.path());
    let output = temp.path().join("corpus");
    corpus::import(&results, &tests, &source, &output).unwrap();
    let selection = output.join("tutorial-seeds.json");
    let report = corpus::select_seeds(&output, Some("tutorial"), &selection).unwrap();
    assert_eq!(report["selected_seeds"], 1);
    let selected: Value = serde_json::from_slice(&fs::read(&selection).unwrap()).unwrap();
    assert_eq!(
        selected["corpus_sha256"],
        hash(&fs::read(output.join("corpus.json")).unwrap())
    );
    assert_eq!(selected["seeds"][0]["local_calibration"], "pending");
    assert_eq!(
        corpus::verify_selection(&output, &selection).unwrap(),
        selected
    );
    for changed in [
        json!({"seeds":[]}),
        json!({"policy":"allow_any_axioms"}),
        json!({"corpus_sha256":"changed"}),
        json!({"arena_revision":"changed"}),
    ] {
        let mut modified = selected.clone();
        for (key, value) in changed.as_object().unwrap() {
            modified[key] = value.clone();
        }
        fs::write(&selection, serde_json::to_vec(&modified).unwrap()).unwrap();
        assert!(corpus::verify_selection(&output, &selection).is_err());
    }
    fs::write(&selection, serde_json::to_vec(&selected).unwrap()).unwrap();
    assert!(corpus::select_seeds(&output, None, &selection).is_err());
    assert!(corpus::select_seeds(&output, Some("missing"), &output.join("missing.json")).is_err());
    assert!(
        corpus::select_seeds(&output, None, &output.join("inputs/bad-selection.json")).is_err()
    );
    corpus::verify(&output).unwrap();
}
