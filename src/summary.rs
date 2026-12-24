//! What a run reports: the totals of its requests, overall and for each intent.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    arms::Intent,
    checkers::{Checked, Verdict},
    coverage::{self, Region},
    mutator::{Attempt, Disposition},
};

/// `summary.json`: the totals of the run, and of each intent's requests.
#[derive(Debug, Serialize, Deserialize)]
pub struct Summary {
    #[serde(flatten)]
    pub totals: Totals,
    pub intents: BTreeMap<Intent, Totals>,
    pub kernel_regions: usize,
    pub reporting_regions: usize,
    pub seed_regions: usize,
    /// Regions beyond the seeds that the trivial floor reaches.
    pub floor_regions: usize,
    /// Visited sites whose wrapper the official kernel neither accepted with
    /// a complete profile nor rejected: it did not elaborate, the worker
    /// failed or the check did not finish. Unless this is 0, the floor may miss
    /// regions, and `new_regions_beyond_floor` is an upper bound.
    pub floor_incomplete_sites: usize,
    /// The corpus size at the end.
    pub corpus: usize,
    pub leads: usize,
    pub reproduced_leads: usize,
    /// Whether the model's digest was the same at the end, if it could be read.
    pub model_unchanged: Option<bool>,
    pub seconds: f64,
}

/// Measurements over a group of model requests.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Totals {
    pub requests: usize,
    pub dispositions: BTreeMap<Disposition, usize>,
    /// Counts of verdict combinations, labelled by checker name.
    pub verdicts: BTreeMap<String, usize>,
    pub admitted: usize,
    pub coverage: CoverageTotals,
    pub official_timeouts: usize,
    /// Totals from requests with both token counts.
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    /// Model requests missing either count, including requests with no reply.
    pub requests_missing_tokens: usize,
    pub request_seconds: f64,
    pub checker_seconds: f64,
}

/// Kernel region counts relative to the seed baseline.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct CoverageTotals {
    /// New regions reached by exports the official kernel accepted.
    pub new_regions: usize,
    /// Of those, the regions that the trivial floor does not reach.
    pub new_regions_beyond_floor: usize,
    /// New regions reached by any completed run, excluding exception reporting.
    pub new_checking_regions: usize,
    /// Runs whose incomplete profiles were excluded from the region counts.
    pub partial_runs: usize,
}

/// Regions the coverage measures do not credit: the seeds' and, for the
/// primary measure, the trivial floor's.
pub(crate) struct Known<'a> {
    pub(crate) seeds: &'a BTreeSet<u32>,
    pub(crate) floor: &'a TrivialFloor,
}

/// The regions beyond the seeds that accepted wrappers of the visited sites
/// reach, and the number of visited sites whose wrapper adds nothing because
/// the official kernel did not settle it.
pub(crate) struct TrivialFloor {
    pub(crate) regions: BTreeSet<u32>,
    pub(crate) incomplete_sites: usize,
}

/// A lead in `leads.json`, with up to two repeat checks of the same export.
#[derive(Serialize)]
pub(crate) struct Lead<'a> {
    pub(crate) request: usize,
    pub(crate) mutant: String,
    pub(crate) checked: &'a Checked,
    pub(crate) repeats: Vec<Checked>,
    pub(crate) reproduced: bool,
}

impl Summary {
    pub(crate) fn new(
        attempts: &[Attempt],
        known: &Known<'_>,
        catalog: &[Region],
        leads: &[Lead<'_>],
        corpus: usize,
        model_unchanged: Option<bool>,
        seconds: f64,
    ) -> Self {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for attempt in attempts {
            groups
                .entry(attempt.request.intent)
                .or_default()
                .push(attempt);
        }
        Self {
            totals: totals(attempts, known, catalog),
            intents: groups
                .into_iter()
                .map(|(intent, attempts)| (intent, totals(attempts, known, catalog)))
                .collect(),
            kernel_regions: catalog.len(),
            reporting_regions: catalog.iter().filter(|r| coverage::reports(r)).count(),
            seed_regions: known.seeds.len(),
            floor_regions: known.floor.regions.len(),
            floor_incomplete_sites: known.floor.incomplete_sites,
            corpus,
            leads: leads.len(),
            reproduced_leads: leads.iter().filter(|lead| lead.reproduced).count(),
            model_unchanged,
            seconds,
        }
    }
}

fn totals<'a>(
    attempts: impl IntoIterator<Item = &'a Attempt>,
    known: &Known<'_>,
    catalog: &[Region],
) -> Totals {
    let mut totals = Totals::default();
    let (mut accepted, mut reached) = (BTreeSet::new(), BTreeSet::new());
    for Attempt {
        request,
        outcome,
        admitted,
    } in attempts
    {
        totals.requests += 1;
        totals.admitted += usize::from(*admitted);
        *totals
            .dispositions
            .entry(outcome.disposition())
            .or_default() += 1;
        totals.request_seconds += request.seconds;
        if let Some([prompt, output]) = request.tokens {
            totals.prompt_tokens += prompt;
            totals.output_tokens += output;
        } else {
            totals.requests_missing_tokens += 1;
        }
        let Some(checked) = outcome.checked() else {
            continue;
        };
        let names = checked
            .verdicts()
            .map(|(name, verdict)| format!("{name}={verdict:?}"))
            .collect::<Vec<_>>()
            .join("/");
        *totals.verdicts.entry(names).or_default() += 1;
        totals.checker_seconds += checked
            .results()
            .map(|(_, result)| result.seconds)
            .sum::<f64>();
        totals.official_timeouts += usize::from(checked.official.verdict == Verdict::Timeout);
        match &checked.coverage {
            Some(coverage) if coverage.complete => {
                if checked.official.verdict == Verdict::Accepted {
                    accepted.extend(&coverage.regions);
                }
                reached.extend(&coverage.regions);
            }
            _ => totals.coverage.partial_runs += 1,
        }
    }
    totals.coverage.new_regions = accepted.difference(known.seeds).count();
    totals.coverage.new_regions_beyond_floor = accepted
        .difference(known.seeds)
        .filter(|region| !known.floor.regions.contains(region))
        .count();
    totals.coverage.new_checking_regions = reached
        .difference(known.seeds)
        .filter(|&&region| !coverage::reports(&catalog[region as usize]))
        .count();
    totals
}
