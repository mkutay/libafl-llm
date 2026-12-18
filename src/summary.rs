//! What a run reports: the totals of its requests, overall and for each intent.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    arms::{Arm, Intent},
    checkers::Verdict,
    coverage::{self, Region},
    mutator::{Attempt, Disposition},
};

/// `summary.json`: the totals of the run, and of each intent's requests.
#[derive(Debug, Serialize, Deserialize)]
pub struct Summary {
    #[serde(flatten)]
    pub totals: Totals,
    pub intents: BTreeMap<Intent, Totals>,
    pub arm: Arm,
    /// The corpus size at the end.
    pub corpus: usize,
    pub leads: usize,
    pub reproduced_leads: usize,
    /// Whether the model's digest was the same at the end.
    pub model_unchanged: bool,
    pub seconds: f64,
}

/// Counts of dispositions, verdicts and kernel errors, coverage, cost,
/// tokens and time.
#[derive(Debug, Serialize, Deserialize)]
pub struct Totals {
    pub requests: usize,
    pub dispositions: BTreeMap<Disposition, usize>,
    /// Counts of verdict combinations, labelled by checker name.
    pub verdicts: BTreeMap<String, usize>,
    pub kernel_errors: BTreeMap<String, usize>,
    pub admitted: usize,
    pub coverage: CoverageTotals,
    pub cost: CostTotals,
    /// Totals from requests with both token counts.
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    /// Model requests missing either count, including requests with no reply.
    #[serde(default)]
    pub requests_missing_tokens: usize,
    pub request_seconds: f64,
    pub checker_seconds: f64,
}

/// Kernel region counts relative to the seed baseline.
#[derive(Debug, Serialize, Deserialize)]
pub struct CoverageTotals {
    pub kernel_regions: usize,
    pub reporting_regions: usize,
    pub seed_regions: usize,
    /// New regions reached by exports the official kernel accepted.
    pub new_regions: usize,
    /// New regions reached by any completed run, excluding exception reporting.
    pub new_checking_regions: usize,
    /// Runs whose incomplete profiles were excluded from the region counts.
    pub partial_runs: usize,
}

/// The official checker's cost: kernel region executions of complete runs,
/// time and timeouts.
#[derive(Debug, Serialize, Deserialize)]
pub struct CostTotals {
    pub kernel_executions_median: Option<u64>,
    pub kernel_executions_max: Option<u64>,
    pub official_seconds_median: Option<f64>,
    pub official_seconds_max: Option<f64>,
    pub official_timeouts: usize,
}

/// The totals of these attempts. Partial profiles count neither as regions
/// nor as kernel work.
pub(crate) fn totals(
    attempts: &[&Attempt],
    baseline: &BTreeSet<u32>,
    catalog: &[Region],
) -> Totals {
    let mut dispositions = BTreeMap::new();
    let mut verdicts = BTreeMap::new();
    let mut kernel_errors = BTreeMap::new();
    let (mut accepted, mut reached, mut partial) = (BTreeSet::new(), BTreeSet::new(), 0);
    let (mut seconds, mut executions, mut timeouts) = (Vec::new(), Vec::new(), 0);
    let (mut prompt_tokens, mut output_tokens, mut requests_missing_tokens) = (0, 0, 0);
    let (mut request_seconds, mut checker_seconds) = (0.0, 0.0);
    for attempt in attempts {
        *dispositions.entry(attempt.disposition).or_insert(0) += 1;
        request_seconds += attempt.seconds;
        if let Some([prompt, output]) = attempt.tokens {
            prompt_tokens += prompt;
            output_tokens += output;
        } else {
            requests_missing_tokens += 1;
        }
        let Some(checked) = &attempt.checked else {
            continue;
        };
        let names = checked
            .verdicts()
            .map(|(name, verdict)| format!("{name}={verdict:?}"))
            .collect::<Vec<_>>()
            .join("/");
        *verdicts.entry(names).or_insert(0) += 1;
        if let Some(error) = &checked.kernel_error {
            *kernel_errors.entry(error.clone()).or_insert(0) += 1;
        }
        checker_seconds += checked
            .results()
            .map(|(_, result)| result.seconds)
            .sum::<f64>();
        seconds.push(checked.official.seconds);
        timeouts += usize::from(checked.official.verdict == Verdict::Timeout);
        match &checked.coverage {
            Some(coverage) if coverage.complete => {
                executions.push(coverage.executions);
                if checked.official.verdict == Verdict::Accepted {
                    accepted.extend(&coverage.regions);
                }
                reached.extend(&coverage.regions);
            }
            _ => partial += 1,
        }
    }
    seconds.sort_by(f64::total_cmp);
    executions.sort_unstable();
    let reports = |region: &&u32| coverage::reports(&catalog[**region as usize]);
    Totals {
        requests: attempts.len(),
        dispositions,
        verdicts,
        kernel_errors,
        admitted: attempts.iter().filter(|attempt| attempt.admitted).count(),
        coverage: CoverageTotals {
            kernel_regions: catalog.len(),
            reporting_regions: catalog.iter().filter(|r| coverage::reports(r)).count(),
            seed_regions: baseline.len(),
            new_regions: accepted.difference(baseline).count(),
            new_checking_regions: reached.difference(baseline).filter(|r| !reports(r)).count(),
            partial_runs: partial,
        },
        cost: CostTotals {
            kernel_executions_median: executions.get(executions.len() / 2).copied(),
            kernel_executions_max: executions.last().copied(),
            official_seconds_median: seconds.get(seconds.len() / 2).copied(),
            official_seconds_max: seconds.last().copied(),
            official_timeouts: timeouts,
        },
        prompt_tokens,
        output_tokens,
        requests_missing_tokens,
        request_seconds,
        checker_seconds,
    }
}
