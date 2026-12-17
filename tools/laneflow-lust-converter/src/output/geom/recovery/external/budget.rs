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

/// 测试要认出的步骤名。生产代码和测试共用，测试不重复写文字。
pub(super) mod stage {
    pub(in super::super) const BEARING_MESH: &str = "source bearing mesh";
    pub(in super::super) const KNOT_ADJUSTMENT: &str = "arrival knot adjustment";
    pub(in super::super) const STATION_MAPPING: &str = "published station mapping";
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

#[cfg(test)]
impl BudgetStop {
    /// 停在哪一步，缺哪一种额度。
    pub(super) fn cause(&self) -> (&'static str, Resource) {
        (self.stage, self.resource)
    }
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

#[cfg(test)]
thread_local! {
    static SAMPLES: std::cell::RefCell<Option<Vec<(String, usize)>>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(test)]
pub(in crate::output) fn observe_sampling<T>(run: impl FnOnce() -> T) -> (T, Vec<(String, usize)>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SAMPLES.with(|samples| *samples.borrow_mut() = None);
        }
    }
    SAMPLES.with(|samples| {
        let mut samples = samples.borrow_mut();
        assert!(samples.is_none());
        *samples = Some(vec![]);
    });
    let _reset = Reset;
    let result = run();
    (
        result,
        SAMPLES.with(|samples| samples.borrow_mut().take().unwrap()),
    )
}

impl Budget {
    #[cfg(test)]
    pub(super) fn record_sampling(&self, lane: &str) {
        SAMPLES.with(|samples| {
            if let Some(samples) = samples.borrow_mut().as_mut() {
                samples.push((lane.to_owned(), self.counters.sampling));
            }
        });
    }

    pub(super) fn remaining(&self, resource: Resource) -> usize {
        let used = match resource {
            Resource::Attempts => self.counters.attempts,
            Resource::Sampling => self.counters.sampling,
            Resource::Distance => self.counters.distance,
            Resource::Index => self.counters.index,
            Resource::SourceSpans | Resource::CandidatePoints | Resource::ReferenceChords => 0,
        };
        resource.limit() - used
    }

    pub(super) fn corner_points_fit(&mut self, requested: usize) -> bool {
        let resource = Resource::CandidatePoints;
        let remaining = resource.limit();
        if requested <= remaining {
            return true;
        }
        self.screening_bound.get_or_insert(BudgetStop {
            stage: "source corner layout",
            resource,
            counters: self.counters,
            remaining,
            requested,
        });
        false
    }
    pub(super) fn corner_allowance(&self) -> CornerAllowance {
        CornerAllowance([
            (Resource::Attempts.limit() - self.counters.attempts) / 2,
            (Resource::Sampling.limit() - self.counters.sampling) * 3 / 4,
            (Resource::Distance.limit() - self.counters.distance) / 4,
        ])
    }

    /// 空池重试时，独立资格还要重建稠密参考。先按来源跨度留出采样份额，
    /// 再按原比例分配余量。实际扣费仍以 reference 中的倒圆后跨度为准。
    pub(super) fn compact_allowance(
        &self,
        mut allowance: CornerAllowance,
        points: usize,
    ) -> CornerAllowance {
        let remaining = Resource::Sampling.limit() - self.counters.sampling;
        let reference = 4 * points + (points - 1) * super::REFERENCE_SAMPLES_PER_SPAN;
        // 按来源点数估算满池站位核查。原份额足够时完整保留原搜索顺序。
        let mapping = super::POOL * super::mapping_samples(2 * points);
        if remaining.saturating_sub(allowance.0[1]) < reference + mapping {
            allowance.0[1] = allowance.0[1].min(remaining.saturating_sub(reference) * 3 / 4);
        }
        allowance
    }

    /// 初筛已经访问了全部折角。每个硬折角倒圆最多增加一段稠密参考。
    /// 仅当原份额连重建该参考都可能不足时，缩减固定弦长的预筛份额。
    pub(super) fn compact_retry_allowance(&self, points: usize, corners: usize) -> CornerAllowance {
        let allowance = self.compact_allowance(self.corner_allowance(), points);
        let left = Resource::Sampling.limit() - self.counters.sampling - allowance.0[1];
        let reference = 4 * points + (points + corners - 1) * super::REFERENCE_SAMPLES_PER_SPAN;
        if left < reference {
            self.compact_allowance(allowance, points + corners)
        } else {
            allowance
        }
    }

