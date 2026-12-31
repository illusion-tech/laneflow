use super::interval::Interval as I;
use super::path::{Motion, Piece};
use super::pose::{Pose, Vector};
use super::surface::Horizontal;
use super::{
    Candidate, Failure, SWEEP_WORK_LIMIT, SteeringLimits, TrackQuery, TrackReport, Work,
    enclosing_mm, partition,
};
use crate::station::CrossingPermit;
use crate::{
    BoundaryExtent, BoundaryOwner, BoundaryPayload, CorridorElement, LaneFootprint,
    SharedNetworkRevision,
};

mod obstacle;
mod rule;
mod side_clearance;
pub(super) use rule::{BodyBoundary, window_permission};
pub(crate) use rule::{PermitScratch, push_crossing_permits};
pub(super) use side_clearance::side_clearance_segments;
pub use side_clearance::{SideClearanceReport, SideClearanceSegment};

/// 后轴坐标系中沿前、左、上三个方向的实体包络，单位米。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyEnvelope {
    /// 车尾至后轴、后轴至车头，均为非负距离。
    pub rear_overhang_m: f64,
    /// 后轴至车头的距离，至少包含轴距。
    pub front_from_rear_m: f64,
    /// 车身半宽。
    pub half_width_m: f64,
    /// 相对后轴参考点的底高、顶高。
    pub heights_m: [f64; 2],
}
impl BodyEnvelope {
    fn extents(self) -> [[f64; 2]; 3] {
        [
            [-self.rear_overhang_m, self.front_from_rear_m],
            [-self.half_width_m, self.half_width_m],
            self.heights_m,
        ]
    }
    pub(super) fn ranges(self) -> Vector {
        self.extents().map(|[lo, hi]| I { lo, hi })
    }
    pub(super) fn valid(self, axle: f64) -> bool {
        self.extents().into_iter().flatten().all(f64::is_finite)
            && self.rear_overhang_m >= 0.
            && self.front_from_rear_m >= axle
            && self.half_width_m > 0.
            && self.heights_m[0] < self.heights_m[1]
    }
}

/// 本修订中一条有向结构边界，及其可选的命名规则或实体。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BoundaryHit<'a> {
    /// 边界所属的走廊或区段。
    pub owner: BoundaryOwner,
    /// 所属有序成员表中的左成员。
    pub left_index: u32,
    /// 已发布的局部名。使用边界默认禁止时为空。
    pub key: Option<&'a str>,
}
/// 实体分离的保守净空，附产生最小下界的候选参数区间。
#[derive(Clone, Copy, PartialEq)]
pub struct Clearance<'a> {
    /// 实体距离的正下界（米）。整车准入查询使用三维距离，侧向查询使用水平距离。
    lower_m: f64,
    /// 对应实体的发布身份。
    pub boundary: BoundaryHit<'a>,
    /// 在此候选参数区间上得到该下界，单位纳米。
    range_nm: [u64; 2],
}
impl std::fmt::Debug for Clearance<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clearance")
            .field("lower_mm", &self.lower_millimetres())
            .field("boundary", &self.boundary)
            .field("range_mm", &self.range_mm())
            .finish()
    }
}

