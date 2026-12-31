//! Check eligible sites without a model and sample wrappers per declaration root.

use std::{collections::BTreeMap, fmt::Display, fs, io::Write, path::Path, time::Instant};

use clap::Args;
use serde::Serialize;

use super::{Harness, Kernels, Setup, calibration::setup, require_checker_setup, write_json};
use crate::{
    Result,
    checkers::Verdict,
    lean::{Frontend, Prepared, Root, Site},
    mutator::{Disposition, Outcome, edit},
    sha256,
};

/// Settings for checking eligible sites without a model, serialized into `run.json`.
#[derive(Args, Serialize)]
pub struct SiteCheckConfig {
    #[command(flatten)]
    #[serde(flatten)]
    pub harness: Harness,
    /// Maximum wrappers per declaration and root. Use 0 for round trips only.
    #[arg(long, value_name = "K", default_value_t = 1)]
    pub wrappers: usize,
}

/// Totals for the round trips and sampled wrappers in `sites.jsonl`.
#[derive(Debug, Default, Serialize)]
pub struct SiteCheck {
    pub admitted_seeds: usize,
    pub eligible_sites: usize,
    pub round_trips: BTreeMap<Disposition, usize>,
    pub wrappers_sampled: usize,
    pub wrappers: BTreeMap<Disposition, usize>,
    pub verdicts: BTreeMap<String, BTreeMap<Verdict, usize>>,
    pub leads: usize,
    pub seconds: f64,
}

impl SiteCheck {
    fn unchanged(&self) -> usize {
        self.round_trips
            .get(&Disposition::Unchanged)
            .copied()
            .unwrap_or_default()
    }

    fn exported(&self) -> usize {
        self.wrappers
            .get(&Disposition::Checked)
            .copied()
            .unwrap_or_default()
    }

    fn record(&mut self, row: &SiteRow) -> Result<()> {
        self.eligible_sites += 1;
        *self
            .round_trips
            .entry(row.round_trip.disposition())
            .or_default() += 1;
        if let Some(wrapper) = &row.wrapper {
            self.wrappers_sampled += 1;
            *self
                .wrappers
                .entry(wrapper.outcome.disposition())
                .or_default() += 1;
            if let Some(checked) = wrapper.outcome.checked() {
                require_checker_setup(checked, "while checking a site wrapper")?;
                self.leads += usize::from(checked.lead());
                for (name, verdict) in checked.verdicts() {
                    let counts = self.verdicts.entry(name.to_owned()).or_default();
                    *counts.entry(verdict).or_default() += 1;
                }
            }
        }
        Ok(())
    }
}

impl Display for SiteCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} admitted seeds, {}/{} round trips unchanged, {}/{} wrappers exported, {} leads",
            self.admitted_seeds,
            self.unchanged(),
            self.eligible_sites,
            self.exported(),
            self.wrappers_sampled,
            self.leads
        )
    }
}

#[derive(Serialize)]
struct SiteRow<'a> {
    parent: &'a str,
    seed: &'a str,
    site: &'a Site,
    round_trip: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    wrapper: Option<Wrapper>,
}

/// A site's trivial reply, checked as any other: the original subterm, unchanged,
/// bound by a `let`.
#[derive(Serialize)]
struct Wrapper {
    reply: String,
    #[serde(flatten)]
    outcome: Outcome,
}

impl Wrapper {
    fn check(
        kernels: &Kernels,
        frontend: &mut Frontend,
        output: &Path,
        parent: &str,
        prepared: &Prepared,
    ) -> Result<Self> {
        // `(e :)` elaborates a term by itself, as the worker does with a reply,
        // and `@y` stops Lean inserting implicit arguments; `max (l) 0` wraps a
        // universe level in a distinct expression for the same universe.
        let reply = if prepared.site.is_level() {
            format!("max ({}) 0", prepared.original)
        } else {
            format!("let y := ({} :); @y", prepared.original)
        };
        let outcome = match edit(frontend, parent, &prepared.site, &reply) {
            Err(outcome) => outcome,
            Ok(bytes) => {
                let mutant = sha256(&bytes);
                let path = output.join("inputs").join(format!("{mutant}.ndjson"));
                fs::write(path, &bytes)?;
                let comparisons =
                    kernels.comparisons(frontend, parent, &prepared.site.declaration)?;
                let checked = Box::new(kernels.check(&bytes, &comparisons)?);
                Outcome::Checked {
                    mutant,
                    checked,
                    whole: None,
                }
            }
        };
        Ok(Self { reply, outcome })
    }
}

