use crate::{
    Result,
    artifacts::{sha256, write_json},
};
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::{Component, Path},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

pub const DEFAULT_BASE: &str = "https://arena.lean-lang.org/";
const DOWNLOAD_LIMIT: u64 = 64 * 1024 * 1024;
const EXPANDED_LIMIT: u64 = 256 * 1024 * 1024;
const ENTRY_LIMIT: u64 = 16 * 1024 * 1024;
const BUNDLE_TEST_LIMIT: u64 = 10 * 1024 * 1024;
const RESULTS: &str = "results.json";
const TESTS: &str = "tests.tar.gz";
const SOURCE: &str = "source.tar.gz";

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

struct Materialized {
    corpus: Value,
    seeds: Value,
    report: Value,
    source: BTreeMap<String, Vec<u8>>,
    inputs: BTreeMap<String, Vec<u8>>,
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

fn archive(path: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    if fs::metadata(path)?.len() > DOWNLOAD_LIMIT {
        return Err("Arena archive exceeds download limit".into());
    }
    let mut decoder = MultiGzDecoder::new(fs::File::open(path)?).take(EXPANDED_LIMIT + 1);
    let mut files = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    {
        let mut archive = tar::Archive::new(&mut decoder);
        for (number, entry) in archive.entries()?.enumerate() {
            if number >= 50_000 {
                return Err("too many Arena archive entries".into());
            }
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            if kind.is_pax_global_extensions() || kind.is_pax_local_extensions() {
                continue;
            }
            let name = entry
                .path()?
                .to_str()
                .ok_or("non-UTF8 Arena archive path")?
                .trim_end_matches('/')
                .to_owned();
            safe_path(&name)?;
            if !seen.insert(name.clone()) {
                return Err(format!("duplicate Arena archive path: {name}").into());
            }
            if kind.is_dir() {
                continue;
            }
            if !kind.is_file() {
                return Err(
                    format!("Arena archive links/special entries are unsupported: {name}").into(),
                );
            }
            let size = entry.size();
            total = total
                .checked_add(size)
                .ok_or("Arena archive size overflow")?;
            if size > ENTRY_LIMIT || total > EXPANDED_LIMIT {
                return Err("Arena archive exceeds extraction limits".into());
            }
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            if bytes.len() as u64 != size {
                return Err("truncated Arena archive entry".into());
            }
            files.insert(name, bytes);
        }
    }
    // Consume the gzip trailer too, detecting truncated streams/checksum failures.
    io::copy(&mut decoder, &mut io::sink())?;
    if decoder.limit() == 0 {
        return Err("Arena archive exceeds expanded-byte limit".into());
    }
    Ok(files)
}

fn export_info(bytes: &[u8]) -> Value {
    let mut header = Value::Null;
    let mut axioms = vec![];
    let mut names = BTreeMap::from([(0u64, String::new())]);
    let mut error = None;
    match std::str::from_utf8(bytes) {
        Err(e) => error = Some(e.to_string()),
        Ok(text) => {
            for (number, line) in text.lines().enumerate() {
                let row: Value = match serde_json::from_str(line) {
                    Ok(row) => row,
                    Err(e) => {
                        error = Some(format!("line {}: {e}", number + 1));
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

fn reconstruct(output: &Path) -> Result<Materialized> {
    let downloads = output.join("downloads");
    let upstream = metadata(&downloads.join(RESULTS))?;
    let revision = upstream.meta["git_revision"].as_str().unwrap();
    let raw_source = archive(&downloads.join(SOURCE))?;
    let prefix = format!("lean-kernel-arena-{revision}/");
    let mut source = BTreeMap::new();
    for (path, bytes) in raw_source {
        let relative = path
            .strip_prefix(&prefix)
            .ok_or("Arena source archive does not match metadata revision")?;
        safe_path(relative)?;
        source.insert(relative.to_owned(), bytes);
    }
    if !source.contains_key("README.md") {
        return Err("Arena source snapshot has no README.md".into());
    }
    let bundled = archive(&downloads.join(TESTS))?;
    let by_name: BTreeMap<_, _> = upstream
        .tests
        .iter()
        .map(|t| (t.name.as_str(), t))
        .collect();
    let mut available = BTreeMap::new();
    for (path, bytes) in bundled {
        let (bucket, name) = path.split_once('/').ok_or("invalid Arena bundle path")?;
        let name = name
            .strip_suffix(".ndjson")
            .ok_or("unexpected non-export in Arena bundle")?;
        let case = by_name
            .get(name)
            .ok_or_else(|| format!("bundle export absent from Arena metadata: {name}"))?;
        let expected_bucket = match case.outcome.as_str() {
            "accept" => "good",
            "reject" => "bad",
            _ => "neither",
        };
        if bucket != expected_bucket {
            return Err(format!("Arena bundle outcome mismatch: {name}").into());
        }
        if info(&bytes)
            != (FileInfo {
                bytes: case.size,
                sha256: case.sha256.clone(),
            })
        {
            return Err(format!("Arena export hash/size mismatch: {name}").into());
        }
        available.insert(name.to_owned(), bytes);
    }
    let mut source_exports = BTreeMap::new();
    for (path, bytes) in &source {
        if path.ends_with(".ndjson") {
            source_exports.entry(sha256(bytes)).or_insert((path, bytes));
        }
    }
    let mut cases = vec![];
    let mut seeds = vec![];
    let mut inputs = BTreeMap::new();
    let mut availability_counts = BTreeMap::<String, usize>::new();
    let mut outcome_counts = BTreeMap::<String, usize>::new();
    let mut available_outcomes = BTreeMap::<String, usize>::new();
    for case in &upstream.tests {
        let mut availability = "not_distributed";
        let mut source_path = None;
        let bytes = if let Some(bytes) = available.get(&case.name) {
            availability = "published_bundle";
            Some(bytes)
        } else if let Some((path, bytes)) = source_exports.get(&case.sha256) {
            if bytes.len() as u64 != case.size {
                return Err("source export size differs from Arena metadata".into());
            }
            availability = "source_snapshot";
            source_path = Some(*path);
            Some(*bytes)
        } else {
            if case.size > BUNDLE_TEST_LIMIT {
                availability = "omitted_large";
            }
            None
        };
        let path = bytes.map(|_| format!("inputs/{}.ndjson", case.name));
        let details = bytes.map(|b| export_info(b));
        let eligible = case.outcome == "accept"
            && details.as_ref().is_some_and(|v| {
                v["parse_error"].is_null()
                    && v["metadata"]["format"]["version"] == "3.1.0"
                    && v["axioms"].as_array().is_some_and(Vec::is_empty)
            });
        let role = match case.outcome.as_str() {
            "accept" => "seed",
            "reject" => "negative_control",
            _ => "exploratory",
        };
        if let Some(bytes) = bytes {
            inputs.insert(
                path.as_ref()
                    .unwrap()
                    .strip_prefix("inputs/")
                    .unwrap()
                    .to_owned(),
                bytes.clone(),
            );
            *available_outcomes.entry(case.outcome.clone()).or_default() += 1;
        }
        if eligible {
            seeds.push(json!({"name":case.name,"input":path,"sha256":case.sha256,"export_metadata":details.as_ref().unwrap()["metadata"],"local_calibration":"pending","mutant_expected":null}));
        }
        cases.push(json!({"name":case.name,"expected_original":case.outcome,"mutant_expected":null,"role":role,"availability":availability,"input":path,"source_export":source_path,"seed_candidate":eligible,"export":details,"upstream":case}));
        *availability_counts.entry(availability.into()).or_default() += 1;
        *outcome_counts.entry(case.outcome.clone()).or_default() += 1;
    }
    if inputs.is_empty() {
        return Err("no verified Arena exports available".into());
    }
    let artifacts = [RESULTS, TESTS, SOURCE]
        .into_iter()
        .map(|name| Ok((name, info(&fs::read(downloads.join(name))?))))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let source_files: BTreeMap<_, _> = source
        .iter()
        .map(|(path, bytes)| (path, info(bytes)))
        .collect();
    let corpus = json!({"schema":"arena-corpus-v1","arena_revision":revision,"upstream_meta":upstream.meta,"artifacts":artifacts,"source_files":source_files,"tests":cases});
    let seed_manifest = json!({"schema":"arena-seeds-v1","arena_revision":revision,"policy":{"upstream_outcome":"accept","export_format":"3.1.0","exported_axioms":"none","local_calibration":"required","mutant_expected":"unknown"},"seeds":seeds});
    let report = json!({"schema":"arena-import-report-v1","checks_passed":true,"arena_revision":revision,"catalog_tests":upstream.tests.len(),"available_tests":inputs.len(),"unavailable_tests":upstream.tests.len()-inputs.len(),"availability":availability_counts,"upstream_outcomes":outcome_counts,"available_outcomes":available_outcomes,"seed_candidates":seeds.len(),"source_files":source.len(),"model_requests":0,"checker_executions":0,"local_calibration":"not_run"});
    Ok(Materialized {
        corpus,
        seeds: seed_manifest,
        report,
        source,
        inputs,
    })
}

fn write_tree(root: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    fs::create_dir(root)?;
    for (name, bytes) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().ok_or("missing Arena file parent")?)?;
        fs::write(path, bytes)?;
    }
    Ok(())
}

fn materialize(output: &Path) -> Result<Value> {
    let data = reconstruct(output)?;
    write_tree(&output.join("source"), &data.source)?;
    write_tree(&output.join("inputs"), &data.inputs)?;
    write_json(&output.join("corpus.json"), &data.corpus)?;
    write_json(&output.join("seeds.json"), &data.seeds)?;
    write_json(
        &output.join("provenance.json"),
        &json!({"schema":"arena-import-provenance-v1","created_unix_ms":SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),"implementation_sha256":sha256(include_bytes!("corpus.rs")),"cargo_lock_sha256":sha256(include_bytes!("../../Cargo.lock")),"model_requests":0,"checker_executions":0}),
    )?;
    verify(output)
}

fn create(output: &Path) -> Result<()> {
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    fs::create_dir(output.join("downloads"))?;
    Ok(())
}

pub fn import(results: &Path, tests: &Path, source: &Path, output: &Path) -> Result<Value> {
    create(output)?;
    for (original, name) in [(results, RESULTS), (tests, TESTS), (source, SOURCE)] {
        if fs::metadata(original)?.len() > DOWNLOAD_LIMIT {
            return Err("Arena input artifact exceeds size limit".into());
        }
        fs::copy(original, output.join("downloads").join(name))?;
    }
    materialize(output)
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

pub fn verify(output: &Path) -> Result<Value> {
    let data = reconstruct(output)?;
    for (name, expected) in [("corpus.json", &data.corpus), ("seeds.json", &data.seeds)] {
        let saved: Value =
            serde_json::from_reader(io::BufReader::new(fs::File::open(output.join(name))?))?;
        if saved != *expected {
            return Err(format!("changed Arena manifest: {name}").into());
        }
    }
    for (name, expected) in [("source", &data.source), ("inputs", &data.inputs)] {
        let expected: BTreeMap<_, _> = expected.iter().map(|(p, b)| (p.clone(), info(b))).collect();
        if inventory(&output.join(name))? != expected {
            return Err(format!("changed or extra Arena {name} files").into());
        }
    }
    write_json(&output.join("report.json"), &data.report)?;
    Ok(data.report)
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
    for managed in ["inputs", "source", "downloads"] {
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

fn download(url: &str, output: &Path) -> Result<Value> {
    let started = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let result = Command::new("curl")
        .args([
            "--fail",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            "60",
            "--max-filesize",
            &DOWNLOAD_LIMIT.to_string(),
            "--silent",
            "--show-error",
            "--output",
        ])
        .arg(output)
        .args([
            "--write-out",
            "%{http_code}\n%{size_download}\n%{url_effective}\n",
            "--url",
            url,
        ])
        .output()?;
    let receipt = json!({"request_url":url,"started_unix_ms":started,"exit_code":result.status.code(),"stdout":String::from_utf8_lossy(&result.stdout),"stderr":String::from_utf8_lossy(&result.stderr)});
    write_json(&output.with_extension("download.json"), &receipt)?;
    if !result.status.success() {
        return Err(format!(
            "Arena download failed for {url}: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    if fs::metadata(output)?.len() > DOWNLOAD_LIMIT {
        return Err("Arena download exceeds size limit".into());
    }
    Ok(receipt)
}

pub fn fetch(base: &str, expected_revision: Option<&str>, output: &Path) -> Result<Value> {
    if !base.starts_with("https://") || base.contains(['?', '#', '\n', '\r']) {
        return Err("Arena base URL must be an HTTPS directory URL".into());
    }
    if expected_revision.is_some_and(|r| !hex(r, 40)) {
        return Err("expected Arena revision must be a full lowercase Git SHA".into());
    }
    create(output)?;
    let downloads = output.join("downloads");
    let base = format!("{}/", base.trim_end_matches('/'));
    download(&format!("{base}results.json"), &downloads.join(RESULTS))?;
    let upstream = metadata(&downloads.join(RESULTS))?;
    let revision = upstream.meta["git_revision"].as_str().unwrap();
    if expected_revision.is_some_and(|expected| expected != revision) {
        return Err(format!("Arena revision changed: metadata names {revision}").into());
    }
    download(
        &format!("{base}lean-arena-tests.tar.gz"),
        &downloads.join(TESTS),
    )?;
    download(
        &format!("https://codeload.github.com/leanprover/lean-kernel-arena/tar.gz/{revision}"),
        &downloads.join(SOURCE),
    )?;
    materialize(output)
}
