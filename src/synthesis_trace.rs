//! Counts cache-only synthesis events from the pinned Lean trace format.
//! These features describe trace activity, not branch or source coverage.

use serde::{Deserialize, Serialize};

pub const FEATURE_COUNT: usize = 16;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct CacheTrace {
    pub new_queries: usize,
    pub cached_queries: usize,
    pub unrecognized_events: usize,
}

impl CacheTrace {
    pub fn parse(stdout: &str) -> Self {
        let mut result = Self::default();
        for line in stdout.lines() {
            if let Some(event) = line
                .trim_start()
                .strip_prefix("[Meta.synthInstance.cache] ")
            {
                if event.starts_with("new: ") {
                    result.new_queries += 1;
                } else if event.starts_with("cached: ") {
                    result.cached_queries += 1;
                } else {
                    result.unrecognized_events += 1;
                }
            }
        }
        result
    }

    /// One-hot count buckets for new/cached queries. Ignores goal names and
    /// suppresses empty traces. Each feature is boolean, not a coverage counter.
    pub fn features(&self) -> Vec<u8> {
        let mut result = vec![0; FEATURE_COUNT];
        if self.new_queries + self.cached_queries > 0 && self.unrecognized_events == 0 {
            if self.new_queries > 0 {
                result[bucket(self.new_queries) - 1] = 1;
            }
            if self.cached_queries > 0 {
                result[8 + bucket(self.cached_queries) - 1] = 1;
            }
        }
        result
    }
}

pub(crate) fn bucket(n: usize) -> usize {
    match n {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4..=7 => 4,
        8..=15 => 5,
        16..=31 => 6,
        32..=127 => 7,
        _ => 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_names_and_metavariable_numbers_are_not_novelty() {
        let a = CacheTrace::parse(
            "[Meta.synthInstance.cache] new: C Nat ?m.5\n  [Meta.synthInstance.cache] cached: C Nat\n",
        );
        let b = CacheTrace::parse(
            "[Meta.synthInstance.cache] new: D Bool ?m.99\n  [Meta.synthInstance.cache] cached: D Bool\n",
        );
        assert_eq!(a.features(), b.features());
        assert_eq!(a.new_queries, 1);
        assert_eq!(a.cached_queries, 1);
    }

    #[test]
    fn ignores_diagnostics_and_rejects_unknown_trace_events() {
        assert!(
            CacheTrace::parse("error: failed to synthesize C")
                .features()
                .iter()
                .all(|&x| x == 0)
        );
        let unknown = CacheTrace::parse("[Meta.synthInstance.cache] future-format: C");
        assert_eq!(unknown.unrecognized_events, 1);
        assert!(unknown.features().iter().all(|&x| x == 0));
        assert_eq!(bucket(128), bucket(100_000));
    }
}
