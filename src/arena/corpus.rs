//! Validate the unpacked Arena corpus and freeze selections for kernel studies.
use crate::{Result, artifacts::sha256};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path},
};

const DOWNLOAD_LIMIT: u64 = 64 * 1024 * 1024;
const ENTRY_LIMIT: u64 = 16 * 1024 * 1024;
const BUNDLE_TEST_LIMIT: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpstreamTest {
    name: String,
    outcome: String,
    size: u64,
    sha256: String,
    #[serde(flatten)]
    metadata: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Upstream {
    meta: Value,
    tests: Vec<UpstreamTest>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct FileInfo {
    bytes: u64,
    sha256: String,
}

fn info(bytes: &[u8]) -> FileInfo {
    FileInfo {
        bytes: bytes.len() as u64,
        sha256: sha256(bytes),
    }
}

fn safe_path(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 4096
        || name.contains('\\')
        || name
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
        || Path::new(name)
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
    {
        return Err(format!("invalid Arena relative path: {name:?}").into());
    }
    Ok(())
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn metadata(path: &Path) -> Result<Upstream> {
    if fs::metadata(path)?.len() > DOWNLOAD_LIMIT {
        return Err("Arena metadata exceeds size limit".into());
    }
    let mut result: Upstream = serde_json::from_reader(io::BufReader::new(fs::File::open(path)?))?;
    let revision = result.meta["git_revision"]
        .as_str()
        .ok_or("Arena metadata has no git revision")?;
    if !hex(revision, 40) {
        return Err("Arena revision must be a full lowercase Git SHA".into());
    }
    if result.tests.is_empty() {
        return Err("Arena metadata has no tests".into());
    }
    let mut names = BTreeSet::new();
    for case in &result.tests {
        safe_path(&case.name)?;
        if !names.insert(&case.name) {
            return Err("duplicate Arena test name".into());
        }
        if !matches!(case.outcome.as_str(), "accept" | "reject" | "either") {
            return Err(format!("unsupported Arena outcome: {}", case.outcome).into());
        }
        if !hex(&case.sha256, 64) {
            return Err(format!("missing/invalid test SHA-256: {}", case.name).into());
        }
    }
    result.tests.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(result)
}

fn export_info(bytes: &[u8]) -> Value {
    let mut header = Value::Null;
    let mut axioms = vec![];
    let mut names = BTreeMap::from([(0u64, String::new())]);
    let mut error = None;
    match std::str::from_utf8(bytes) {
        Err(_) => error = Some("invalid UTF-8".into()),
        Ok(text) => {
            for (number, line) in text.lines().enumerate() {
                let row: Value = match serde_json::from_str(line) {
                    Ok(row) => row,
                    Err(_) => {
                        error = Some(format!("invalid export JSON at line {}", number + 1));
                        break;
                    }
                };
                if number == 0 {
                    header = row["meta"].clone();
                }
                if let Some(id) = row["in"].as_u64() {
                    let part = if row.get("str").is_some() {
                        &row["str"]
                    } else {
                        &row["num"]
                    };
                    let prefix = part["pre"].as_u64().and_then(|id| names.get(&id));
                    let tail = part["str"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| part["i"].as_u64().map(|n| n.to_string()));
                    if let (Some(prefix), Some(tail)) = (prefix, tail) {
                        names.insert(
                            id,
                            if prefix.is_empty() {
                                tail
                            } else {
                                format!("{prefix}.{tail}")
                            },
                        );
                    }
                }
                if let Some(axiom) = row.get("axiom") {
                    let name = axiom["name"]
                        .as_u64()
                        .and_then(|id| names.get(&id))
                        .cloned();
                    axioms.push(json!({"name":name,"record":axiom}));
                }
            }
        }
    }
    if header.is_null() && error.is_none() {
        error = Some("missing initial export metadata".into());
    }
    json!({"metadata":header,"axioms":axioms,"parse_error":error})
}

fn inventory(root: &Path) -> Result<BTreeMap<String, FileInfo>> {
    if !fs::symlink_metadata(root)?.file_type().is_dir() {
        return Err("Arena materialized tree must be a real directory".into());
    }
    let mut files = BTreeMap::new();
    let mut directories = vec![root.to_owned()];
    while let Some(dir) = directories.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let kind = fs::symlink_metadata(&path)?.file_type();
            if kind.is_symlink() {
                return Err("symlink in materialized Arena corpus".into());
            }
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() {
                if fs::metadata(&path)?.len() > ENTRY_LIMIT {
                    return Err("materialized Arena file exceeds size limit".into());
                }
                let relative = path
                    .strip_prefix(root)?
                    .to_str()
                    .ok_or("non-UTF8 corpus path")?
                    .to_owned();
                files.insert(relative, info(&fs::read(path)?));
            } else {
                return Err("special file in Arena corpus".into());
            }
        }
    }
    Ok(files)
}

/// Verify the unpacked corpus against its metadata and frozen inventories.
/// This does not claim that the discarded distribution archives are still available.
pub fn verify(output: &Path) -> Result<Value> {
    let metadata_path = if output.join("results.json").exists() {
        output.join("results.json")
    } else {
        // Retain read compatibility with earlier saved corpus runs.
        output.join("downloads/results.json")
    };
    let upstream = metadata(&metadata_path)?;
    let results = fs::read(&metadata_path)?;
    let corpus: Value = serde_json::from_slice(&fs::read(output.join("corpus.json"))?)?;
    let saved_seeds: Value = serde_json::from_slice(&fs::read(output.join("seeds.json"))?)?;
    let revision = upstream.meta["git_revision"]
        .as_str()
        .ok_or("missing Arena revision")?;
    if corpus["schema"] != "arena-corpus-v1"
        || corpus["arena_revision"] != revision
        || corpus["upstream_meta"] != upstream.meta
        || corpus["artifacts"]["results.json"] != serde_json::to_value(info(&results))?
    {
        return Err("changed Arena corpus metadata".into());
    }
    let source_files: BTreeMap<String, FileInfo> =
        serde_json::from_value(corpus["source_files"].clone())?;
    if inventory(&output.join("source"))? != source_files {
        return Err("changed or extra Arena source files".into());
    }
    let records = corpus["tests"].as_array().ok_or("missing Arena tests")?;
    if records.len() != upstream.tests.len() {
        return Err("Arena catalog differs from upstream metadata".into());
    }
    let mut expected_inputs = BTreeMap::new();
    let mut seeds = Vec::new();
    let mut availability_counts = BTreeMap::<String, usize>::new();
    let mut outcome_counts = BTreeMap::<String, usize>::new();
    let mut available_outcomes = BTreeMap::<String, usize>::new();
    for (case, row) in upstream.tests.iter().zip(records) {
        let role = match case.outcome.as_str() {
            "accept" => "seed",
            "reject" => "negative_control",
            _ => "exploratory",
        };
        if row["name"] != case.name
            || row["expected_original"] != case.outcome
            || row["role"] != role
            || !row["mutant_expected"].is_null()
            || row["upstream"] != serde_json::to_value(case)?
        {
            return Err(format!("changed Arena catalog row: {}", case.name).into());
        }
        let availability = row["availability"].as_str().ok_or("missing availability")?;
        let details = if row["input"].is_null() {
            let expected = if case.size > BUNDLE_TEST_LIMIT {
                "omitted_large"
            } else {
                "not_distributed"
            };
            if availability != expected
                || !row["source_export"].is_null()
                || !row["export"].is_null()
            {
                return Err("invalid unavailable Arena case".into());
            }
            None
        } else {
            let relative = format!("{}.ndjson", case.name);
            if row["input"] != format!("inputs/{relative}") {
                return Err("invalid Arena input path".into());
            }
            let bytes = fs::read(output.join("inputs").join(&relative))?;
            let file = info(&bytes);
            if file.bytes != case.size || file.sha256 != case.sha256 {
                return Err("Arena input hash/size mismatch".into());
            }
            match availability {
                "published_bundle" if row["source_export"].is_null() => {}
                "source_snapshot" => {
                    let source = row["source_export"]
                        .as_str()
                        .ok_or("missing source export")?;
                    safe_path(source)?;
                    if source_files.get(source) != Some(&file) {
                        return Err("changed source export".into());
                    }
                }
                _ => return Err("invalid Arena availability".into()),
            }
            let details = export_info(&bytes);
            if row["export"] != details {
                return Err("changed Arena export metadata".into());
            }
            expected_inputs.insert(relative, file);
            *available_outcomes.entry(case.outcome.clone()).or_default() += 1;
            Some(details)
        };
        let eligible = case.outcome == "accept"
            && details.as_ref().is_some_and(|v| {
                v["parse_error"].is_null()
                    && v["metadata"]["format"]["version"] == "3.1.0"
                    && v["axioms"].as_array().is_some_and(Vec::is_empty)
            });
        if row["seed_candidate"] != eligible {
            return Err("changed Arena seed eligibility".into());
        }
        if eligible {
            seeds.push(json!({"name":case.name,"input":row["input"],"sha256":case.sha256,"export_metadata":details.as_ref().unwrap()["metadata"],"local_calibration":"pending","mutant_expected":null}));
        }
        let rebuilt = json!({
            "name":case.name,
            "expected_original":case.outcome,
            "mutant_expected":null,
            "role":role,
            "availability":availability,
            "input":details.as_ref().map(|_| format!("inputs/{}.ndjson", case.name)),
            "source_export":row["source_export"],
            "seed_candidate":eligible,
            "export":details,
            "upstream":case,
        });
        if *row != rebuilt {
            return Err(format!("changed Arena catalog row: {}", case.name).into());
        }
        *availability_counts.entry(availability.into()).or_default() += 1;
        *outcome_counts.entry(case.outcome.clone()).or_default() += 1;
    }
    if expected_inputs.is_empty() || inventory(&output.join("inputs"))? != expected_inputs {
        return Err("changed or extra Arena input files".into());
    }
    let policy = json!({"upstream_outcome":"accept","export_format":"3.1.0","exported_axioms":"none","local_calibration":"required","mutant_expected":"unknown"});
    let expected_seeds =
        json!({"schema":"arena-seeds-v1","arena_revision":revision,"policy":policy,"seeds":seeds});
    if saved_seeds != expected_seeds {
        return Err("changed Arena seed manifest".into());
    }
    Ok(
        json!({"schema":"arena-import-report-v1","checks_passed":true,"arena_revision":revision,"catalog_tests":upstream.tests.len(),"available_tests":expected_inputs.len(),"unavailable_tests":upstream.tests.len()-expected_inputs.len(),"availability":availability_counts,"upstream_outcomes":outcome_counts,"available_outcomes":available_outcomes,"seed_candidates":seeds.len(),"source_files":source_files.len(),"model_requests":0,"checker_executions":0,"local_calibration":"not_run"}),
    )
}

pub fn select_seeds(input: &Path, group: Option<&str>, output: &Path) -> Result<Value> {
    if let Some(group) = group {
        safe_path(group)?;
    }
    verify(input)?;
    let bytes = fs::read(input.join("seeds.json"))?;
    let manifest: Value = serde_json::from_slice(&bytes)?;
    let seeds: Vec<_> = manifest["seeds"]
        .as_array()
        .ok_or("missing Arena seeds")?
        .iter()
        .filter(|seed| {
            group.is_none_or(|group| {
                seed["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with(&format!("{group}/")))
            })
        })
        .cloned()
        .collect();
    if seeds.is_empty() {
        return Err("Arena seed selection is empty".into());
    }
    let selection = json!({"schema":"arena-seed-selection-v1","arena_revision":manifest["arena_revision"],"corpus_sha256":sha256(&fs::read(input.join("corpus.json"))?),"seed_manifest_sha256":sha256(&bytes),"group":group,"policy":manifest["policy"],"seeds":seeds});
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let corpus_root = fs::canonicalize(input)?;
    let parent_root = fs::canonicalize(parent)?;
    for managed in ["inputs", "source"] {
        if parent_root.starts_with(corpus_root.join(managed)) {
            return Err("seed selections must be outside the managed Arena trees".into());
        }
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, &selection)?;
    file.persist_noclobber(output)
        .map_err(|error| error.error)?;
    Ok(json!({"selected_seeds":seeds.len(),"group":group,"local_calibration":"pending"}))
}

pub fn verify_selection(input: &Path, selection: &Path) -> Result<Value> {
    verify(input)?;
    let saved: Value = serde_json::from_slice(&fs::read(selection)?)?;
    let bytes = fs::read(input.join("seeds.json"))?;
    let manifest: Value = serde_json::from_slice(&bytes)?;
    let group = if saved["group"].is_null() {
        None
    } else {
        Some(
            saved["group"]
                .as_str()
                .ok_or("invalid seed selection group")?,
        )
    };
    if let Some(group) = group {
        safe_path(group)?;
    }
    let expected: Vec<_> = manifest["seeds"]
        .as_array()
        .ok_or("missing seed candidates")?
        .iter()
        .filter(|seed| {
            group.is_none_or(|g| {
                seed["name"]
                    .as_str()
                    .is_some_and(|n| n.starts_with(&format!("{g}/")))
            })
        })
        .cloned()
        .collect();
    let rebuilt = json!({"schema":"arena-seed-selection-v1","arena_revision":manifest["arena_revision"],"corpus_sha256":sha256(&fs::read(input.join("corpus.json"))?),"seed_manifest_sha256":sha256(&bytes),"group":group,"policy":manifest["policy"],"seeds":expected});
    if saved != rebuilt || expected.is_empty() {
        return Err("changed or invalid Arena seed selection".into());
    }
    Ok(saved)
}