/// 实体范围闭合，跨越许可沿走廊站位半开。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SweepOutcome<'a> {
    /// 整条候选有跨越许可，实体净空为正。有实体时给出保守毫米下界和限制它的实体。
    Clear(Option<Clearance<'a>>),
    /// 同一候选位置上的车身点落入实体的水平及竖直内界。
    Contact {
        /// 发生接触的实体。
        boundary: BoundaryHit<'a>,
        /// 包含见证位置的闭区间，从候选起点量起，单位毫米。
        at_mm: [u64; 2],
        /// 该点在车体前、左、上轴上的坐标，单位米。
        body_point_m: [f64; 3],
    },
    /// 整车与禁跨边界相交。
    Denied {
        /// 生效的规则或默认禁止的边界。
        boundary: BoundaryHit<'a>,
        /// 包含见证位置的闭区间，从候选起点量起，单位毫米。
        at_mm: [u64; 2],
        /// 车身实际触线的走廊站位包络，单位毫米。
        touch_station_mm: [i64; 2],
    },
    /// 仍可能影响判定的第一个区间。
    Unproven {
        /// 候选参数，单位毫米。
        range_mm: [u64; 2],
        /// 已定位的边界。
        boundary: Option<BoundaryHit<'a>>,
        /// 未证原因。
        reason: Failure,
    },
}
/// 整车实体与跨越判定、连续已证前缀及独立工作计数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SweepReport<'a> {
    /// 有序扫过结果。
    pub outcome: SweepOutcome<'a>,
    /// 连续完成的安全前缀。
    pub covered_prefix_mm: u64,
    /// 已扣的工作项。
    pub work: u32,
    /// 预算耗尽时仍待检查的后缀。
    pub unchecked_mm: Option<[u64; 2]>,
}
/// 两项均通过时该车型的候选才满足静态几何准入。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeometryReport<'a> {
    /// 姿态、路幅和转向。
    pub tracks: TrackReport,
    /// 实体净空和静态跨越规则。
    pub sweep: SweepReport<'a>,
}
impl GeometryReport<'_> {
    /// 将证据中的局部名改借自目标修订的同一所有者、同一接缝。只处理字符串的寿命。
    /// 调用方仍须独立核实所有依赖、候选和几何内容，不能据此推断两次核对等价。
    #[must_use]
    pub fn resolve_names<'n>(
        self,
        net: &'n SharedNetworkRevision,
        stop: &super::Cancellation,
    ) -> Option<GeometryReport<'n>> {
        use SweepOutcome::*;
        let hit = |old: BoundaryHit<'_>| -> Option<BoundaryHit<'n>> {
            let key = if let Some(name) = old.key {
                let entries = net.station_mapping().boundary_extents();
                let start = entries
                    .partition_point(|e| (e.owner, e.left_index) < (old.owner, old.left_index));
                let mut found = None;
                for row in &entries[start..] {
                    if stop.is_cancelled() {
                        return None;
                    }
                    if (row.owner, row.left_index) != (old.owner, old.left_index) {
                        break;
                    }
                    if row.local_key() == name {
                        found = Some(row.local_key());
                        break;
                    }
                }
                Some(found?)
            } else {
                None
            };
            Some(BoundaryHit {
                owner: old.owner,
                left_index: old.left_index,
                key,
            })
        };
        let sweep = self.sweep;
        let outcome = match sweep.outcome {
            Clear(None) => Clear(None),
            Clear(Some(c)) => Clear(Some(Clearance {
                lower_m: c.lower_m,
                boundary: hit(c.boundary)?,
                range_nm: c.range_nm,
            })),
            Contact {
                boundary,
                at_mm,
                body_point_m,
            } => Contact {
                boundary: hit(boundary)?,
                at_mm,
                body_point_m,
            },
            Denied {
                boundary,
                at_mm,
                touch_station_mm,
            } => Denied {
                boundary: hit(boundary)?,
                at_mm,
                touch_station_mm,
            },
            Unproven {
                range_mm,
                boundary,
                reason,
            } => Unproven {
                range_mm,
                boundary: match boundary {
                    Some(b) => Some(hit(b)?),
                    None => None,
                },
                reason,
            },
        };
        Some(GeometryReport {
            tracks: self.tracks,
            sweep: SweepReport {
                outcome,
                covered_prefix_mm: sweep.covered_prefix_mm,
                work: sweep.work,
                unchecked_mm: sweep.unchecked_mm,
            },
        })
    }

    /// 路幅、转向、跨越许可及净空均取得连续证明。
    #[must_use]
    pub fn feasible(&self) -> bool {
        matches!(self.tracks.outcome, super::TrackOutcome::Covered(_))
            && matches!(self.sweep.outcome, SweepOutcome::Clear(_))
    }
}
/// 一次候选查询的两项独立逻辑预算。较小的调用预算可用于逐级准入。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GeometryWorkLimits {
    /// 姿态、路幅与转向。
    pub tracks: u32,
    /// 规则与实体。
    pub sweep: u32,
}
impl GeometryWorkLimits {
    /// 生产查询的两项硬上限。
    pub const STANDARD: Self = Self {
        tracks: super::TRACK_WORK_LIMIT,
        sweep: SWEEP_WORK_LIMIT,
    };
}

