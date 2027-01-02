//! 行程参数从原出发点量起，投影站位始终在原走廊上。每条运动只分窗一轮。
use crate::{Gap, Strategy, Trial, Witness, margin::add};
use laneflow_static_network::vehicle::{
    Clearance, Failure, GeometryReport, GeometryWindow, ProjectionAudit, RearAxleTrace,
    SweepOutcome, TrackOutcome,
};

pub(crate) const BASE_LENGTH_MM: u64 = 5_000;
const MARGIN: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMode {
    /// 仅专项工作额度耗尽，在原投影域内复查。
    WorkLimit,
    /// 投影尚未证实，按车型、朝向与后轴站位选取求根窗口。
    Projection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Main,
    /// 切口位置（毫米）。单独核对两侧及共同端点。
    Seam(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowStep<'n> {
    pub kind: WindowKind,
    pub window: GeometryWindow,
    pub geometry: GeometryReport<'n>,
    pub projection: ProjectionAudit,
    /// 轮端、车头、轴间、车尾各自的第一个缺口。投影未证后不再重试本窗该部位的后缀。
    pub gaps: [Option<Gap>; 4],
    /// 已包含建窗、几何、调姿复核、静态余量及归并。
    pub work: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowReport<'n> {
    pub mode: WindowMode,
    pub initial: GeometryReport<'n>,
    pub domain_mm: [u64; 2],
    pub decreasing: Option<bool>,
    /// 按后、前顺序给出，不含余量。无安全上界时沿用原范围。
    pub extents_mm: Option<[u64; 2]>,
    pub margin_mm: u64,
    /// 本轮采用的主体窗长，末窗按行程余量裁短。单位毫米。
    pub main_span_mm: u64,
    pub expected: u64,
    pub steps: Vec<WindowStep<'n>>,
}

impl WindowMode {
    pub(crate) fn for_geometry(g: GeometryReport<'_>) -> Option<Self> {
        let track = match g.tracks.outcome {
            TrackOutcome::Covered(_) => None,
            TrackOutcome::Unproven { reason, .. } => Some(reason),
            _ => return None,
        };
        let sweep = match g.sweep.outcome {
            SweepOutcome::Clear(_) => None,
            SweepOutcome::Unproven { reason, .. } => Some(reason),
            _ => return None,
        };
        let mut retry = None;
        for reason in [track, sweep].into_iter().flatten() {
            match reason {
                Failure::Projection => retry = Some(Self::Projection),
                Failure::WorkLimit => {
                    retry.get_or_insert(Self::WorkLimit);
                }
                _ => return None,
            }
        }
        retry
    }
}

fn outward(m: f64) -> Option<u64> {
    let n = (m * 1_000.).ceil();
    if !n.is_finite() || n < 0. || n >= (1_u64 << 53) as f64 {
        return None;
    }
    Some(n as u64 + u64::from(m.mul_add(1_000., -n) > 0.))
}

fn extents(t: &Trial<'_>) -> Option<[u64; 2]> {
    let extra = match t.strategy {
        Strategy::FixedReference => 0.,
        Strategy::VariableBody(active) => {
            let state = active.domain.map(|[a, b]| a.abs().max(b.abs()));
            Witness::state_bound(state, t.body)
        }
    };
    // 前轴求根的辅助带包含在 [0,轴距]，扩大量同时覆盖所有允许调姿后的扫过盒。
    let rear = add(t.body.rear_overhang_m, extra)[1];
    let front = add(t.body.front_from_rear_m, extra)[1].max(t.track.axles.wheelbase_m);
    Some([outward(rear)?, outward(front)?])
}

#[derive(Clone, Copy)]
pub(crate) struct Plan {
    mode: WindowMode,
    length: u64,
    main_span_mm: u64,
    domain: [u64; 2],
    stations: Option<[u64; 2]>,
    extents: Option<[u64; 2]>,
}

impl Plan {
    pub fn new(t: &Trial<'_>, mode: WindowMode) -> Option<Self> {
        let trace = t.track.trace;
        let length = trace.length_mm();
        let stations = match trace {
            RearAxleTrace::Corridor(c) => Some(c.stations_mm),
            RearAxleTrace::Line(_) => None,
        };
        let plan = Self {
            mode,
            length,
            main_span_mm: length
                .div_ceil(crate::budget::main_window_capacity(t))
                .max(BASE_LENGTH_MM),
            domain: t.track.station_window_mm,
            stations,
            extents: extents(t),
        };
        if length <= plan.main_span_mm && plan.projection([0, length]) == plan.domain {
            return None;
        }
        Some(plan)
    }

    pub fn count(self) -> u64 {
        self.length.div_ceil(self.main_span_mm).max(1) * 2 - 1
    }

    pub fn report(self, initial: GeometryReport<'_>) -> WindowReport<'_> {
        WindowReport {
            mode: self.mode,
            initial,
            domain_mm: self.domain,
            decreasing: self.stations.map(|[a, b]| a > b),
            extents_mm: self.extents,
            margin_mm: if self.mode == WindowMode::Projection {
                MARGIN
            } else {
                0
            },
            main_span_mm: self.main_span_mm,
            expected: self.count(),
            steps: Vec::new(),
        }
    }

    /// 姿态可达性计算复用相同的主体窗。共端默认落在后一窗，末点仍在最后一窗。
    pub fn main_at(self, at_mm: u64) -> GeometryWindow {
        self.step(((at_mm / self.main_span_mm) * 2).min(self.count() - 1))
            .1
    }

    pub fn step(self, index: u64) -> (WindowKind, GeometryWindow) {
        let start = index / 2 * self.main_span_mm;
        let (kind, travel_mm) = if index.is_multiple_of(2) {
            (
                WindowKind::Main,
                [start, self.length.min(start + self.main_span_mm)],
            )
        } else {
            let at = start + self.main_span_mm;
            let radius = if self.mode == WindowMode::WorkLimit {
                1
            } else {
                1_000
            };
            (
                WindowKind::Seam(at),
                [at - radius, self.length.min(at + radius)],
            )
        };
        (
            kind,
            GeometryWindow {
                travel_mm,
                projection_mm: self.projection(travel_mm),
            },
        )
    }

    fn projection(self, travel: [u64; 2]) -> [u64; 2] {
        let (WindowMode::Projection, Some([s, e]), Some([rear, front])) =
            (self.mode, self.stations, self.extents)
        else {
            return self.domain;
        };
        let [a, b] = travel;
        let (lo, hi, left, right) = if s < e {
            (s + a, s + b, rear, front)
        } else {
            (s - b, s - a, front, rear)
        };
        [
            lo.saturating_sub(left + MARGIN).max(self.domain[0]),
            hi.saturating_add(right + MARGIN).min(self.domain[1]),
        ]
    }
}

// 仅合并同一条原轨迹上的闭区间。确定反例优先，各窗未证明细随报告保留。
pub(crate) fn merge<'n>(all: &mut GeometryReport<'n>, part: GeometryReport<'n>) {
    use SweepOutcome::{Clear, Contact, Denied, Unproven as SweepGap};
    use TrackOutcome::{Covered, Infeasible, Outside, Unproven as TrackGap};
    let (a, b) = (&mut all.tracks, part.tracks);
    a.work += b.work;
    if matches!(a.outcome, Covered(_)) {
        a.covered_prefix_mm = b.covered_prefix_mm;
    }
    a.unchecked_mm = a.unchecked_mm.or(b.unchecked_mm);
    a.outcome = match (a.outcome, b.outcome) {
        (Covered(p), Covered(q)) => Covered(p.hull(q)),
        (Covered(_), other) | (TrackGap { .. }, other @ (Outside { .. } | Infeasible { .. })) => {
            other
        }
        (first, _) => first,
    };
    let (a, b) = (&mut all.sweep, part.sweep);
    a.work += b.work;
    if matches!(a.outcome, Clear(_)) {
        a.covered_prefix_mm = b.covered_prefix_mm;
    }
    a.unchecked_mm = a.unchecked_mm.or(b.unchecked_mm);
    a.outcome = match (a.outcome, b.outcome) {
        (Clear(p), Clear(q)) => Clear(Clearance::minimum(p, q)),
        (Clear(_), other)
        | (SweepGap { .. }, other @ (Contact { .. } | Denied { .. }))
        | (Contact { .. }, other @ Denied { .. }) => other,
        (first, _) => first,
    };
}
