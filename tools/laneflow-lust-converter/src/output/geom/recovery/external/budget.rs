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
}

impl Budget {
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
