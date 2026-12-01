//! Counterfactual admission of fixed observations. No target or model execution.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::{
    Outcome,
    synthesis_trace::{CacheTrace, bucket},
};

/// An already measured candidate, in its recorded evaluation order.
#[derive(Clone, Debug)]
pub struct Sample {
    pub choice: String,
    pub trace: CacheTrace,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    AcceptanceOnly,
    EventPresence,
    CountFeatureUnion,
    JointCountProfile,
}

impl Policy {
    pub fn name(self) -> &'static str {
        match self {
            Self::AcceptanceOnly => "acceptance_only",
            Self::EventPresence => "event_presence",
            Self::CountFeatureUnion => "count_feature_union",
            Self::JointCountProfile => "joint_count_profile",
        }
    }
}

/// Indices retained by an offline policy. The live campaign still uses LibAFL.
pub fn replay(samples: &[Sample], policy: Policy) -> Vec<usize> {
    let mut seen = BTreeSet::new();
    let mut retained = Vec::new();
    for (i, sample) in samples.iter().enumerate() {
        let trace = &sample.trace;
        let mut active = BTreeSet::new();
        if trace.new_queries + trace.cached_queries > 0 && trace.unrecognized_events == 0 {
            match policy {
                Policy::JointCountProfile => {
                    active.insert((bucket(trace.new_queries), bucket(trace.cached_queries)));
                }
                Policy::CountFeatureUnion => {
                    for (index, value) in trace.features().iter().enumerate() {
                        if *value != 0 {
                            active.insert((index, 0));
                        }
                    }
                }
                _ => {
                    if trace.new_queries > 0 {
                        active.insert((0, 0));
                    }
                    if trace.cached_queries > 0 {
                        active.insert((1, 0));
                    }
                }
            }
        }
        let keep = match policy {
            Policy::AcceptanceOnly => sample.outcome == Outcome::ExitZero,
            _ => !active.is_subset(&seen),
        };
        if keep {
            seen.extend(active);
            retained.push(i);
        }
    }
    retained
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub policy: Policy,
    pub retained: usize,
    pub rejected_retained: usize,
    pub represented_exact_count_profiles: usize,
    pub choices: Vec<String>,
}

pub fn compare(samples: &[Sample]) -> Vec<Comparison> {
    [
        Policy::AcceptanceOnly,
        Policy::EventPresence,
        Policy::CountFeatureUnion,
        Policy::JointCountProfile,
    ]
    .into_iter()
    .map(|policy| {
        let kept: Vec<_> = replay(samples, policy)
            .into_iter()
            .map(|i| &samples[i])
            .collect();
        Comparison {
            policy,
            retained: kept.len(),
            rejected_retained: kept
                .iter()
                .filter(|s| s.outcome == Outcome::DiagnosticRejection)
                .count(),
            represented_exact_count_profiles: kept
                .iter()
                .map(|s| (s.trace.new_queries, s.trace.cached_queries))
                .collect::<BTreeSet<_>>()
                .len(),
            choices: kept.iter().map(|s| s.choice.clone()).collect(),
        }
    })
    .collect()
}

/// Avoid factorial work when a future fixture grows beyond this small pilot.
pub const EXHAUSTIVE_CANDIDATE_LIMIT: usize = 9;

#[derive(Debug, Serialize)]
pub struct OrderAnalysis {
    pub kind: &'static str,
    pub orders: usize,
    pub retained_size_histogram: BTreeMap<usize, usize>,
    pub admission_counts: BTreeMap<String, usize>,
    pub orders_with_rejected_retained_candidate: usize,
}

/// Fix the initial sample and enumerate all orders of the remaining samples.
/// Returns None beyond the documented limit; this never runs Lean.
pub fn exhaustive_orders(samples: &[Sample]) -> Option<OrderAnalysis> {
    if samples.is_empty() || samples.len() > EXHAUSTIVE_CANDIDATE_LIMIT {
        return None;
    }
    let mut analysis = OrderAnalysis {
        kind: "offline enumeration of fixed observations; not new executions or sampling probabilities",
        orders: 0,
        retained_size_histogram: BTreeMap::new(),
        admission_counts: samples.iter().map(|s| (s.choice.clone(), 0)).collect(),
        orders_with_rejected_retained_candidate: 0,
    };
    fn visit(samples: &mut [Sample], start: usize, analysis: &mut OrderAnalysis) {
        if start == samples.len() {
            let kept = replay(samples, Policy::CountFeatureUnion);
            analysis.orders += 1;
            *analysis
                .retained_size_histogram
                .entry(kept.len())
                .or_default() += 1;
            for &index in &kept {
                *analysis
                    .admission_counts
                    .get_mut(&samples[index].choice)
                    .unwrap() += 1;
            }
            analysis.orders_with_rejected_retained_candidate += usize::from(
                kept.iter()
                    .any(|&i| samples[i].outcome == Outcome::DiagnosticRejection),
            );
            return;
        }
        for i in start..samples.len() {
            samples.swap(start, i);
            visit(samples, start + 1, analysis);
            samples.swap(start, i);
        }
    }
    visit(&mut samples.to_vec(), 1, &mut analysis);
    Some(analysis)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<Sample> {
        [
            ("global_again", 1, 1, true),
            ("bypass", 1, 0, true),
            ("two_queries", 2, 1, true),
            ("local_nat", 2, 0, true),
            ("identity_type", 2, 0, false),
            ("missing_bool", 2, 0, false),
            ("local_bool", 2, 0, true),
            ("zero_instance_size", 2, 0, false),
        ]
        .into_iter()
        .map(|(id, new_queries, cached_queries, accepted)| Sample {
            choice: id.into(),
            trace: CacheTrace {
                new_queries,
                cached_queries,
                unrecognized_events: 0,
            },
            outcome: if accepted {
                Outcome::ExitZero
            } else {
                Outcome::DiagnosticRejection
            },
        })
        .collect()
    }

    #[test]
    fn policies_distinguish_acceptance_event_presence_union_and_joint_profiles() {
        let rows = compare(&samples());
        assert_eq!(
            rows.iter().map(|r| r.retained).collect::<Vec<_>>(),
            [5, 1, 2, 4]
        );
        assert_eq!(rows[2].choices, ["global_again", "two_queries"]);
        assert_eq!(
            rows[3].choices,
            ["global_again", "bypass", "two_queries", "local_nat"]
        );
    }

    #[test]
    fn exact_orders_show_the_lost_profile_and_order_dependent_representative() {
        let result = exhaustive_orders(&samples()).unwrap();
        assert_eq!(result.orders, 5040);
        assert_eq!(result.retained_size_histogram, BTreeMap::from([(2, 5040)]));
        assert_eq!(result.admission_counts["global_again"], 5040);
        assert_eq!(result.admission_counts["bypass"], 0);
        assert_eq!(result.admission_counts["two_queries"], 840);
        assert_eq!(result.orders_with_rejected_retained_candidate, 2520);
        let mut too_many = samples();
        too_many.extend(samples());
        assert!(exhaustive_orders(&too_many).is_none());
    }
}