#[derive(Clone, Copy)]
struct Seam<'a> {
    id: BoundaryHit<'a>,
    line: BoundaryLine,
    extents: &'a [BoundaryExtent],
    permits: &'a [CrossingPermit],
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct BoundaryLine {
    // 两缘之和保留奇数毫米间隔的半毫米中线。最大值由两个 i32 或两个 u32 限定。
    twice_offsets_mm: [i64; 2],
    twice_error_mm: u64,
}
impl BoundaryLine {
    pub(super) fn edge(offsets_mm: [i32; 2], error_mm: u32) -> Self {
        Self {
            twice_offsets_mm: offsets_mm.map(|v| 2 * i64::from(v)),
            twice_error_mm: 2 * u64::from(error_mm),
        }
    }

    pub(super) fn lane_edge(lane: &LaneFootprint, side: usize) -> Self {
        Self::edge(lane.ends_mm.map(|ends| ends[side]), lane.error_mm)
    }

    pub(super) fn middle(left: &LaneFootprint, right: &LaneFootprint) -> Self {
        Self {
            twice_offsets_mm: std::array::from_fn(|i| {
                i64::from(left.ends_mm[i][1]) + i64::from(right.ends_mm[i][0])
            }),
            twice_error_mm: u64::from(left.error_mm) + u64::from(right.error_mm),
        }
    }

    fn offsets_mm(self) -> [f64; 2] {
        self.twice_offsets_mm.map(|mm| mm as f64 * 0.5)
    }

    fn error_m(self) -> I {
        I::point(self.twice_error_mm as f64) / I::point(2_000.)
    }

    pub(super) fn lateral(&self, c: &Candidate<'_, '_>, s: I) -> I {
        let [a, b] = self.offsets_mm();
        ((I::point(a) + I::point(b - a) * (s - c.origin) / c.length) / I::point(1_000.))
            .with_error(self.error_m().hi)
    }
    pub(super) fn slope(&self, c: &Candidate<'_, '_>) -> I {
        let [a, b] = self.offsets_mm();
        let err = I::point(2.) * self.error_m();
        ((I::point(b - a) / I::point(1_000.)).with_error(err.hi)) / c.length
    }
}

