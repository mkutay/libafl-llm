//! Check trivial wrappers for both commands and measure the floor of a campaign.

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::Path,
};

use serde::Serialize;

use super::{Kernels, require_checker_setup, write_json};
use crate::{
    Result,
    checkers::{Checked, Verdict},
    lean::{Frontend, Parents, Prepared, Site},
    mutator::{Attempt, Disposition, edit},
    sha256,
    summary::TrivialFloor,
};

/// The reply whose regions form the trivial floor: the original subterm,
/// unchanged, bound by a `let`. `(e :)` elaborates it by itself, as the worker
/// does with a reply, and `@y` stops Lean inserting implicit arguments.
fn wrapper(original: &str) -> String {
    format!("let y := ({original} :); @y")
}

/// `floor.json`: the template, the floor's regions and every wrapped site.
#[derive(Serialize)]
struct Floor<'a> {
    template: String,
    /// Regions beyond the seeds that accepted wrappers reach.
    regions: &'a BTreeSet<u32>,
    /// Sites whose wrapper the official kernel did not settle.
    incomplete_sites: usize,
    sites: Vec<FloorSite<'a>>,
}

/// The wrapper of one visited site, checked as a reply would be.
#[derive(Serialize)]
struct FloorSite<'a> {
    parent: &'a str,
    site: &'a Site,
    #[serde(flatten)]
    wrapper: Wrapper,
}

#[derive(Serialize)]
pub(super) struct Wrapper {
    reply: String,
    pub(super) disposition: Disposition,
    error: Option<String>,
    /// The SHA-256 of the wrapped export, saved in `inputs/`.
    mutant: Option<String>,
    pub(super) checked: Option<Checked>,
}

impl Kernels {
    pub(super) fn check_wrapper(
        &self,
        frontend: &mut Frontend,
        output: &Path,
        parent: &str,
        prepared: &Prepared,
    ) -> Result<Wrapper> {
        let reply = wrapper(&prepared.original);
        match edit(frontend, parent, &prepared.site, &reply) {
            Err((disposition, error)) => Ok(Wrapper {
                reply,
                disposition,
                error,
                mutant: None,
                checked: None,
            }),
            Ok(bytes) => {
                let hash = sha256(&bytes);
                fs::write(output.join("inputs").join(format!("{hash}.ndjson")), &bytes)?;
                let checked = self.check(&bytes, parent)?;
                Ok(Wrapper {
                    reply,
                    disposition: Disposition::Checked,
                    error: None,
                    mutant: Some(hash),
                    checked: Some(checked),
                })
            }
        }
    }
}

/// Checks the wrapper of every distinct visited site and writes `floor.json`.
/// The regions beyond `baseline` that accepted wrappers reach are the ones the
/// measure does not credit to replies at the same visits. A wrapper that the
/// official kernel rejects adds none, as a rejected reply would not. One that
/// it neither accepts with a complete profile nor rejects leaves the floor
/// incomplete at its site.
pub(super) fn trivial_floor(
    attempts: &[Attempt],
    parents: &mut Parents,
    executor: &Kernels,
    output: &Path,
    baseline: &BTreeSet<u32>,
) -> Result<TrivialFloor> {
    let mut regions = BTreeSet::new();
    let mut incomplete_sites = 0;
    let mut visited = HashSet::new();
    let mut sites = Vec::new();
    for attempt in attempts {
        if !visited.insert((&attempt.parent, &attempt.site)) {
            continue;
        }
        let prepared = parents
            .entries
            .get(&attempt.parent)
            .and_then(|targets| targets.iter().flatten().find(|p| p.site == attempt.site))
            .ok_or("a visited site was not prepared")?;
        let wrapper =
            executor.check_wrapper(&mut parents.frontend, output, &attempt.parent, prepared)?;
        let settled = match &wrapper.checked {
            Some(checked) => {
                require_checker_setup(checked, "while checking the trivial floor")?;
                match (checked.official.verdict, &checked.coverage) {
                    (Verdict::Accepted, Some(profile)) if profile.complete => {
                        regions.extend(profile.regions.iter().filter(|r| !baseline.contains(*r)));
                        true
                    }
                    (verdict, _) => verdict == Verdict::Rejected,
                }
            }
            None => false,
        };
        incomplete_sites += usize::from(!settled);
        sites.push(FloorSite {
            parent: &attempt.parent,
            site: &attempt.site,
            wrapper,
        });
    }
    let floor = Floor {
        template: wrapper("orig"),
        regions: &regions,
        incomplete_sites,
        sites,
    };
    write_json(&output.join("floor.json"), &floor)?;
    Ok(TrivialFloor {
        regions,
        incomplete_sites,
    })
}
