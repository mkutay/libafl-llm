//! Record the run, validate the controls and profile the admitted seeds.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
    time::Duration,
};

use serde::Serialize;
use serde_json::{Value, json};

use super::{Harness, Kernels, Setup, require_checker_setup, write_json};
use crate::{
    Result,
    checkers::{Checkers, Verdict},
    coverage::Profiler,
    lean::{Frontend, Parents},
    model::Model,
    seed::{self, LeanSource},
    sha256,
    toolchain::Toolchains,
};

#[derive(Serialize)]
struct RunRecord<'a, C> {
    schema_version: u32,
    #[serde(flatten)]
    config: &'a C,
    seed_revision: Option<&'a str>,
    control_revision: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_digest: Option<&'a str>,
    frontend: Value,
    checkers: &'a Checkers,
    coverage: &'a Profiler,
    version: &'static str,
}

/// Records the run and calibrates the controls and seeds.
pub(super) fn setup(
    config: &impl Serialize,
    harness: &Harness,
    model: Option<&dyn Model>,
) -> Result<Setup> {
    let candidates = seed::load(&harness.seeds, &harness.group)?;
    let controls = seed::load(&harness.controls, "")?;
    let toolchains = Toolchains::open(&harness.lean, harness.release.as_deref(), &harness.kernel)?;
    let checkers = Checkers::new(
        &toolchains,
        Duration::from_millis(harness.checker_timeout_ms),
    )?;
    let model_digest = model.map(Model::digest).transpose()?;

    let worker_timeout = Duration::from_millis(harness.worker_timeout_ms);
    let parents = Parents {
        frontend: Frontend::new(&toolchains.lean.directory, worker_timeout)?,
        entries: Default::default(),
    };
    let output = &harness.output;
    let record = RunRecord {
        schema_version: 9,
        config,
        seed_revision: candidates.revision.as_deref(),
        control_revision: controls.revision.as_deref(),
        model_digest: model_digest.as_deref(),
        frontend: parents.frontend.describe()?,
        checkers: &checkers,
        coverage: &checkers.profiler,
        version: env!("CARGO_PKG_VERSION"),
    };
    create_run_dir(output)?;
    write_json(&output.join("run.json"), &record)?;

    let mut run = Setup {
        parents,
        kernels: Kernels {
            checkers,
            work: output.join("work"),
            compared: Default::default(),
            parts: Default::default(),
            part_log: fs::File::create(output.join("parts.jsonl"))?,
        },
        seeds: Vec::new(),
        profiles: Default::default(),
        model_digest,
    };
    let (mut seed_log, mut control_log) = (Vec::new(), Vec::new());
    let calibration = run
        .validate_checkers(&controls.entries, &mut control_log)
        .and_then(|()| run.calibrate_seeds(candidates.entries, output, &mut seed_log));
    // Keep the diagnostics even when validation fails or no seeds qualify.
    write_json(
        &output.join("calibration.json"),
        &BTreeMap::from([("seeds", seed_log), ("controls", control_log)]),
    )?;
    write_json(
        &output.join("regions.json"),
        run.kernels.checkers.profiler.regions(),
    )?;
    calibration?;
    Ok(run)
}

/// Creates the run's new output directory and its subdirectories.
fn create_run_dir(output: &Path) -> Result<()> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    for directory in ["inputs", "work"] {
        fs::create_dir(output.join(directory))?;
    }
    Ok(())
}

/// Fills `row` of `calibration.json` with `step`, then logs it, with the error
/// if `step` failed, so that the log shows how far each input got.
fn logged<T>(
    log: &mut Vec<Value>,
    mut row: Value,
    step: impl FnOnce(&mut Value) -> Result<T>,
) -> Result<T> {
    let result = step(&mut row);
    if let Err(error) = &result {
        row["error"] = json!(error.to_string());
    }
    log.push(row);
    result
}