/// What becomes of the site's original term as a reply.
fn round_trip(frontend: &mut Frontend, parent: &str, prepared: &Prepared) -> Outcome {
    edit(frontend, parent, &prepared.site, &prepared.original)
        .err()
        .unwrap_or_else(|| Outcome::failed("the original term produced an export"))
}

fn sample_indices(n: usize, k: usize) -> impl Iterator<Item = usize> {
    let count = k.min(n);
    (0..count).map(move |i| i * n / count)
}

fn sample_wrappers(group: &[Prepared], k: usize) -> Vec<bool> {
    let mut sampled = vec![false; group.len()];
    for root in [Root::Type, Root::Value] {
        for is_level in [false, true] {
            let indices: Vec<_> = group
                .iter()
                .enumerate()
                .filter_map(|(i, p)| {
                    (p.site.root == root && p.site.is_level() == is_level).then_some(i)
                })
                .collect();
            for i in sample_indices(indices.len(), k) {
                sampled[indices[i]] = true;
            }
        }
    }
    sampled
}

/// Checks every admitted site's original term and a sample of trivial wrappers.
pub fn check_sites(config: &SiteCheckConfig) -> Result<SiteCheck> {
    let started = Instant::now();
    let Setup {
        mut parents,
        kernels,
        seeds,
        ..
    } = setup(config, &config.harness, None)?;
    let output = &config.harness.output;
    let mut log = fs::File::create(output.join("sites.jsonl"))?;
    let mut totals = SiteCheck {
        admitted_seeds: seeds.len(),
        verdicts: kernels
            .checkers
            .names()
            .map(|name| (name.to_owned(), BTreeMap::new()))
            .collect(),
        ..SiteCheck::default()
    };
    for (name, export) in seeds {
        let parent = &export.sha256;
        for group in &parents.entries[parent] {
            for (prepared, sampled) in group.iter().zip(sample_wrappers(group, config.wrappers)) {
                let row = SiteRow {
                    parent,
                    seed: &name,
                    site: &prepared.site,
                    round_trip: round_trip(&mut parents.frontend, parent, prepared),
                    wrapper: sampled
                        .then(|| {
                            Wrapper::check(
                                &kernels,
                                &mut parents.frontend,
                                output,
                                parent,
                                prepared,
                            )
                        })
                        .transpose()?,
                };
                let mut line = serde_json::to_vec(&row)?;
                line.push(b'\n');
                log.write_all(&line)?;
                totals.record(&row)?;
            }
        }
    }
    fs::remove_dir_all(&kernels.work)?;
    totals.seconds = started.elapsed().as_secs_f64();
    write_json(&output.join("check.json"), &totals)?;
    if totals.unchanged() != totals.eligible_sites || totals.exported() != totals.wrappers_sampled {
        return Err(format!("site check failed: {totals}. See sites.jsonl").into());
    }
    Ok(totals)
}

#[cfg(test)]
mod tests {
    use super::sample_indices;

    #[test]
    fn samples_are_evenly_spaced_and_distinct() {
        assert!(sample_indices(8, 3).eq([0, 2, 5]));
        assert!(sample_indices(4, 1).eq([0]));
        assert!(sample_indices(3, usize::MAX).eq([0, 1, 2]));
        assert!(sample_indices(0, 3).next().is_none());
        assert!(sample_indices(3, 0).next().is_none());
    }
}