    /// 用实际倒圆后的跨度预留稠密资格。计入本次构造和独立复核的两次开销。
    pub(super) fn final_corner_allowance(
        &mut self,
        source: &[super::Vec3],
    ) -> Option<CornerAllowance> {
        let points = source.len();
        let remaining = Resource::Sampling.limit() - self.counters.sampling;
        let mapping = super::POOL * (super::mapping_samples(2 * points) + 64 * points);
        let remaining = remaining.checked_sub(8 * points + mapping)?;
        self.take(Resource::Sampling, 4 * points)?;
        let spans = super::repair_spans(source, super::Corners::Rounded)
            .ok()?
            .len();
        let available = remaining.checked_sub(spans * super::REFERENCE_SAMPLES_PER_SPAN)?;
        let mut allowance = self.corner_allowance();
        allowance.0[1] = available * 3 / 4;
        Some(allowance)
    }

    /// 可选的切点查询只能使用原搜索两个份额之外的余额。
    pub(super) fn outside_corner_search(
        &self,
        active: &CornerAllowance,
        reserved: Option<&CornerAllowance>,
    ) -> CornerAllowance {
        let remaining = [
            Resource::Attempts.limit() - self.counters.attempts,
            Resource::Sampling.limit() - self.counters.sampling,
            Resource::Distance.limit() - self.counters.distance,
        ];
        CornerAllowance(std::array::from_fn(|i| {
            remaining[i].saturating_sub(active.0[i] + reserved.map_or(0, |r| r.0[i]))
        }))
    }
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