fn boundaries<'a>(
    c: &Candidate<'a, '_>,
    work: &mut Work,
    mut visit: impl FnMut(Seam<'a>, &mut Work) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let r = c.network.traffic().relations();
    let m = c.network.station_mapping();
    let mut seam = |owner, left_index, line, work: &mut Work| {
        let key = (owner, left_index);
        let k = |r: &BoundaryExtent| (r.owner, r.left_index);
        let lo = partition(&m.extents, |r| k(r) < key, work)?;
        let count = partition(&m.extents[lo..], |r| k(r) == key, work)?;
        let pk = |p: &CrossingPermit| (p.owner, p.left_index);
        let first = partition(&m.permits, |p| pk(p) < key, work)?;
        let permits = partition(&m.permits[first..], |p| pk(p) == key, work)?;
        visit(
            Seam {
                id: BoundaryHit {
                    owner,
                    left_index,
                    key: None,
                },
                line,
                extents: &m.extents[lo..lo + count],
                permits: &m.permits[first..first + permits],
            },
            work,
        )
    };
    let footprint = |lane, work: &mut Work| {
        let i = partition(&m.footprints, |r| r.lane < lane, work)?;
        work.charge()?;
        m.footprints
            .get(i)
            .filter(|r| r.lane == lane)
            .ok_or(Failure::Unavailable)
    };
    let has_gap = |owner, left_index, work: &mut Work| {
        if m.gaps.is_empty() {
            return Ok(false);
        }
        let key = (owner, left_index);
        let i = partition(&m.gaps, |g| (g.owner, g.left_index) < key, work)?;
        work.charge()?;
        Ok(m.gaps
            .get(i)
            .is_some_and(|g| (g.owner, g.left_index) == key))
    };
    let corridor = c.query.corridor;
    work.charge()?;
    let elements = r.corridor_elements(corridor).ok_or(Failure::Binding)?;
    for (i, pair) in elements.windows(2).enumerate() {
        work.charge()?;
        let line = match pair[0] {
            CorridorElement::RoadSection(s) => {
                work.charge()?;
                let lane = *r
                    .section_lanes(s)
                    .and_then(|l| l.last())
                    .ok_or(Failure::Binding)?;
                let left = footprint(lane, work)?;
                if let CorridorElement::RoadSection(next) = pair[1]
                    && has_gap(BoundaryOwner::Corridor(corridor), i as u32, work)?
                {
                    work.charge()?;
                    let lane = *r
                        .section_lanes(next)
                        .and_then(|l| l.first())
                        .ok_or(Failure::Binding)?;
                    BoundaryLine::middle(left, footprint(lane, work)?)
                } else {
                    BoundaryLine::lane_edge(left, 1)
                }
            }
            CorridorElement::FacilityBand(b) => {
                let i = partition(&m.bands, |r| r.ordinal < b, work)?;
                work.charge()?;
                let band = m
                    .bands
                    .get(i)
                    .filter(|r| r.ordinal == b)
                    .ok_or(Failure::Unavailable)?;
                BoundaryLine::edge(band.right_mm, band.error_mm)
            }
        };
        seam(BoundaryOwner::Corridor(corridor), i as u32, line, work)?;
    }
    for element in elements {
        work.charge()?;
        if let CorridorElement::RoadSection(s) = *element {
            work.charge()?;
            let lanes = r.section_lanes(s).ok_or(Failure::Binding)?;
            let owner = BoundaryOwner::Section(s);
            for (j, pair) in lanes.windows(2).enumerate() {
                let left = footprint(pair[0], work)?;
                // 共边在加载时已验证重合；只有显式间隔需要读取另一侧以求中线。
                let line = if has_gap(owner, j as u32, work)? {
                    BoundaryLine::middle(left, footprint(pair[1], work)?)
                } else {
                    BoundaryLine::lane_edge(left, 1)
                };
                seam(owner, j as u32, line, work)?;
            }
        }
    }
    Ok(())
}

struct Body<'a> {
    pose: &'a Pose,
    motion: &'a Motion,
    shape: BodyEnvelope,
}
impl Body<'_> {
    fn world(&self) -> Vector {
        let [a, b, c] = self.shape.ranges();
        self.pose.point(a, b, c)
    }
    fn vertex(&self, q: [f64; 3]) -> Vector {
        let [a, b, c] = q.map(I::point);
        self.pose.point(a, b, c)
    }
    fn nearest_local(&self, target: [f64; 3]) -> [f64; 3] {
        let axes = [self.pose.forward, self.pose.left, self.pose.up].map(|v| v.map(mid));
        let limits = self.shape.extents();
        std::array::from_fn(|i| {
            (0..3)
                .map(|j| (target[j] - mid(self.pose.rear[j])) * axes[i][j])
                .sum::<f64>()
                .clamp(limits[i][0], limits[i][1])
        })
    }
}
fn horizontal(p: Vector) -> Horizontal {
    [p[0], p[2]]
}
fn mid(x: I) -> f64 {
    x.lo + (x.hi - x.lo) * 0.5
}
impl<'a> Clearance<'a> {
    /// 合并两段净空下界，保留限制更严的实体及其原行程位置。
    #[must_use]
    pub fn minimum(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        nearer(a, b)
    }
}
fn nearer<'a>(a: Option<Clearance<'a>>, b: Option<Clearance<'a>>) -> Option<Clearance<'a>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(
            if a.lower_m < b.lower_m
                || (a.lower_m == b.lower_m && (a.range_nm, a.boundary) <= (b.range_nm, b.boundary))
            {
                a
            } else {
                b
            },
        ),
        _ => a.or(b),
    }
}
#[derive(Clone, Copy)]
enum Verdict<'a> {
    Clear(Option<Clearance<'a>>),
    Contact {
        boundary: BoundaryHit<'a>,
        at_nm: u64,
        body_point_m: [f64; 3],
    },
    Denied {
        boundary: BoundaryHit<'a>,
        at_nm: u64,
        touch_station_m: [f64; 2],
    },
    Unproven {
        range_nm: [u64; 2],
        boundary: Option<BoundaryHit<'a>>,
        reason: Failure,
    },
}

