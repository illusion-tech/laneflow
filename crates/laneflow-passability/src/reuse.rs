//! 受影响范围从两份不可变修订和完整清单计算。调用方不能指定“未变化”或注入裁决。
use crate::{
    Cancellation, Envelope, Error, MotionReport, Report, Request, WindowReport, WindowStep,
    scope::{check, storage},
};
use laneflow_static_contract::{NetworkRevisionId, RoadCorridorId};
use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{self, RoadMatch},
};
mod identity;
mod joins;

/// 调用方持有的完整旧报告及它所应绑定的原始受检候选。两者必须确实属于同一次建网。
#[derive(Clone, Copy)]
pub struct Baseline<'a> {
    pub network: &'a SharedNetworkRevision,
    pub report: &'a Report<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// 未提供基线。
    NoBaseline,
    /// 旧报告未覆盖整份原始清单。
    IncompleteBaseline,
    /// 首个缺少可靠外包的走廊，或该走廊上缺少运动外包的原始工况。
    MissingBounds {
        side: BoundsSide,
        road: RoadCorridorId,
        input_index: Option<usize>,
    },
    /// 旧报告使用不同的核对规则。
    RuleChanged,
    /// 对照两侧所需的临时空间超过公共额度。
    ComparisonLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundsSide {
    Previous,
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    Cold,
    Full(Fallback),
    /// 已重列全部目标。删除的工况不再占用新报告中的位置。
    Affected {
        baseline: NetworkRevisionId,
        removed: usize,
    },
}

/// 只描述本次实际求证的原因，复用不改变逻辑用量、余量、证据和裁决。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Cold,
    Added,
    InputChanged,
    RoadChanged,
    IndexChanged,
    /// 首条旧侧变化道路的外包与此行程相交。
    OldIntersection(RoadCorridorId),
    /// 首条新侧变化道路的外包与此行程相交。
    NewIntersection(RoadCorridorId),
    SharedDependency,
    IncompleteEvidence,
    Reused {
        previous: usize,
    },
}

/// 与工况报告逐项对应。复用时实际几何工作为零，比较依赖的开销不计入几何工作。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Execution {
    /// 在原始输入清单中的下标。筛选后可与报告位置不同。
    pub input_index: usize,
    pub action: Action,
    /// 本次实际执行的求证工作，另见 TrialReport::work 中的冷算等价用量。
    pub executed_work: u32,
    pub road: RoadCorridorId,
    pub envelope: Option<Envelope>,
    /// 无法排除的首条其他走廊的实体。没有跨层分离证据时不签发通过裁决。
    /// 缺面、报告或暂存不足而未开始求证时为空，不能据此推断周边已核清。
    pub foreign_obstacle: Option<RoadCorridorId>,
}

pub(crate) enum Source<'a> {
    Cold,
    Update(Option<Baseline<'a>>),
}

fn missing_bounds(
    report: &Report<'_>,
    side: BoundsSide,
    stop: &Cancellation,
) -> Result<Option<Fallback>, Error> {
    for road in &report.catalog.roads {
        check(stop)?;
        if road.region.is_none() {
            return Ok(Some(Fallback::MissingBounds {
                side,
                road: road.id,
                input_index: None,
            }));
        }
    }
    for row in &report.execution {
        check(stop)?;
        if row.envelope.is_none() {
            return Ok(Some(Fallback::MissingBounds {
                side,
                road: row.road,
                input_index: Some(row.input_index),
            }));
        }
    }
    Ok(None)
}

struct Changes {
    reads: Vec<RoadMatch>,
    // 每侧独立保留完整走廊的外包。即使对象的旧、新局部名或序号不同也能发现移入移出。
    affected: Vec<(Action, vehicle::RoadRegion)>,
}

impl Changes {
    fn build(
        old: &Report<'_>,
        new: &Report<'_>,
        scratch: &mut crate::budget::Reservation,
        stop: &Cancellation,
    ) -> Result<Self, Error> {
        let before = &old.catalog.roads;
        let after = &new.catalog.roads;
        scratch.public::<RoadMatch>(after.len())?;
        scratch.public::<(Action, vehicle::RoadRegion)>(before.len() + after.len())?;
        let mut reads = storage(after.len())?;
        let mut affected = storage(before.len() + after.len())?;
        for (i, road) in after.iter().enumerate() {
            check(stop)?;
            let ordinal = new
                .network
                .identity()
                .ordinal(road.id)
                .ok_or(Error::InvalidManifest)?;
            let result = if before.get(i).is_some_and(|r| r.id == road.id)
                && old.catalog.same_bounds(&new.catalog, i, stop)?
            {
                vehicle::compare_road(old.network, new.network, ordinal, stop)
            } else {
                RoadMatch::Changed
            };
            if result == RoadMatch::Changed {
                affected.push((
                    Action::NewIntersection(road.id),
                    road.region.ok_or(Error::InvalidManifest)?,
                ));
            }
            reads.push(result);
        }
        for (i, road) in before.iter().enumerate() {
            check(stop)?;
            if !after.get(i).is_some_and(|r| r.id == road.id) || reads[i] == RoadMatch::Changed {
                affected.push((
                    Action::OldIntersection(road.id),
                    road.region.ok_or(Error::InvalidManifest)?,
                ));
            }
        }
        Ok(Self { reads, affected })
    }

