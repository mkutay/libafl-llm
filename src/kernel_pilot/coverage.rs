//! Per-input LLVM code-region measurements for selected Nanoda checking files.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Observation,
    process::{self, ProcessRecord},
};
use crate::{
    Result,
    artifacts::{sha256, write_json},
};

const FILES: &[&str] = &["tc.rs", "inductive.rs", "quot.rs"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Region {
    file: String,
    function: String,
    start_line: u64,
    start_column: u64,
    end_line: u64,
    end_column: u64,
}

#[derive(Serialize, Deserialize)]
struct ExportRecord {
    process: ProcessRecord,
    unfiltered_stdout_sha256: String,
    selected_export: Value,
}

fn selected(path: &str) -> bool {
    path.contains("/nanoda_lib-")
        && FILES
            .iter()
            .any(|name| path.ends_with(&format!("/src/{name}")))
}

fn prune(export: &Value) -> Result<Value> {
    if export["type"] != "llvm.coverage.json.export" {
        return Err("not an LLVM coverage export".into());
    }
    let mut functions = vec![];
    for data in export["data"]
        .as_array()
        .ok_or("missing LLVM coverage data")?
    {
        for function in data["functions"]
            .as_array()
            .ok_or("missing LLVM functions")?
        {
            if function["filenames"]
                .as_array()
                .ok_or("missing function filenames")?
                .iter()
                .any(|v| v.as_str().is_some_and(selected))
            {
                functions.push(function.clone());
            }
        }
    }
    if functions.is_empty() {
        return Err("no selected Nanoda checking functions in coverage map".into());
    }
    Ok(json!({"type":export["type"],"version":export["version"],"data":[{"functions":functions}]}))
}

fn regions(export: &Value) -> Result<BTreeMap<Region, u64>> {
    let mut result = BTreeMap::<Region, u64>::new();
    for data in export["data"]
        .as_array()
        .ok_or("missing LLVM coverage data")?
    {
        for f in data["functions"]
            .as_array()
            .ok_or("missing LLVM functions")?
        {
            let files = f["filenames"]
                .as_array()
                .ok_or("missing function filenames")?;
            for r in f["regions"].as_array().ok_or("missing LLVM regions")? {
                let r = r.as_array().ok_or("invalid LLVM region")?;
                if r.len() != 8 {
                    return Err("unsupported LLVM region layout".into());
                }
                let number = |i: usize| r[i].as_u64().ok_or("invalid LLVM region integer");
                if number(7)? != 0 {
                    continue;
                } // Exclude expansion, skipped and gap regions.
                let file = files
                    .get(usize::try_from(number(5)?)?)
                    .and_then(Value::as_str)
                    .ok_or("invalid region file index")?;
                if !selected(file) {
                    continue;
                }
                let region = Region {
                    file: Path::new(file)
                        .file_name()
                        .ok_or("missing source filename")?
                        .to_string_lossy()
                        .into(),
                    function: f["name"].as_str().ok_or("missing function name")?.into(),
                    start_line: number(0)?,
                    start_column: number(1)?,
                    end_line: number(2)?,
                    end_column: number(3)?,
                };
                // Duplicate mapping entries name the same region; do not double-count them.
                let count = number(4)?;
                result
                    .entry(region)
                    .and_modify(|old| *old = (*old).max(count))
                    .or_insert(count);
            }
        }
    }
    if result.is_empty() {
        return Err("empty selected region catalog".into());
    }
    Ok(result)
}

fn validate_tool(record: &ProcessRecord) -> Result<()> {
    if record.exit_code != Some(0) || record.outcome != crate::Outcome::ExitZero {
        return Err(format!("LLVM tool failed: {}", record.stderr).into());
    }
    Ok(())
}

fn check_mapping_diagnostics(stderr: &str) -> Result<()> {
    // LLVM reports a total warning, then --dump identifies each missing mapping.
    // Only the known excluded dependency mappings may be ignored.
    let mut warned = 0usize;
    let mut attributed = 0usize;
    for line in stderr.lines().filter(|line| !line.is_empty()) {
        if line.contains("10nanoda_lib") {
            return Err(format!("Nanoda coverage mapping mismatch: {line}").into());
        }
        if let Some(count) = line
            .strip_prefix("warning: ")
            .and_then(|l| l.strip_suffix(" functions have mismatched data"))
        {
            warned += count.parse::<usize>()?;
            continue;
        }
        if line.starts_with("hash-mismatch:")
            && (line.contains("_9hashbrown")
                || line.contains("_8indexmap")
                || line.contains("_6memchr"))
        {
            attributed += 1;
            continue;
        }
        return Err(format!("unattributed LLVM coverage diagnostic: {line}").into());
    }
    if warned != attributed {
        return Err("LLVM mismatch warning count is not fully attributed".into());
    }
    Ok(())
}

fn command(program: &Path, args: &[String], directory: &Path) -> Result<ProcessRecord> {
    let record = process::run(
        program,
        args,
        directory,
        &BTreeMap::new(),
        Duration::from_secs(30),
    )?;
    validate_tool(&record)?;
    Ok(record)
}

/// Convert every bound raw profile without launching Lean or Nanoda again.
pub fn run(input: &Path, llvm: &Path, output: &Path) -> Result<Value> {
    validate_input(input)?;
    let input = fs::canonicalize(input)?;
    let plan: Value = serde_json::from_slice(&fs::read(input.join("plan.json"))?)?;
    if !matches!(
        plan["schema"].as_str(),
        Some("kernel-pilot-v2" | "kernel-study-v1")
    ) || plan["profiles"] != true
    {
        return Err("coverage requires a profiled kernel pilot or checker study".into());
    }
    if plan["repeats"].as_u64().unwrap_or(0) < 2 {
        return Err("coverage calibration requires at least two repeats".into());
    }
    let binary = Path::new(
        plan["binaries"]["nanoda"]["path"]
            .as_str()
            .ok_or("missing Nanoda binary")?,
    );
    if plan["binaries"]["nanoda"]["sha256"] != sha256(&fs::read(binary)?) {
        return Err("Nanoda binary changed since collection".into());
    }
    let profdata = fs::canonicalize(llvm.join("llvm-profdata"))?;
    let cov = fs::canonicalize(llvm.join("llvm-cov"))?;
    let resuming = output.exists();
    if !resuming {
        fs::create_dir(output)?;
    }
    let output = fs::canonicalize(output)?;
    if !resuming {
        fs::create_dir(output.join("records"))?;
        fs::create_dir(output.join("sources"))?;
        for (name, tool) in [("profdata", &profdata), ("cov", &cov)] {
            write_json(
                &output.join(format!("{name}-version.json")),
                &command(tool, &["--version".into()], &output)?,
            )?;
        }
    }
    let mut coverage_plan = json!({
        "schema":"kernel-coverage-v1","input_dir":input,
        "input_plan_sha256":sha256(&fs::read(input.join("plan.json"))?),
        "input_index_sha256":sha256(&fs::read(input.join("index.json"))?),
        "nanoda_binary":plan["binaries"]["nanoda"],
        "tools":{"profdata":process::binary(&profdata)?,"cov":process::binary(&cov)?},
        "implementation_sha256":sha256(include_bytes!("coverage.rs")),
        "selected_files":FILES,"sources":{},"new_target_executions":0
    });
    let mut index = vec![];
    let mut completed = BTreeSet::new();
    if resuming {
        let previous: Value = serde_json::from_slice(&fs::read(output.join("plan.json"))?)?;
        for key in [
            "schema",
            "input_plan_sha256",
            "input_index_sha256",
            "nanoda_binary",
            "tools",
            "selected_files",
        ] {
            if previous[key] != coverage_plan[key] {
                return Err(
                    "partial coverage conversion is incompatible with requested inputs/tools"
                        .into(),
                );
            }
        }
        for name in FILES {
            if previous["sources"][*name] != sha256(&fs::read(output.join("sources").join(name))?) {
                return Err("changed partial coverage source".into());
            }
        }
        coverage_plan = previous;
        coverage_plan["resume_implementation_sha256"] =
            sha256(include_bytes!("coverage.rs")).into();
        index = serde_json::from_slice::<Vec<Value>>(&fs::read(output.join("index.json"))?)?;
        for entry in &index {
            for key in ["merge", "export", "diagnostic"] {
                indexed(&output, &entry[key])?;
            }
            let id = entry["case"]
                .as_str()
                .ok_or("missing partial coverage case")?;
            let repeat = entry["repeat"]
                .as_u64()
                .ok_or("missing partial coverage repeat")?;
            let raw = input
                .join("cases")
                .join(id)
                .join(format!("profile-{repeat}.profraw"));
            if entry["raw_profile_sha256"] != sha256(&fs::read(raw)?) {
                return Err("changed partial profile".into());
            }
            if !completed.insert((id.to_owned(), repeat)) {
                return Err("duplicate partial coverage record".into());
            }
        }
    }
    write_json(&output.join("plan.json"), &coverage_plan)?;
    let repeats = plan["repeats"].as_u64().ok_or("missing repeats")?;
    for case in plan["cases"].as_array().ok_or("missing cases")? {
        let id = case["id"].as_str().ok_or("missing case id")?;
        for repeat in 1..=repeats {
            if completed.contains(&(id.to_owned(), repeat)) {
                continue;
            }
            let raw = input
                .join("cases")
                .join(id)
                .join(format!("profile-{repeat}.profraw"));
            let merged = output
                .join("records")
                .join(format!("{id}-{repeat}.profdata"));
            let merge = command(
                &profdata,
                &[
                    "merge".into(),
                    "-sparse".into(),
                    raw.to_string_lossy().into(),
                    "-o".into(),
                    merged.to_string_lossy().into(),
                ],
                &output,
            )?;
            let merge_path = format!("records/{id}-{repeat}-merge.json");
            write_json(&output.join(&merge_path), &merge)?;
            let mut exported = command(
                &cov,
                &[
                    "export".into(),
                    binary.to_string_lossy().into(),
                    format!("--instr-profile={}", merged.display()),
                ],
                &output,
            )?;
            let stdout = std::mem::take(&mut exported.stdout);
            let selected_export = prune(&serde_json::from_str(&stdout)?)?;
            // A separate diagnostic dump is needed because --dump pollutes JSON stdout.
            // Suppress per-file debug output and discard the unused dump stdout.
            let mut diagnostic = command(
                &cov,
                &[
                    "export".into(),
                    binary.to_string_lossy().into(),
                    format!("--instr-profile={}", merged.display()),
                    "--dump".into(),
                    "--ignore-filename-regex=.*".into(),
                ],
                &output,
            )?;
            diagnostic.stdout.clear();
            let diagnostic_path = format!("records/{id}-{repeat}-diagnostic.json");
            write_json(&output.join(&diagnostic_path), &diagnostic)?;
            check_mapping_diagnostics(&diagnostic.stderr)?;
            if exported.stderr
                != diagnostic
                    .stderr
                    .lines()
                    .filter(|l| l.starts_with("warning:"))
                    .map(|l| format!("{l}\n"))
                    .collect::<String>()
            {
                return Err("LLVM mapping warnings differ from diagnostic dump".into());
            }
            for data in selected_export["data"].as_array().unwrap() {
                for function in data["functions"].as_array().unwrap() {
                    for filename in function["filenames"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|f| selected(f))
                    {
                        let name = Path::new(filename).file_name().unwrap().to_string_lossy();
                        let source = fs::read(filename)?;
                        let hash = sha256(&source);
                        if coverage_plan["sources"][name.as_ref()].is_null() {
                            fs::write(output.join("sources").join(name.as_ref()), &source)?;
                            coverage_plan["sources"][name.as_ref()] = hash.into();
                            write_json(&output.join("plan.json"), &coverage_plan)?;
                        } else if coverage_plan["sources"][name.as_ref()] != hash {
                            return Err("ambiguous selected Nanoda source files".into());
                        }
                    }
                }
            }
            let export_path = format!("records/{id}-{repeat}-export.json");
            write_json(
                &output.join(&export_path),
                &ExportRecord {
                    process: exported,
                    unfiltered_stdout_sha256: sha256(stdout.as_bytes()),
                    selected_export,
                },
            )?;
            index.push(json!({"case":id,"repeat":repeat,"raw_profile_sha256":sha256(&fs::read(&raw)?),
                "merge":{"path":merge_path,"sha256":sha256(&fs::read(output.join(&merge_path))?)},
                "diagnostic":{"path":diagnostic_path,"sha256":sha256(&fs::read(output.join(&diagnostic_path))?)},
                "export":{"path":export_path,"sha256":sha256(&fs::read(output.join(&export_path))?)} }));
            write_json(&output.join("index.json"), &index)?;
        }
    }
    analyze(&input, &output)
}

fn indexed(output: &Path, entry: &Value) -> Result<Vec<u8>> {
    let path = entry["path"]
        .as_str()
        .ok_or("missing coverage record path")?;
    if !path.starts_with("records/") || path.contains("..") {
        return Err("invalid coverage record path".into());
    }
    let bytes = fs::read(output.join(path))?;
    if entry["sha256"] != sha256(&bytes) {
        return Err(format!("changed coverage record {path}").into());
    }
    Ok(bytes)
}

/// Verify archived tool output and profiles; no tools or target processes run.
pub fn analyze(input: &Path, output: &Path) -> Result<Value> {
    validate_input(input)?;
    let plan: Value = serde_json::from_slice(&fs::read(output.join("plan.json"))?)?;
    if plan["schema"] != "kernel-coverage-v1"
        || plan["input_plan_sha256"] != sha256(&fs::read(input.join("plan.json"))?)
        || plan["input_index_sha256"] != sha256(&fs::read(input.join("index.json"))?)
    {
        return Err("coverage/pilot binding mismatch".into());
    }
    for name in FILES {
        if plan["sources"][*name] != sha256(&fs::read(output.join("sources").join(name))?) {
            return Err("changed coverage source snapshot".into());
        }
    }
    let pilot: Value = serde_json::from_slice(&fs::read(input.join("plan.json"))?)?;
    let study = pilot["schema"] == "kernel-study-v1";
    if !matches!(
        pilot["schema"].as_str(),
        Some("kernel-pilot-v2" | "kernel-study-v1")
    ) || pilot["profiles"] != true
        || pilot["repeats"].as_u64().unwrap_or(0) < 2
        || plan["nanoda_binary"] != pilot["binaries"]["nanoda"]
    {
        return Err("coverage requires the bound binary and at least two profiled repeats".into());
    }
    let index: Vec<Value> = serde_json::from_slice(&fs::read(output.join("index.json"))?)?;
    let mut observations = BTreeMap::new();
    let mut decisions = BTreeMap::new();
    let mut catalog = None;
    for entry in &index {
        let case = entry["case"].as_str().ok_or("missing coverage case")?;
        let repeat = entry["repeat"].as_u64().ok_or("missing coverage repeat")?;
        if !pilot["cases"]
            .as_array()
            .ok_or("missing pilot cases")?
            .iter()
            .any(|c| c["id"] == case)
        {
            return Err("unknown coverage case".into());
        }
        for key in ["merge", "diagnostic", "export"] {
            if entry[key]["path"] != format!("records/{case}-{repeat}-{key}.json") {
                return Err("coverage record/case binding mismatch".into());
            }
        }
        let observation: Observation = serde_json::from_slice(&fs::read(
            input
                .join("observations")
                .join(format!("{case}-nanoda-{repeat}.json")),
        )?)?;
        if entry["raw_profile_sha256"].as_str() != observation.profile_sha256.as_deref() {
            return Err("coverage/raw profile binding mismatch".into());
        }
        decisions.insert(
            (case.to_owned(), repeat),
            observation
                .process
                .as_ref()
                .map_or("runner_error", |p| super::decision("nanoda", p))
                .to_owned(),
        );
        let merge: ProcessRecord = serde_json::from_slice(&indexed(output, &entry["merge"])?)?;
        validate_tool(&merge)?;
        let diagnostic: ProcessRecord =
            serde_json::from_slice(&indexed(output, &entry["diagnostic"])?)?;
        validate_tool(&diagnostic)?;
        check_mapping_diagnostics(&diagnostic.stderr)?;
        let export: ExportRecord = serde_json::from_slice(&indexed(output, &entry["export"])?)?;
        validate_tool(&export.process)?;
        let counts = regions(&export.selected_export)?;
        let keys: BTreeSet<_> = counts.keys().cloned().collect();
        if catalog.as_ref().is_some_and(|old| old != &keys) {
            return Err("coverage catalog differs between profiles".into());
        }
        catalog = Some(keys);
        if observations
            .insert((case.to_owned(), repeat), counts)
            .is_some()
        {
            return Err("duplicate coverage observation".into());
        }
    }
    let catalog: Vec<_> = catalog
        .ok_or("no coverage observations")?
        .into_iter()
        .collect();
    let ids: BTreeMap<_, _> = catalog
        .iter()
        .cloned()
        .enumerate()
        .map(|(id, region)| (region, id))
        .collect();
    let baseline: Vec<String> = if study {
        serde_json::from_value(pilot["coverage_baseline"].clone())?
    } else {
        vec!["seed".into()]
    };
    if baseline.is_empty() {
        return Err("coverage baseline is empty".into());
    }
    let mut seed = BTreeSet::new();
    for name in &baseline {
        let profile = observations
            .get(&(name.clone(), 1))
            .ok_or("missing baseline profile")?;
        seed.extend(profile.iter().filter(|(_, n)| **n > 0).map(|(r, _)| ids[r]));
    }
    if seed.is_empty() {
        return Err("seed did not reach selected checking code".into());
    }
    let repeats = pilot["repeats"].as_u64().ok_or("missing repeats")?;
    let mut rows = vec![];
    let mut all = BTreeSet::<usize>::new();
    let mut valid = BTreeSet::<usize>::new();
    let mut invalid = BTreeSet::<usize>::new();
    let mut families = BTreeMap::<String, BTreeSet<usize>>::new();
    let mut stable = true;
    let mut stable_counts = true;
    let mut parser_zero = true;
    let mut any_warning = false;
    for case in pilot["cases"].as_array().ok_or("missing pilot cases")? {
        let name = case["id"].as_str().ok_or("missing case id")?;
        let mut first = None;
        let mut first_counts = None;
        for repeat in 1..=repeats {
            let counts = observations
                .remove(&(name.into(), repeat))
                .ok_or("missing coverage observation")?;
            let reached: BTreeSet<_> = counts
                .iter()
                .filter(|(_, n)| **n > 0)
                .map(|(r, _)| ids[r])
                .collect();
            let same = first.as_ref().is_none_or(|set| set == &reached);
            let same_counts = first_counts.as_ref().is_none_or(|c| c == &counts);
            stable &= same;
            stable_counts &= same_counts;
            if case["expected"] == "parse_failure" {
                parser_zero &= reached.is_empty();
            }
            let export: ExportRecord = serde_json::from_slice(&fs::read(
                output.join(format!("records/{name}-{repeat}-export.json")),
            )?)?;
            any_warning |= !export.process.stderr.is_empty();
            rows.push(json!({"case":name,"repeat":repeat,"covered_regions":reached.len(),"same_regions_as_first":same,"same_counts_as_first":same_counts,"new_vs_seed":reached.difference(&seed).copied().collect::<Vec<_>>(),"lost_vs_seed":seed.difference(&reached).copied().collect::<Vec<_>>() }));
            all.extend(&reached);
            let decision = decisions
                .get(&(name.into(), repeat))
                .ok_or("missing bound Nanoda decision")?;
            if (!study && case["expected"] == "accept") || (study && decision == "accepted") {
                valid.extend(&reached);
            }
            if (!study && case["expected"] == "reject")
                || (study && matches!(decision.as_str(), "rejected" | "checking_panic"))
            {
                invalid.extend(&reached);
            }
            families
                .entry(case["family"].as_str().ok_or("missing family")?.into())
                .or_default()
                .extend(&reached);
            first = Some(reached);
            first_counts = Some(counts);
        }
    }
    if !observations.is_empty() {
        return Err("extra coverage observations".into());
    }
    write_json(&output.join("regions.json"), &catalog)?;
    let mut report = json!({"schema":"kernel-coverage-report-v1","checks_passed":stable&&stable_counts&&parser_zero,
        "selected_files":FILES,"metric":"executed LLVM code regions by file, function and source coordinates; kind 0 only",
        "total_regions":catalog.len(),"seed_regions":seed.len(),"union_regions":all.len(),
        "valid_union_regions":valid.len(),"invalid_union_regions":invalid.len(),
        "valid_new_vs_seed":valid.difference(&seed).copied().collect::<Vec<_>>(),
        "invalid_new_vs_valid":invalid.difference(&valid).copied().collect::<Vec<_>>(),
        "region_sets_repeatable":stable,"region_counts_repeatable":stable_counts,"parser_control_zero_kernel_regions":parser_zero,
        "excluded_dependency_mapping_warnings":any_warning,
        "families":families.into_iter().map(|(family,regions)|(family,json!({"regions":regions.len(),"new_vs_seed":regions.difference(&seed).count()}))).collect::<BTreeMap<_,_>>(),
        "profiles":index.len(),"new_target_executions":0,"indexed_llvm_tool_executions":2+3*index.len(),"observations":rows});
    if study {
        report["schema"] = "kernel-study-coverage-report-v1".into();
        report["baseline_cases"] = json!(baseline);
        report["baseline_regions"] = report["seed_regions"].take();
        report.as_object_mut().unwrap().remove("seed_regions");
        report["accepted_union_regions"] = report["valid_union_regions"].take();
        report
            .as_object_mut()
            .unwrap()
            .remove("valid_union_regions");
        report["refused_union_regions"] = report["invalid_union_regions"].take();
        report
            .as_object_mut()
            .unwrap()
            .remove("invalid_union_regions");
        report["accepted_new_vs_baseline"] = report["valid_new_vs_seed"].take();
        report.as_object_mut().unwrap().remove("valid_new_vs_seed");
        report["refused_new_vs_accepted"] = report["invalid_new_vs_valid"].take();
        report
            .as_object_mut()
            .unwrap()
            .remove("invalid_new_vs_valid");
        for row in report["observations"].as_array_mut().unwrap() {
            let new = row["new_vs_seed"].take();
            row.as_object_mut().unwrap().remove("new_vs_seed");
            row["new_vs_baseline"] = new;
            let lost = row["lost_vs_seed"].take();
            row.as_object_mut().unwrap().remove("lost_vs_seed");
            row["lost_vs_baseline"] = lost;
        }
        for row in report["families"].as_object_mut().unwrap().values_mut() {
            let value = row["new_vs_seed"].take();
            row.as_object_mut().unwrap().remove("new_vs_seed");
            row["new_vs_baseline"] = value;
        }
        report["outcome_grouping"]="actual Nanoda verdict; checking panics are refused, not automatically semantically invalid".into();
    }
    write_json(&output.join("report.json"), &report)?;
    Ok(report)
}

fn validate_input(input: &Path) -> Result<Value> {
    let plan: Value = serde_json::from_slice(&fs::read(input.join("plan.json"))?)?;
    if plan["schema"] == "kernel-study-v1" {
        crate::kernel_study::analyze(input)
    } else {
        super::analyze(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_measurement_excludes_parsing_gaps_and_unexecuted_regions() {
        let export = json!({"data":[{"functions":[{"name":"checker","filenames":["/cache/nanoda_lib-abc/rev/src/tc.rs","/cache/nanoda_lib-abc/rev/src/parser.rs"],
            "regions":[[1,1,2,1,3,0,0,0],[3,1,4,1,0,0,0,0],[5,1,6,1,2,1,0,0],[7,1,8,1,2,0,0,3]]}]}]});
        let counts = regions(&export).unwrap();
        assert_eq!(counts.len(), 2);
        assert_eq!(counts.values().filter(|n| **n > 0).count(), 1);
    }

    #[test]
    fn checking_mapping_failures_cannot_be_ignored() {
        assert!(
            check_mapping_diagnostics(
                "warning: 1 functions have mismatched data\nhash-mismatch: _9hashbrown\n"
            )
            .is_ok()
        );
        assert!(check_mapping_diagnostics("hash-mismatch: _10nanoda_lib\n").is_err());
        assert!(check_mapping_diagnostics("hash-mismatch: _10nanoda_lib_6memchr\n").is_err());
        assert!(check_mapping_diagnostics("warning: 1 functions have mismatched data\n").is_err());
        assert!(check_mapping_diagnostics("unexpected warning\n").is_err());
    }
}
