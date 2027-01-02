use laneflow_static_network::{
    SharedNetworkRevision,
    vehicle::{
        BodyEnvelope, Failure, GeometryReport, MeasurementBudget, ProjectionAudit, SectionError,
        SweepOutcome, TrackOutcome,
    },
};

use crate::margin::{Leaf, add};
use crate::{
    Location, Minimum, ReportLimit, Trial, Verdict, WindowMode, WindowReport, WindowStep, Witness,
    budget::detail_limit,
    windows::{self, Plan},
};

pub(crate) enum Stop {
    Report(ReportLimit),
    Allocation,
}

/// 未能取得所需高差的第一段。相同部位后续的工作耗尽单独保留。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gap {
    pub at: Location,
    pub reason: Failure,
}

/// 声明的无障碍范围未能包含整车外包的首处位置。不能据此判定发生碰撞。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumeGap {
    pub travel_nm: [u64; 2],
    pub axis: Axis,
    pub body_m: [f64; 2],
    pub interior_m: [f64; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

fn volume_gap(
    travel_nm: [u64; 2],
    body: [[f64; 2]; 3],
    interior: [[f64; 2]; 3],
) -> Option<VolumeGap> {
    [Axis::X, Axis::Y, Axis::Z]
        .into_iter()
        .zip(body)
        .zip(interior)
        .find_map(|((axis, body_m), interior_m)| {
            (body_m[0] < interior_m[0] || body_m[1] > interior_m[1]).then_some(VolumeGap {
                travel_nm,
                axis,
                body_m,
                interior_m,
            })
        })
}

/// 一条整程刚体运动的核对结果。各部位共用一条连续的姿态见证。
#[derive(Clone, Debug, PartialEq)]
pub struct MotionReport<'n> {
    pub witness: Witness,
    /// 分窗时保留首查与每个主体、切口的独立结果。几何汇总包含首查的用量。
    pub windows: Option<WindowReport<'n>>,
    /// 整程首查的多根复核。多个行命中不足以判定存在不同归属。
    pub initial_projection: ProjectionAudit,
    pub verdict: Verdict,
    /// 主动调姿时，扫过检查使用包含调整后全部点的扩大包络。
    pub geometry: GeometryReport<'n>,
    /// 四轮各压缩、下伸，前后轴差，车头、轴间、车尾。缺面时仅对已查范围有效。
    pub minima: [Option<Minimum>; 13],
    /// 轮端、车头、轴间、车尾各自的首个几何缺口。
    pub gaps: [Option<Gap>; 4],
    /// 工作停止处。该部位剩余区间及其后的部位都未查完。
    pub stopped: Option<Location>,
    pub surroundings_checked: bool,
    /// 未声明范围或因几何、额度中断时可能为空，仍须看 surroundings_checked。
    pub volume_gap: Option<VolumeGap>,
    /// 仅因无障碍范围而额外执行的行程二分次数，所有主体窗和跨缝窗共用。
    pub volume_splits: u32,
    pub protection_checked: bool,
    pub work: u32,
}

const MAX_DEPTH: usize = 32;
const MAX_VOLUME_SPLITS: u32 = 64;
type Pending = [(Location, usize); MAX_DEPTH + 1];
pub(crate) const SCRATCH_BYTES: usize = size_of::<Pending>() + size_of::<MeasurementBudget<'_>>();

impl Location {
    fn split(self, dimension: usize, seam: Option<u64>) -> Option<[Self; 2]> {
        let (mut low, mut high) = (self, self);
        if dimension == 0 {
            let [a, b] = self.travel_nm;
            let m = seam.unwrap_or(a + (b - a) / 2);
            if !(a < m && m < b) {
                return None;
            }
            low.travel_nm[1] = m;
            high.travel_nm[0] = m;
        } else {
            let i = dimension - 1;
            let [a, b] = self.patch_m?[i];
            let m = a.midpoint(b);
            if !(a < m && m < b) {
                return None;
            }
            low.patch_m.as_mut()?[i][1] = m;
            high.patch_m.as_mut()?[i][0] = m;
        }
        Some([low, high])
    }