impl Setup {
    /// Require rejection of the negative controls and a parse error on a broken row.
    fn validate_checkers(
        &mut self,
        fixtures: &[LeanSource],
        controls: &mut Vec<Value>,
    ) -> Result<()> {
        let checkers = &self.kernels.checkers;
        let work = &self.kernels.work;
        let mut sound = true;
        let all = checkers.comparisons();
        let mut malformed = None;
        for fixture in fixtures {
            let row =
                json!({"name": fixture.name, "source_sha256": fixture.sha256, "checked": null});
            let export = logged(controls, row, |row| {
                let export = self.parents.frontend.export(fixture)?;
                row["sha256"] = json!(export.sha256);
                let checked = checkers.check(&export.bytes, work, &all)?;
                row["checked"] = json!(checked);
                require_checker_setup(&checked, format_args!("on control {}", fixture.name))?;
                sound &= checked.verdicts().all(|(_, v)| v == Verdict::Rejected);
                Ok(export)
            })?;
            // A valid header followed by a broken row must be a parse error everywhere.
            if malformed.is_none() {
                let header = export
                    .bytes
                    .split(|byte| *byte == b'\n')
                    .next()
                    .unwrap_or_default();
                malformed = Some([header, b"\n{\n".as_slice()].concat());
            }
        }
        let malformed = malformed.ok_or("missing rejection controls")?;
        let row = json!({"name": "malformed", "sha256": sha256(&malformed), "checked": null});
        logged(controls, row, |row| {
            let checked = checkers.check(&malformed, work, &all)?;
            row["checked"] = json!(checked);
            require_checker_setup(&checked, "on the malformed control")?;
            sound &= checked.verdicts().all(|(_, v)| v == Verdict::ParseError);
            Ok(())
        })?;
        if !sound {
            return Err(
                "an oracle control was not refused as expected; see calibration.json".into(),
            );
        }
        Ok(())
    }

    /// Admit the first copy of each editable export that the official kernel
    /// accepts, whatever the comparison checkers say.
    fn calibrate_seeds(
        &mut self,
        candidates: Vec<LeanSource>,
        output: &Path,
        log: &mut Vec<Value>,
    ) -> Result<()> {
        let parents = &mut self.parents;
        let checkers = &self.kernels.checkers;
        let compared = self.kernels.compared.get_mut();
        let all = checkers.comparisons();
        let mut seen = HashSet::new();
        for source in candidates {
            let row = json!({
                "name": source.name, "source_sha256": source.sha256, "checked": null, "admitted": false,
            });
            logged(log, row, |row| {
                let seed = parents.frontend.export(&source)?;
                row["sha256"] = json!(seed.sha256);
                if !seen.insert(seed.sha256.clone()) {
                    row["skipped"] = json!({"reason": "duplicate"});
                    return Ok(());
                }
                let checked = checkers.check(&seed.bytes, &self.kernels.work, &all)?;
                row["checked"] = json!(checked);
                require_checker_setup(&checked, format_args!("on seed {}", source.name))?;
                if checked.official.verdict != Verdict::Accepted {
                    return Ok(());
                }
                let sites = parents.frontend.inspect()?;
                row["targets"] = json!(sites.targets);
                row["sites"] = json!(sites.sites);
                let eligible = parents.admit(&seed.sha256, sites.eligible)?;
                row["eligible_targets"] = json!(eligible.targets);
                row["eligible_sites"] = json!(eligible.sites);
                if eligible.sites == 0 {
                    row["skipped"] = json!({"reason": "no_eligible_sites"});
                    return Ok(());
                }
                fs::write(
                    output.join(format!("inputs/{}.ndjson", seed.sha256)),
                    &seed.bytes,
                )?;
                compared.insert(seed.sha256.clone(), checked.accepted_by());
                if let Some(coverage) = checked.coverage {
                    self.profiles.insert(seed.sha256.clone(), coverage.regions);
                }
                self.seeds.push((source.name, seed));
                row["admitted"] = json!(true);
                Ok(())
            })?;
        }
        eprintln!(
            "Seed calibration ({} selected, {} admitted)",
            log.len(),
            self.seeds.len()
        );
        if self.seeds.is_empty() {
            return Err(
                "no seed has a site and is accepted by the official kernel, see calibration.json"
                    .into(),
            );
        }
        Ok(())
    }
}