    /// 限制可选复核的失败范围，已支付的费用仍留在整边账本。
    pub(super) fn optional<T>(&mut self, review: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.stopped.is_some() {
            return None;
        }
        let result = review(self);
        self.screening_bound = self.screening_bound.or(self.stopped.take());
        result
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

/// 为已保留的点列预留正式资格费用。局部停止也记录实际失败域和该域的剩余额度。
pub(super) struct CornerAllowance([usize; 3]);

impl CornerAllowance {
    pub(super) fn reserve_third(&mut self) -> Self {
        Self(std::array::from_fn(|i| {
            let original = self.0[i];
            self.0[i] = original * 2 / 3;
            original - self.0[i]
        }))
    }

    pub(super) fn restore(&mut self, reserved: Self) {
        for (remaining, withheld) in self.0.iter_mut().zip(reserved.0) {
            *remaining += withheld;
        }
    }

    pub(super) fn near_stop(&self, cost: [usize; 3]) -> bool {
        // 在下一批构造／计分操作耗尽任一域之前，看一次是否确有短弦。
        self.0
            .into_iter()
            .zip(cost)
            .zip([3, 2048, 64])
            .any(|((remaining, next), margin)| remaining < next + margin)
    }
    pub(super) fn covers_authored_joins(&self, points: usize) -> bool {
        self.0[1] >= points.saturating_sub(2)
    }

    pub(super) fn take(
        &mut self,
        budget: &mut Budget,
        stage: &'static str,
        cost: [usize; 3],
    ) -> Option<()> {
        let domains = [Resource::Attempts, Resource::Sampling, Resource::Distance];
        for ((resource, &remaining), &requested) in domains.into_iter().zip(&self.0).zip(&cost) {
            if requested > remaining {
                budget.screening_bound = Some(BudgetStop {
                    stage,
                    resource,
                    counters: budget.counters,
                    remaining,
                    requested,
                });
                return None;
            }
        }
        budget.stage = stage;
        for ((remaining, resource), requested) in self.0.iter_mut().zip(domains).zip(cost) {
            budget.take(resource, requested)?;
            *remaining -= requested;
        }
        Some(())
    }
}

#[test]
fn compact_screening_leaves_room_to_rebuild_the_reference() {
    let mut budget = Budget::default();
    let points = 9;
    let original = budget.corner_allowance().0;
    assert_eq!(
        budget
            .compact_allowance(budget.corner_allowance(), points)
            .0,
        original
    );
    let reference = points * 4 + (points - 1) * super::REFERENCE_SAMPLES_PER_SPAN;
    budget
        .take(
            Resource::Sampling,
            Resource::Sampling.limit() - reference * 2,
        )
        .unwrap();
    let mut limited = budget.compact_allowance(budget.corner_allowance(), points);
    let samples = limited.0[1];
    assert_eq!(limited.0, [original[0], reference * 3 / 4, original[2]]);
    assert_eq!(budget.compact_retry_allowance(points, 1).0, limited.0);
    let rounded = budget.compact_retry_allowance(points, 7);
    let needed = reference + 7 * super::REFERENCE_SAMPLES_PER_SPAN;
    assert!(2 * reference - samples < needed);
    assert!(2 * reference - rounded.0[1] >= needed);
    assert_eq!([rounded.0[0], rounded.0[2]], [original[0], original[2]]);
    limited
        .take(&mut budget, "screening", [0, samples, 0])
        .unwrap();
    budget.take(Resource::Sampling, reference).unwrap();
    assert_eq!(
        budget.counters.sampling,
        Resource::Sampling.limit() - reference + samples
    );
}

#[test]
fn arrival_clearance_cannot_consume_the_original_search_shares() {
    let mut budget = Budget::default();
    budget
        .take(Resource::Sampling, Resource::Sampling.limit() - 4_000)
        .unwrap();
    let mut original = budget.corner_allowance();
    let reserved = original.reserve_third();
    let mut clearance = budget.outside_corner_search(&original, Some(&reserved));
    assert!(
        clearance
            .take(&mut budget, "arrival chord clearance", [0, 1_001, 0])
            .is_none()
    );
    clearance
        .take(&mut budget, "arrival chord clearance", [0, 1_000, 0])
        .unwrap();
    assert!(!original.covers_authored_joins(2_500));
    original.restore(reserved);
    assert!(original.covers_authored_joins(2_500));
    original
        .take(&mut budget, "source corner assessment", [0, 3_000, 0])
        .unwrap();
    assert!(budget.stopped.is_none());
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

#[test]
fn interrupted_optional_review_keeps_both_its_cost_and_the_remaining_budget() {
    let mut budget = Budget::default();
    let samples = Resource::Sampling;
    budget.take(samples, samples.limit() - 6).unwrap();
    assert!(
        budget
            .optional(|budget| {
                budget.stage = "optional candidate qualification";
                budget.take(samples, 4)?;
                budget.take(samples, 3)
            })
            .is_none()
    );
    let stop = budget.reported_stop().unwrap();
    assert_eq!(stop.stage, "optional candidate qualification");
    assert_eq!((stop.remaining, stop.requested), (2, 3));
    assert_eq!(budget.remaining(samples), 2);
    budget.take(samples, 2).unwrap();
}

#[test]
fn oversized_corner_layouts_and_exhausted_layout_trials_report_separate_resources() {
    use super::{GeometryDirectionProfile, SpatialEdge, corners};
    use crate::output::model::Centerline;
    let mut points = vec![[0.; 3]];
    for i in 0..62 {
        let angle = if i % 2 == 0 { 80_f64 } else { -80_f64 }.to_radians();
        let p = *points.last().unwrap();
        points.push([p[0] + libm::cos(angle), 0., p[2] + libm::sin(angle)]);
    }
    let edge = SpatialEdge {
        traffic_edge_id: "alternating bends".into(),
        centerline: Centerline { points },
        source_end_before_weld: None,
    };
    let search = |budget: &mut Budget| {
        let mut pool = vec![];
        let mode = corners::SearchMode::original(GeometryDirectionProfile::Balanced2Deg, budget);
        corners::fill(
            &edge,
            [None; 2],
            &edge.centerline.points,
            budget,
            &mut pool,
            (
                super::Placement::ANYWHERE,
                GeometryDirectionProfile::Balanced2Deg,
            ),
            mode,
        );
        assert!(pool.is_empty());
        budget.reported_stop().unwrap()
    };
    let mut full = Budget::default();
    let stop = search(&mut full);
    assert_eq!(stop.resource, Resource::CandidatePoints);
    assert_eq!((stop.remaining, stop.requested), (4096, 5126));
    assert_eq!(full.counters.attempts, 25);
    assert!(full.stopped.is_none());
    let mut exhausted = Budget::default();
    exhausted
        .take(Resource::Attempts, Resource::Attempts.limit() - 1)
        .unwrap();
    let stop = search(&mut exhausted);
    assert_eq!(
        (stop.resource, stop.remaining, stop.requested),
        (Resource::Attempts, 0, 1)
    );
    assert_eq!(exhausted.counters.attempts, Resource::Attempts.limit() - 1);
}