impl<'a> Verdict<'a> {
    fn report(self) -> SweepOutcome<'a> {
        match self {
            Self::Clear(clearance) => SweepOutcome::Clear(clearance),
            Self::Contact {
                boundary,
                at_nm,
                body_point_m,
            } => SweepOutcome::Contact {
                boundary,
                at_mm: enclosing_mm([at_nm; 2]),
                body_point_m,
            },
            Self::Denied {
                boundary,
                at_nm,
                touch_station_m: [lo, hi],
            } => {
                let mm = I { lo, hi } * I::point(1_000.);
                SweepOutcome::Denied {
                    boundary,
                    at_mm: enclosing_mm([at_nm; 2]),
                    touch_station_mm: [mm.lo.floor() as i64, mm.hi.ceil() as i64],
                }
            }
            Self::Unproven {
                range_nm,
                boundary,
                reason,
            } => SweepOutcome::Unproven {
                range_mm: enclosing_mm(range_nm),
                boundary,
                reason,
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClearanceMetric {
    Spatial,
    Side,
}
fn witness_key(v: Verdict<'_>) -> Option<(u64, BoundaryHit<'_>)> {
    let (at, b) = match v {
        Verdict::Contact {
            at_nm, boundary, ..
        }
        | Verdict::Denied {
            at_nm, boundary, ..
        } => (at_nm, boundary),
        _ => return None,
    };
    Some((at, b))
}
fn combine<'a>(a: Verdict<'a>, b: Verdict<'a>) -> Verdict<'a> {
    use Verdict::*;
    if let (Some(x), Some(y)) = (witness_key(a), witness_key(b)) {
        return if x <= y { a } else { b };
    }
    match (a, b) {
        (Clear(a), Clear(b)) => Clear(nearer(a, b)),
        (Contact { .. } | Denied { .. }, _) => a,
        (_, Contact { .. } | Denied { .. }) => b,
        (Unproven { .. }, _) => a,
        _ => b,
    }
}
struct Sweep<'a, 'q> {
    candidate: Candidate<'a, 'q>,
    shape: BodyEnvelope,
    result: Verdict<'a>,
    prefix: u64,
    unchecked: Option<[u64; 2]>,
    witness: Option<(u64, Verdict<'a>)>,
}
fn check_motion<'a>(
    c: &Candidate<'a, '_>,
    shape: BodyEnvelope,
    m: &Motion,
    range: [u64; 2],
    metric: ClearanceMetric,
    work: &mut Work,
) -> Result<Verdict<'a>, Failure> {
    let pose = c.pose(m, work)?;
    let body = Body {
        pose: &pose,
        motion: m,
        shape,
    };
    let mut result = Verdict::Clear(None);
    let complete = boundaries(c, work, |s, work| {
        let mut observe = |v: Result<Verdict<'a>, Failure>, boundary| -> Result<(), Failure> {
            let v = match v {
                Err(Failure::WorkLimit) => return Err(Failure::WorkLimit),
                Err(reason) => Verdict::Unproven {
                    range_nm: range,
                    boundary: Some(boundary),
                    reason,
                },
                Ok(v) => v,
            };
            result = combine(result, v);
            Ok(())
        };
        if metric == ClearanceMetric::Spatial {
            observe(rule::check(c, &body, s, range, work), s.id)?;
        }
        for e in s.extents {
            work.charge()?;
            if let Some(payload) = e.payload
                && !matches!(payload, BoundaryPayload::Rule { .. })
            {
                observe(
                    obstacle::check(c, &body, s, e, range, metric, work),
                    BoundaryHit {
                        key: Some(e.local_key()),
                        ..s.id
                    },
                )?;
            }
        }
        Ok(())
    });
    if witness_key(result).is_none() {
        complete?;
    }
    Ok(result)
}
impl<'a> Sweep<'a, '_> {
    fn check(&self, m: &Motion, range: [u64; 2], work: &mut Work) -> Result<Verdict<'a>, Failure> {
        check_motion(
            &self.candidate,
            self.shape,
            m,
            range,
            ClearanceMetric::Spatial,
            work,
        )
    }
    fn visit(&mut self, range: [u64; 2], depth: u8, work: &mut Work) {
        if self.witness.is_some_and(|(at, _)| range[0] >= at) {
            return;
        }
        let result = work.charge().and_then(|()| {
            self.candidate
                .trace
                .piece(&self.candidate.surface, range, work)
        });
        let mut split = None;
        let mut result = match result {
            Ok(Piece::Join { at, .. }) => {
                split = Some((at, depth));
                Ok(Verdict::Clear(None))
            }
            Ok(Piece::Motion(m)) => self.check(&m, range, work),
            Err(e) => Err(e),
        }
        .unwrap_or_else(|reason| Verdict::Unproven {
            range_nm: range,
            boundary: None,
            reason,
        });
        if work.exhausted {
            self.unchecked = Some([range[0], work.end_nm(self.candidate.trace_length_nm)]);
        }
        if let Verdict::Unproven { reason, .. } = result {
            if reason == Failure::WorkLimit {
                self.unchecked = Some([range[0], work.end_nm(self.candidate.trace_length_nm)]);
            }
            if matches!(
                reason,
                Failure::Boundary | Failure::Pose | Failure::Projection
            ) && depth < 20
                && range[1] - range[0] > 1
            {
                let mid = range[0] + (range[1] - range[0]) / 2;
                split = Some((mid, depth + 1));
                if reason == Failure::Boundary {
                    // 保留右侧已经证实的具体见证，即使左侧触碰起始位置落在输入误差带内。
                    // 单点也无法消除的实体/规则不确定性，不会因继续二分该点而消失。
                    for at in [range[0], mid, range[1]] {
                        if self.witness.is_some_and(|(old, _)| at >= old) {
                            continue;
                        }
                        let probe = work
                            .charge()
                            .and_then(|()| {
                                self.candidate
                                    .trace
                                    .piece(&self.candidate.surface, [at, at], work)
                            })
                            .and_then(|piece| match piece {
                                Piece::Motion(m) => self.check(&m, [at, at], work),
                                Piece::Join { .. } => Err(Failure::Binding),
                            });
                        match probe {
                            Ok(found @ (Verdict::Contact { .. } | Verdict::Denied { .. })) => {
                                self.witness = Some((at, found));
                                if at == range[0] {
                                    result = found;
                                    split = None;
                                    break;
                                }
                            }
                            Ok(Verdict::Unproven {
                                boundary: Some(_),
                                reason: Failure::Boundary,
                                ..
                            }) if at == mid => {
                                split = None;
                            }
                            Err(Failure::WorkLimit) => {
                                self.unchecked =
                                    Some([range[0], work.end_nm(self.candidate.trace_length_nm)]);
                                split = None;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if let Some((mid, depth)) = split {
            self.visit([range[0], mid], depth, work);
            if !work.exhausted
                && !matches!(
                    self.result,
                    Verdict::Contact { .. } | Verdict::Denied { .. }
                )
            {
                self.visit([mid, range[1]], depth, work);
            }
        } else {
            self.result = combine(self.result, result);
            if matches!(self.result, Verdict::Clear(_)) {
                self.prefix = range[1];
            }
        }
    }
}
impl SharedNetworkRevision {
    /// 从同一修订、车型和候选计算四轮、转向、跨越规则和整车实体净空。
    /// 两项工作各自计数，超出标准上限的请求取标准上限。
    #[must_use]
    pub fn vehicle_geometry(
        &self,
        query: &TrackQuery<'_>,
        steering: SteeringLimits,
        body: BodyEnvelope,
        budgets: GeometryWorkLimits,
    ) -> GeometryReport<'_> {
        self.geometry_report::<false>(query, steering, body, budgets)
    }

    pub(crate) fn geometry_report<const PARALLEL: bool>(
        &self,
        query: &TrackQuery<'_>,
        steering: SteeringLimits,
        body: BodyEnvelope,
        budgets: GeometryWorkLimits,
    ) -> GeometryReport<'_> {
        let tracks = self.track_report::<PARALLEL>(query, steering, budgets.tracks);
        let work = Work::new(budgets.sweep.min(SWEEP_WORK_LIMIT));
        let sweep = self.sweep_report(query, body, work);
        GeometryReport { tracks, sweep }
    }

    pub(super) fn sweep_report(
        &self,
        query: &TrackQuery<'_>,
        body: BodyEnvelope,
        mut work: Work<'_>,
    ) -> SweepReport<'_> {
        let range_mm = work.travel_mm(query);
        let bound = if body.valid(query.axles.wheelbase_m) {
            Candidate::bind(self, query, &mut work)
        } else {
            Err(Failure::InvalidInput)
        };
        let (outcome, prefix, unchecked) = match bound {
            Ok(candidate) => {
                let range = range_mm.map(|p| p * super::NM_PER_MM);
                let mut sweep = Sweep {
                    candidate,
                    shape: body,
                    result: Verdict::Clear(None),
                    prefix: range[0],
                    unchecked: None,
                    witness: None,
                };
                sweep.visit(range, 0, &mut work);
                (
                    sweep
                        .witness
                        .map_or(sweep.result, |(_, w)| combine(sweep.result, w))
                        .report(),
                    sweep.prefix / 1_000_000,
                    sweep.unchecked.map(enclosing_mm),
                )
            }
            Err(reason) => (
                SweepOutcome::Unproven {
                    range_mm,
                    boundary: None,
                    reason,
                },
                range_mm[0],
                work.exhausted.then_some(range_mm),
            ),
        };
        SweepReport {
            outcome,
            covered_prefix_mm: prefix,
            work: work.used,
            unchecked_mm: unchecked,
        }
    }
}

#[cfg(test)]
mod gap_tests {
    use super::*;
    #[test]
    fn middle_retains_half_millimetres_and_both_edges_keep_their_own_error() {
        let lane = |ends_mm, error_mm| LaneFootprint {
            lane: laneflow_static_contract::AuthoringLaneOrdinal::from_raw(0),
            ends_mm,
            error_mm,
            supports_wheel: true,
        };
        let a = lane([[1600, -1600], [1700, -1700]], 1);
        let b = lane([[-1701, -4901], [-1803, -5003]], 2);
        let mid = BoundaryLine::middle(&a, &b);
        assert_eq!(mid.offsets_mm(), [-1650.5, -1751.5]);
        assert_eq!(mid.twice_error_mm, 3);
        assert_eq!(
            BoundaryLine::lane_edge(&a, 1).offsets_mm(),
            [-1600., -1700.]
        );
        assert_eq!(
            BoundaryLine::lane_edge(&b, 0).offsets_mm(),
            [-1701., -1803.]
        );
    }
}