    fn refine(self, variation: [f64; 3]) -> Option<[Self; 2]> {
        let mut best = 0.;
        let mut split = None;
        for (i, v) in variation.into_iter().enumerate() {
            if v > best
                && let Some(pair) = self.split(i, None)
            {
                best = v;
                split = Some(pair);
            }
        }
        split
    }
}

fn envelope(body: BodyEnvelope, displacement: f64) -> BodyEnvelope {
    if displacement == 0. {
        return body;
    }
    // 车身任一点因升降和旋转产生的位移，在任一原正交轴上的分量都不超过位移长度。
    // 外包只用于证明分离。外包接触不代表调姿后的车身真的接触。
    let r = displacement;
    BodyEnvelope {
        rear_overhang_m: add(body.rear_overhang_m, r)[1],
        front_from_rear_m: add(body.front_from_rear_m, r)[1],
        half_width_m: add(body.half_width_m, r)[1],
        heights_m: [add(body.heights_m[0], -r)[0], add(body.heights_m[1], r)[1]],
    }
}

fn contains(outer: BodyEnvelope, inner: BodyEnvelope) -> bool {
    outer.rear_overhang_m >= inner.rear_overhang_m
        && outer.front_from_rear_m >= inner.front_from_rear_m
        && outer.half_width_m >= inner.half_width_m
        && outer.heights_m[0] <= inner.heights_m[0]
        && outer.heights_m[1] >= inner.heights_m[1]
}

struct Check<'n, 'a> {
    network: &'n SharedNetworkRevision,
    trial: &'a Trial<'a>,
    witness: &'a Witness,
}

enum Visit {
    Split([Location; 2]),
    Finish,
}

