//! 一条外部车道共享的搜索和资格预算。提交整批费用后才进入该批计算。

use serde::Serialize;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Resource {
    Attempts,
    Sampling,
    Distance,
    Index,
    SourceSpans,
    CandidatePoints,
    ReferenceChords,
}

impl Resource {
    pub(super) const fn limit(self) -> usize {
        match self {
            Self::Attempts | Self::ReferenceChords => 32_768,
            Self::Sampling => 4_000_000,
            Self::Distance | Self::Index => 32_000_000,
            Self::SourceSpans => 128,
            Self::CandidatePoints => 4_096,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Counters {
    attempts: usize,
    sampling: usize,
    distance: usize,
    index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::output) struct BudgetStop {
    stage: &'static str,
    resource: Resource,
    counters: Counters,
    remaining: usize,
    requested: usize,
}

impl fmt::Display for BudgetStop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "external recovery budget stopped at {} ({:?}, remaining {}, requested {}, counters {:?})",
            self.stage, self.resource, self.remaining, self.requested, self.counters
        )
    }
}

#[derive(Default)]
pub(super) struct Budget {
    counters: Counters,
    pub(super) stage: &'static str,
    pub(super) stopped: Option<BudgetStop>,
    screening_bound: Option<BudgetStop>,
}

impl Budget {
    pub(super) fn can_screen(&mut self, attempts: usize, samples: usize) -> bool {
        for (resource, used, requested) in [
            (Resource::Attempts, self.counters.attempts, attempts),
            (Resource::Sampling, self.counters.sampling, samples),
        ] {
            let remaining = resource.limit() - used;
            if requested > remaining {
                // 仍允许已经通过初筛的点列使用剩余额度完成资格复核。
                self.screening_bound = Some(BudgetStop {
                    stage: "source bearing mesh screening upper bound",
                    resource,
                    counters: self.counters,
                    remaining,
                    requested,
                });
                return false;
            }
        }
        true
    }

    pub(super) fn reported_stop(&self) -> Option<BudgetStop> {
        self.stopped.or(self.screening_bound)
    }

    pub(super) fn take(&mut self, resource: Resource, requested: usize) -> Option<()> {
        if self.stopped.is_some() {
            return None;
        }
        let counter = match resource {
            Resource::Attempts => Some(&mut self.counters.attempts),
            Resource::Sampling => Some(&mut self.counters.sampling),
            Resource::Distance => Some(&mut self.counters.distance),
            Resource::Index => Some(&mut self.counters.index),
            Resource::SourceSpans | Resource::CandidatePoints | Resource::ReferenceChords => None,
        };
        let remaining = resource.limit() - counter.as_deref().copied().unwrap_or_default();
        if requested <= remaining {
            if let Some(counter) = counter {
                *counter += requested;
            }
            Some(())
        } else {
            self.stopped = Some(BudgetStop {
                stage: self.stage,
                resource,
                counters: self.counters,
                remaining,
                requested,
            });
            None
        }
    }
}

#[test]
fn screening_bound_is_reported_while_retained_shapes_can_finish_qualification() {
    let mut budget = Budget::default();
    budget
        .take(Resource::Sampling, Resource::Sampling.limit() - 6)
        .unwrap();
    assert!(budget.can_screen(1, 6));
    assert!(!budget.can_screen(1, 7));
    let estimate = budget.reported_stop().unwrap();
    assert_eq!(estimate.stage, "source bearing mesh screening upper bound");
    assert_eq!((estimate.remaining, estimate.requested), (6, 7));

    budget.stage = "candidate qualification";
    budget.take(Resource::Sampling, 6).unwrap();
    assert_eq!(budget.reported_stop(), Some(estimate));
    assert!(budget.take(Resource::Sampling, 1).is_none());
    let actual = budget.reported_stop().unwrap();
    assert_eq!(actual.stage, "candidate qualification");
    assert_eq!((actual.remaining, actual.requested), (0, 1));
}
