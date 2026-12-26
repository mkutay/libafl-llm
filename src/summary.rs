//! What a run reports: the totals of its requests, overall and for each intent.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    arms::Intent,
    checkers::{Checked, Verdict},
    mutator::{Attempt, Disposition, Outcome},
};

/// `summary.json`: the totals of the run, and of each intent's requests.
#[derive(Debug, Serialize, Deserialize)]
pub struct Summary {
    #[serde(flatten)]
    pub totals: Totals,
    pub intents: BTreeMap<Intent, Totals>,
    pub kernel_regions: usize,
    pub seed_regions: usize,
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
    /// Kernel regions beyond the seeds that accepted mutants reached.
    pub new_regions: usize,
    /// Checks that ended without a complete profile, which add no regions.
    pub partial_runs: usize,
    pub official_timeouts: usize,
    /// Totals from requests with both token counts.
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    /// Model requests missing either count, including requests with no reply.
    pub requests_missing_tokens: usize,
    pub request_seconds: f64,
    pub checker_seconds: f64,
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
        kernel_regions: usize,
        baseline: &BTreeSet<u32>,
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
            totals: totals(attempts, baseline),
            intents: groups
                .into_iter()
                .map(|(intent, attempts)| (intent, totals(attempts, baseline)))
                .collect(),
            kernel_regions,
            seed_regions: baseline.len(),
            corpus,
            leads: leads.len(),
            reproduced_leads: leads.iter().filter(|lead| lead.reproduced).count(),
            model_unchanged,
            seconds,
        }
    }
}

fn totals<'a>(attempts: impl IntoIterator<Item = &'a Attempt>, baseline: &BTreeSet<u32>) -> Totals {
    let mut totals = Totals::default();
    let mut accepted = BTreeSet::new();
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
        let Outcome::Checked { checked, whole, .. } = outcome else {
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
            .chain(whole.iter().flat_map(|check| check.results()))
            .map(|(_, result)| result.seconds)
            .sum::<f64>();
        totals.official_timeouts += usize::from(checked.official.verdict == Verdict::Timeout);
        match &checked.coverage {
            Some(coverage) if coverage.complete => {
                if checked.official.verdict == Verdict::Accepted {
                    accepted.extend(&coverage.regions);
                }
            }
            _ => totals.partial_runs += 1,
        }
    }
    totals.new_regions = accepted.difference(baseline).count();
    totals
}