impl<'n> Check<'n, '_> {
    fn windows(
        &self,
        report: &mut MotionReport<'n>,
        budget: &mut MeasurementBudget<'_>,
        shape: BodyEnvelope,
        plan: Plan,
    ) -> Result<(), Stop> {
        let t = self.trial;
        let mut windows = plan.report(report.geometry);
        // 计划的全部明细已通过行数和字节数预检，不按原始行程长度无界分配。
        windows.steps =
            crate::scope::storage(plan.count() as usize).map_err(|_| Stop::Allocation)?;
        let mut joined = None;
        for index in 0..plan.count() {
            let before = budget.used();
            let (kind, window) = plan.step(index);
            let travel = window.travel_mm;
            let at = Location {
                travel_nm: travel.map(|mm| mm * 1_000_000),
                patch_m: None,
            };
            let prior = std::mem::take(&mut report.gaps);
            let measured = budget.in_window(&t.track, window, |child| {
                let geometry = child.geometry(self.network, &t.track, t.steering, shape);
                // 切口和主体各自重新绑定同一条原轨迹。每个求值都须证明整域归属，
                // 所以重叠处同一物理点不可能仅因选窗不同而改用另一个根。
                self.cover(report, child, travel, true);
                geometry
            });
            let gaps = report.gaps;
            for (gap, old) in report.gaps.iter_mut().zip(prior) {
                *gap = old.or(*gap);
            }
            let Ok((geometry, projection)) = measured else {
                report.stopped = Some(at);
                break;
            };
            if budget.charge().is_err() {
                report.stopped.get_or_insert(at);
            }
            match &mut joined {
                Some(all) => windows::merge(all, geometry),
                None => joined = Some(geometry),
            }
            windows.steps.push(WindowStep {
                kind,
                window,
                geometry,
                projection,
                gaps,
                work: budget.used() - before,
            });
            if report.stopped.is_some() || projection.conflict.is_some() {
                break;
            }
        }
        if let Some(mut merged) = joined {
            merged.tracks.work += windows.initial.tracks.work;
            merged.sweep.work += windows.initial.sweep.work;
            if windows.steps.len() as u64 != windows.expected
                || windows
                    .steps
                    .last()
                    .is_some_and(|step| step.projection.conflict.is_some())
            {
                let last = windows.steps.last().expect("已归并至少一窗");
                let conflict = last.projection.conflict.is_some();
                let reason = if conflict {
                    Failure::Projection
                } else {
                    Failure::WorkLimit
                };
                let start = if conflict {
                    last.window.travel_mm[0]
                } else {
                    plan.step(windows.steps.len() as u64).1.travel_mm[0]
                };
                let end = t.track.trace.length_mm();
                let range_mm = [start, end];
                // 窗内耗尽的后缀只到该窗末端。未开始的后续窗口也要记入整程。
                for gap in [
                    &mut merged.tracks.unchecked_mm,
                    &mut merged.sweep.unchecked_mm,
                ] {
                    *gap = Some([gap.map_or(start, |[lo, _]| lo.min(start)), end]);
                }
                if matches!(merged.tracks.outcome, TrackOutcome::Covered(_)) {
                    merged.tracks.outcome = TrackOutcome::Unproven { range_mm, reason };
                    merged.tracks.covered_prefix_mm = merged.tracks.covered_prefix_mm.min(start);
                }
                if matches!(merged.sweep.outcome, SweepOutcome::Clear(_)) {
                    merged.sweep.outcome = SweepOutcome::Unproven {
                        range_mm,
                        reason,
                        boundary: None,
                    };
                    merged.sweep.covered_prefix_mm = merged.sweep.covered_prefix_mm.min(start);
                }
            }
            report.geometry = merged;
        }
        report.windows = Some(windows);
        Ok(())
    }

    fn visit(
        &self,
        part: usize,
        at: Location,
        refine: bool,
        report: &mut MotionReport<'_>,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<Visit, Failure> {
        let section = match budget.section(self.network, &self.trial.track, at.travel_nm) {
            Ok(s) => s,
            Err(SectionError::SplitAt(seam)) => {
                if refine && let Some(pair) = at.split(0, Some(seam)) {
                    return Ok(Visit::Split(pair));
                }
                return Err(Failure::SteeringSeam);
            }
            Err(SectionError::Geometry(reason)) => return Err(reason),
        };
        let section = if self.witness.is_reference() {
            section
        } else {
            let span = match self.witness.span(at.travel_nm) {
                Ok(span) => span,
                Err(cut) if refine => {
                    return at
                        .split(0, Some(cut))
                        .map(Visit::Split)
                        .ok_or(Failure::Pose);
                }
                Err(_) => return Err(Failure::Pose),
            };
            section.controlled(span, self.trial.steering, budget)?
        };
        let mut gap = None;
        if at.patch_m.is_none()
            && let Some(space) = self.trial.surroundings
        {
            budget.charge()?;
            gap = volume_gap(
                at.travel_nm,
                section.body_bounds(self.trial.body)?,
                space.interior_m,
            );
        }
        let leaf = Leaf::measure(&section, self.trial, part, at, budget)?;
        let mut needs_split = false;
        for (i, value) in leaf.values.iter().enumerate() {
            let Some(m) = value else { continue };
            budget.charge()?;
            if m.constraint.classify(m.metres) == Verdict::Unproven {
                // 同一见证点的误差已跨界，且把整段收至该点的下界改善不超过点界宽度时，
                // 保留整段原界。此处只决定是否继续细分，不能把未证改判为合格或违规。
                budget.charge()?;
                let centre = leaf.centre_lower[i];
                let [lo, hi] = m.metres;
                needs_split |= m.constraint.classify([centre, hi]) != Verdict::Unproven
                    || centre - lo > hi - centre;
            }
        }
        let mut split = if refine && needs_split {
            at.refine(leaf.variation)
        } else {
            None
        };
        // 先复用余量本来就需要的切分。仅为净空追加的二分有独立次数上限，
        // 仍消耗同一工作额度。中点只用于停止细分，不产生整段通过证据。
        if split.is_none()
            && refine
            && gap.is_some()
            && report.volume_gap.is_none()
            && report.volume_splits < MAX_VOLUME_SPLITS
            && let Some(pair) = at.split(0, None)
            && let Some(space) = self.trial.surroundings
        {
            budget.charge()?;
            let mid = pair[0].travel_nm[1];
            gap = volume_gap(
                [mid; 2],
                section.centre_body_bounds(self.trial.body)?,
                space.interior_m,
            );
            if gap.is_none() {
                report.volume_splits += 1;
                split = Some(pair);
            }
        }
        if split.is_none()
            && let Some(gap) = gap
        {
            report.volume_gap.get_or_insert(gap);
            report.surroundings_checked = false;
        }
        for (i, (dst, src)) in report.minima.iter_mut().zip(leaf.values).enumerate() {
            if let Some(mut m) = src {
                budget.charge()?;
                if split.is_some() {
                    // 细分后由两个子域共同证明下界。父域中点仍是有效见证，
                    // 作为单点参加归并，避免丢失恰在切口上的内部极值。
                    m.metres[0] = leaf.centre_lower[i];
                    m.lower_at = m.upper_at;
                }
                match dst {
                    Some(old) => old.merge(m),
                    None => *dst = Some(m),
                }
            }
        }
        Ok(split.map_or(Visit::Finish, Visit::Split))
    }

    fn cover(
        &self,
        report: &mut MotionReport<'_>,
        budget: &mut MeasurementBudget<'_>,
        travel_mm: [u64; 2],
        windowed: bool,
    ) {
        let trial = self.trial;
        let wheelbase = trial.track.axles.wheelbase_m;
        let shape = trial.body;
        let width = [-shape.half_width_m, shape.half_width_m];
        let regions = [
            None,
            Some([[wheelbase, shape.front_from_rear_m], width]),
            Some([[0., wheelbase], width]),
            Some([[-shape.rear_overhang_m, 0.], width]),
        ];
        for (index, patch_m) in regions.into_iter().enumerate() {
            let root = Location {
                travel_nm: travel_mm.map(|mm| mm * 1_000_000),
                patch_m,
            };
            // 每层最多暂存一个右区间。先查小参数侧，深度和暂存都不随总行程增长。
            let mut stack: Pending = [(root, 0); MAX_DEPTH + 1];
            let mut count = 1;
            while count > 0 {
                count -= 1;
                let (at, depth) = stack[count];
                let refine = depth < MAX_DEPTH;
                let result = self.visit(index.saturating_sub(1), at, refine, report, budget);
                let split = match result {
                    Ok(Visit::Finish) => continue,
                    Ok(Visit::Split(pair)) => Ok(pair),
                    Err(
                        e @ (Failure::Pose
                        | Failure::Projection
                        | Failure::Footprint(_)
                        | Failure::Steering),
                    ) if refine
                        && (depth < 8
                            || ((!windowed || depth < 18)
                                && matches!(e, Failure::Pose | Failure::Projection))) =>
                    {
                        // 求界不足允许缩小行程或局部闭盒，绝不缩小同层求根域。
                        let mut weights = [0.; 3];
                        weights[0] = (at.travel_nm[1] - at.travel_nm[0]) as f64 / 1e9;
                        if e == Failure::Projection
                            && let Some([[a, b], [c, d]]) = at.patch_m
                        {
                            weights[1] = b - a;
                            weights[2] = d - c;
                        }
                        at.refine(weights).ok_or(e)
                    }
                    Err(e) => Err(e),
                };
                let reason = match split {
                    Ok([a, b]) if budget.charge().is_ok() => {
                        stack[count] = (b, depth + 1);
                        stack[count + 1] = (a, depth + 1);
                        count += 2;
                        continue;
                    }
                    Ok(_) => Failure::WorkLimit,
                    Err(e) => e,
                };
                report.gaps[index].get_or_insert(Gap { at, reason });
                if index == 0 {
                    report.surroundings_checked = false;
                }
                if reason == Failure::WorkLimit {
                    report.stopped = Some(at);
                    return;
                }
                // 已经无法覆盖本窗该部位，保留其未查后缀，继续核对其他部位。
                if windowed && reason == Failure::Projection {
                    break;
                }
            }
        }
    }
}