    fn action(
        &self,
        old: &Report<'_>,
        new: &Report<'_>,
        i: usize,
        binding: crate::coverage::Binding,
        stop: &Cancellation,
    ) -> Result<Action, Error> {
        let (Request::Full(a), Request::Full(b)) = (old.request, new.request) else {
            return Err(Error::WrongBaseline);
        };
        let trial = &b.trials[i];
        let Ok(j) = a.trials.binary_search_by_key(&trial.key, |x| x.key) else {
            return Ok(Action::Added);
        };
        if old.entries[j].report_limit.is_some() || old.motions(j).is_none_or(<[_]>::is_empty) {
            return Ok(Action::IncompleteEvidence);
        }
        if !identity::same(
            identity::Item {
                network: old.network,
                plan: a,
                index: j,
            },
            identity::Item {
                network: new.network,
                plan: b,
                index: i,
            },
            stop,
        )? || old.entries[j].unbound_visit != binding.unbound
            || old.entries[j].surface_issue != binding.surface
        {
            return Ok(Action::InputChanged);
        }
        match self.reads[trial.track.corridor.index()] {
            RoadMatch::Changed => return Ok(Action::RoadChanged),
            RoadMatch::IndexChanged | RoadMatch::Exact => (),
        }
        let area = new.execution[i].envelope.ok_or(Error::InvalidManifest)?;
        for &(reason, region) in &self.affected {
            check(stop)?;
            if area.touches(region.frame, region.bounds_m) {
                return Ok(reason);
            }
        }
        if self.reads[trial.track.corridor.index()] == RoadMatch::IndexChanged {
            return Ok(Action::IndexChanged);
        }
        // 变更走廊的新旧范围均已排除，其余走廊的外包和护栏次序也已逐一核实。
        // 复用时直接带回原分离结论和逻辑计数，不再对行程分段求值。
        if old.execution[j].envelope != new.execution[i].envelope {
            return Ok(Action::RoadChanged);
        }
        Ok(Action::Reused { previous: j })
    }
}

pub(crate) fn prepare<'a>(
    report: &mut Report<'_>,
    source: Source<'a>,
    bindings: &[crate::coverage::Binding],
    stop: &Cancellation,
) -> Result<Option<&'a Report<'a>>, Error> {
    let Source::Update(baseline) = source else {
        return Ok(None);
    };
    let Some(base) = baseline else {
        report.update = Update::Full(Fallback::NoBaseline);
        return Ok(None);
    };
    let old = base.report;
    if !std::ptr::eq(old.network, base.network) {
        return Err(Error::WrongBaseline);
    }
    let (Request::Full(a), Request::Full(b)) = (old.request, report.request) else {
        report.update = Update::Full(Fallback::IncompleteBaseline);
        return Ok(None);
    };
    if old.rule_version != Report::RULE_VERSION {
        report.update = Update::Full(Fallback::RuleChanged);
        return Ok(None);
    }
    let missing = match missing_bounds(old, BoundsSide::Previous, stop)? {
        Some(reason) => Some(reason),
        None => missing_bounds(report, BoundsSide::Current, stop)?,
    };
    if let Some(reason) = missing {
        report.update = Update::Full(reason);
        return Ok(None);
    }
    // 比较仅在执行前使用临时空间。它不能挤占交付后逐项确认排除所用的额度。
    let mut scratch = report.reserved;
    let mut compare = || -> Result<usize, Error> {
        let changes = Changes::build(old, report, &mut scratch, stop)?;
        for (i, &binding) in bindings.iter().enumerate() {
            check(stop)?;
            report.execution[i].action = changes.action(old, report, i, binding, stop)?;
        }
        let counts =
            [old.network, report.network].map(|net| net.traffic().lane_edge_count() as usize);
        joins::propagate(a, b, counts, &mut report.execution, stop, &mut scratch)
    };
    let removed = match compare() {
        Ok(n) => n,
        Err(Error::Budget(_)) => {
            for item in &mut report.execution {
                check(stop)?;
                item.action = Action::Cold;
            }
            report.update = Update::Full(Fallback::ComparisonLimit);
            return Ok(None);
        }
        Err(other) => return Err(other),
    };
    report.update = Update::Affected {
        baseline: base.network.network_revision(),
        removed,
    };
    Ok(Some(old))
}

// 不让新报告借用旧路网或旧报告。只在全部比较通过之后逐行重绑，任何缺项都不交付。
pub(crate) fn copy_motion<'n>(
    net: &'n SharedNetworkRevision,
    m: &MotionReport<'_>,
    stop: &Cancellation,
) -> Result<MotionReport<'n>, Error> {
    let bind = |g: vehicle::GeometryReport<'_>| {
        let value = g.resolve_names(net, stop);
        check(stop)?;
        value.ok_or(Error::WrongBaseline)
    };
    let windows = if let Some(w) = &m.windows {
        let mut steps = storage(w.steps.len())?;
        for p in &w.steps {
            check(stop)?;
            steps.push(WindowStep {
                kind: p.kind,
                window: p.window,
                geometry: bind(p.geometry)?,
                projection: p.projection,
                gaps: p.gaps,
                work: p.work,
            });
        }
        Some(WindowReport {
            mode: w.mode,
            initial: bind(w.initial)?,
            domain_mm: w.domain_mm,
            decreasing: w.decreasing,
            extents_mm: w.extents_mm,
            margin_mm: w.margin_mm,
            main_span_mm: w.main_span_mm,
            expected: w.expected,
            steps,
        })
    } else {
        None
    };
    Ok(MotionReport {
        witness: m.witness,
        windows,
        initial_projection: m.initial_projection,
        verdict: m.verdict,
        geometry: bind(m.geometry)?,
        minima: m.minima,
        gaps: m.gaps,
        stopped: m.stopped,
        surroundings_checked: m.surroundings_checked,
        volume_gap: m.volume_gap,
        volume_splits: m.volume_splits,
        protection_checked: m.protection_checked,
        work: m.work,
    })
}