impl MotionReport<'_> {
    pub(crate) fn reserved_windows(&self) -> u64 {
        // 提前停止也已为整轮保留空间，调姿试探不能再次使用。
        self.windows.as_ref().map_or(0, |w| w.expected)
    }

    fn classify(&self) -> Verdict {
        let geometry = self.geometry;
        if self.witness.is_reference()
            && (matches!(
                geometry.tracks.outcome,
                TrackOutcome::Outside { .. } | TrackOutcome::Infeasible { .. }
            ) || matches!(geometry.sweep.outcome, SweepOutcome::Denied { .. }))
        {
            return Verdict::Fail;
        }
        // 下轮廓分段可能比保守扫过盒更高。盒内触碰不充当该部位的车身接触证据。
        let mut complete = geometry.feasible()
            && self.initial_projection.conflict.is_none()
            && self.windows.as_ref().is_none_or(|w| {
                w.steps.len() as u64 == w.expected
                    && w.steps
                        .last()
                        .is_some_and(|s| s.projection.conflict.is_none())
            })
            && self.surroundings_checked
            && self.protection_checked
            && self.gaps.iter().all(Option::is_none)
            && self.stopped.is_none();
        for item in self.minima {
            match item.map(|m| m.constraint.classify(m.metres)) {
                Some(Verdict::Fail) => return Verdict::Fail,
                Some(Verdict::Pass) => (),
                _ => complete = false,
            }
        }
        if complete {
            Verdict::Pass
        } else {
            Verdict::Unproven
        }
    }
}

pub(crate) fn verify<'n>(
    network: &'n SharedNetworkRevision,
    trial: &Trial<'_>,
    witness: Witness,
    protection: Option<BodyEnvelope>,
    budget: &mut MeasurementBudget<'_>,
    prior_windows: u64,
) -> Result<MotionReport<'n>, Stop> {
    let before = budget.used();
    let shape = envelope(trial.body, witness.displacement(trial.body));
    let (geometry, initial_projection) =
        budget.initial_geometry(network, &trial.track, trial.steering, shape);
    let mut result = MotionReport {
        windows: None,
        initial_projection,
        witness,
        verdict: Verdict::Unproven,
        geometry,
        minima: [None; 13],
        gaps: [None; 4],
        stopped: None,
        surroundings_checked: trial.surroundings.is_some(),
        volume_gap: None,
        volume_splits: 0,
        protection_checked: witness.is_reference()
            || protection.is_some_and(|b| contains(b, shape)),
        work: 0,
    };
    let check = Check {
        network,
        trial,
        witness: &witness,
    };
    let plan = WindowMode::for_geometry(geometry).and_then(|mode| Plan::new(trial, mode));
    if let Some(plan) =
        plan.filter(|_| initial_projection.conflict.is_none() && budget.used() < trial.limits.work)
    {
        let count = 1 + u32::from(!witness.is_reference());
        if let Some(limit) = detail_limit(trial.limits, count, prior_windows + plan.count()) {
            return Err(Stop::Report(limit));
        }
        check.windows(&mut result, budget, shape, plan)?;
    } else {
        check.cover(
            &mut result,
            budget,
            [0, trial.track.trace.length_mm()],
            false,
        );
    }
    result.verdict = result.classify();
    result.work = budget.used() - before;
    Ok(result)
}
