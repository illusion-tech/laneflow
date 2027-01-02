use std::num::NonZeroU64;

use laneflow_static_contract::{CanonicalFrameOrdinal, NetworkRevisionId};
use laneflow_static_network::{
    CorridorElement, SharedNetworkRevision,
    vehicle::{BodyEnvelope, Cancellation, RearAxleTrace, SteeringLimits, TrackQuery},
};

use crate::Error;

/// 行程、车型和载荷的稳定身份。绕回同一地点的行程也保留完整的经过次序。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub journey: u64,
    pub model: u64,
    pub load: u64,
}

/// 单轮竖直行程。零位闭区间包括测量误差，两个限值均为非负幅度，单位米。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Travel {
    pub zero_m: [f64; 2],
    pub compression_m: f64,
    pub droop_m: f64,
}

/// 两轴额外联动的声明。只支持同轴左右差值受限、两轴间无额外联动的车型。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Coupling {
    IndependentAxles { front_m: f64, rear_m: f64 },
}

/// 责任来源确认的侧方及上方无障碍内包。按规范 x、y、z 给出扣除全部误差后的闭盒。
/// 该声明补充路网自带边界，不能替代路网的扫过与跨越规则。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClearVolume {
    pub source: NonZeroU64,
    pub revision: NetworkRevisionId,
    pub frame: CanonicalFrameOrdinal,
    pub interior_m: [[f64; 2]; 3],
}

/// 三个分量依次为相对参考姿态的竖直升降量（米）、纵向坡度增量、横向坡度增量。
pub type State = [f64; 3];
/// 一个模式内联合允许的闭盒。固定自由度用单点闭区间声明。
pub type Domain = [[f64; 2]; 3];

/// 同一模式的一个有向区间。相邻阶段在共同端点上同时生效。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Phase {
    pub end_mm: u64,
    pub domain: Domain,
}

/// 来源允许的一整条工作模式序列。不同序列不能在行程中途相互切换。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Schedule<'a> {
    pub id: NonZeroU64,
    pub phases: &'a [Phase],
}

/// 单模式全程有效，或明确列出全部允许的工作模式序列。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Modes<'a> {
    Single,
    Alternatives(&'a [Schedule<'a>]),
}

/// 有来源的主动联合控制域。所有阶段都受同一载荷、速度、速率和入口、出口约束。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveBody<'a> {
    pub source: NonZeroU64,
    pub model: u64,
    pub load: u64,
    pub speed_m_s: [f64; 2],
    pub domain: Domain,
    pub rates: State,
    pub entry: Domain,
    pub exit: Domain,
    pub modes: Modes<'a>,
    /// 已有冲突保护覆盖的参考坐标系包络。未提供时只允许复用零调整。
    pub protected: Option<BodyEnvelope>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Strategy<'a> {
    FixedReference,
    VariableBody(&'a ActiveBody<'a>),
}

impl Strategy<'_> {
    /// 当前核对规则需要的逻辑暂存字节。覆盖有界的待处理栈，不计输出、线程栈或分配器开销。
    #[must_use]
    pub const fn scratch_bytes(self) -> u32 {
        let bytes = crate::motion::SCRATCH_BYTES
            + match self {
                Self::FixedReference => 0,
                Self::VariableBody(_) => crate::control::SCRATCH_BYTES,
            };
        bytes as u32
    }
}

const _: () = assert!(
    crate::motion::SCRATCH_BYTES + crate::control::SCRATCH_BYTES
        <= Limits::MAX.scratch_bytes as usize
);

/// 整个工况的额度，参考运动和主动调姿试探共用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub work: u32,
    pub rows: u32,
    pub bytes: u32,
    /// 独占本工况求证期间的逻辑暂存，不能挪用其他工况的余量。
    pub scratch_bytes: u32,
}

impl Limits {
    /// 首版待校准的上限。
    pub const MAX: Self = Self {
        work: 1_048_576,
        rows: 512,
        bytes: 65_536,
        scratch_bytes: 8 << 20,
    };
}

/// 试验车型的依据。假设试件可以做独立对照，不能代替声明的车型进入路网覆盖清单。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehicleBasis {
    /// 调用方按实际车型及载荷声明参数，并负责核实来源。
    Declared,
    /// 仅用于试算的假设试件。
    Hypothetical,
}

/// 一次独立试算。完整后轴轨迹、同层投影域及车型轴距由 track 共同绑定。
/// 以恒定实际后轴车速行驶，允许对一个静止姿态求值。刚体尺寸和限值按给定精确值解释。
#[derive(Clone, Copy, Debug)]
pub struct Trial<'a> {
    pub key: Key,
    pub basis: VehicleBasis,
    /// 车型、载荷、轮廓及行程参数的来源版本。
    pub source: NonZeroU64,
    pub track: TrackQuery<'a>,
    pub steering: SteeringLimits,
    pub body: BodyEnvelope,
    /// 按前左、前右、后左、后右排序。
    pub wheels: [Travel; 4],
    pub coupling: Coupling,
    /// 车头、轴间、车尾全宽平底相对后轴沿车身上向的高度闭区间，含误差，单位米。
    pub underside_m: [[f64; 2]; 3],
    /// 缺资料时保留“侧方及上方障碍未核对”，仍可交付其他独立违规证据。
    pub surroundings: Option<ClearVolume>,
    pub strategy: Strategy<'a>,
    pub limits: Limits,
}

fn ordered([a, b]: [f64; 2]) -> bool {
    a.is_finite() && b.is_finite() && a <= b
}

fn within([a, b]: [f64; 2], [lo, hi]: [f64; 2]) -> bool {
    ordered([a, b]) && lo <= a && b <= hi
}

fn nonnegative(v: f64) -> bool {
    v.is_finite() && v >= 0.
}

fn body_valid(b: BodyEnvelope, wheelbase: f64) -> bool {
    nonnegative(b.rear_overhang_m)
        && b.front_from_rear_m.is_finite()
        && b.front_from_rear_m >= wheelbase
        && b.half_width_m.is_finite()
        && b.half_width_m > 0.
        && ordered(b.heights_m)
        && b.heights_m[0] < b.heights_m[1]
}

impl Trial<'_> {
    pub(crate) fn validate(
        &self,
        network: &SharedNetworkRevision,
        stop: &Cancellation,
    ) -> Result<(), Error> {
        let q = &self.track;
        let invalid = Error::InvalidInput(self.key);
        let binding = Error::Binding(self.key);
        let mapping = network.station_mapping();
        let end = mapping
            .corridor_domain(q.corridor)
            .ok_or(binding)?
            .length_mm();
        if q.revision != network.network_revision()
            || mapping
                .surface_spans(q.corridor)
                .first()
                .is_some_and(|s| s.frame != q.frame)
            || q.traversable_lanes.is_empty()
            || q.station_window_mm != [0, end]
        {
            return Err(binding);
        }
        if end == 0
            || end.checked_mul(1_000_000).is_none()
            || q.trace.length_mm().checked_mul(1_000_000).is_none()
        {
            return Err(invalid);
        }
        let trace_valid = match q.trace {
            RearAxleTrace::Line(t) => {
                t.heading_xz != [0.; 2]
                    && t.start_xz_m
                        .into_iter()
                        .chain(t.heading_xz)
                        .all(f64::is_finite)
            }
            RearAxleTrace::Corridor(t) => {
                t.stations_mm[0] != t.stations_mm[1]
                    && t.stations_mm.into_iter().all(|s| s <= end)
                    && t.from_m.into_iter().chain(t.to_m).all(f64::is_finite)
            }
        };
        let a = q.axles;
        let s = self.steering;
        let Coupling::IndependentAxles { front_m, rear_m } = self.coupling;
        if !trace_valid
            || !a.wheelbase_m.is_finite()
            || a.wheelbase_m <= 0.
            || !a.half_track_m.is_finite()
            || a.half_track_m <= 0.
            || !nonnegative(a.reference_height_m)
            || !body_valid(self.body, a.wheelbase_m)
            || self.body.half_width_m < a.half_track_m
            || !(0. ..std::f64::consts::FRAC_PI_2).contains(&s.max_angle_rad)
            || !nonnegative(s.max_rate_rad_s)
            || !nonnegative(s.speed_m_s)
            || (q.trace.length_mm() != 0 && s.speed_m_s == 0.)
            || !nonnegative(front_m)
            || !nonnegative(rear_m)
            || !self
                .underside_m
                .iter()
                .all(|&h| within(h, self.body.heights_m))
            || !self.wheels.iter().all(|w| {
                ordered(w.zero_m)
                    && w.zero_m[0] >= 0.
                    && nonnegative(w.compression_m)
                    && nonnegative(w.droop_m)
            })
        {
            return Err(invalid);
        }
        if let Some(space) = self.surroundings {
            if space.revision != q.revision || space.frame != q.frame {
                return Err(binding);
            }
            if !space.interior_m.into_iter().all(ordered) {
                return Err(invalid);
            }
        }
        if let Strategy::VariableBody(active) = self.strategy
            && ((active.model, active.load) != (self.key.model, self.key.load)
                || !ordered(active.speed_m_s)
                || active.speed_m_s[0] < 0.
                || !within([s.speed_m_s; 2], active.speed_m_s)
                || !active.domain.into_iter().all(ordered)
                || !active.rates.into_iter().all(nonnegative)
                || !active.accepts(active.entry)
                || !active.accepts(active.exit)
                || !active.valid_modes(q.trace.length_mm(), stop)?
                || active
                    .protected
                    .is_some_and(|b| !body_valid(b, a.wheelbase_m)))
        {
            return Err(Error::Capability(self.key));
        }

        // 在零工作额度下也要拒绝异走廊、逆序或重复车道，不能等到轮迹分类才检查。
        let relations = network.traffic().relations();
        let mut lanes = q.traversable_lanes.iter().peekable();
        for element in relations.corridor_elements(q.corridor).ok_or(binding)? {
            if stop.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if let CorridorElement::RoadSection(section) = *element {
                for lane in relations.section_lanes(section).ok_or(binding)? {
                    if stop.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    lanes.next_if_eq(&lane);
                    if lanes.peek().is_none() {
                        return Ok(());
                    }
                }
            }
        }
        Err(binding)
    }
}

pub(crate) const MAX_PHASES: usize = 16;
pub(crate) const MAX_SCHEDULES: usize = 16;

impl ActiveBody<'_> {
    fn accepts(&self, domain: Domain) -> bool {
        domain
            .into_iter()
            .zip(self.domain)
            .all(|(range, bounds)| within(range, bounds))
    }

    fn valid_modes(&self, length: u64, stop: &Cancellation) -> Result<bool, Error> {
        let Modes::Alternatives(list) = self.modes else {
            return Ok(true);
        };
        if list.is_empty() || list.len() > MAX_SCHEDULES {
            return Ok(false);
        }
        let mut last = None;
        for schedule in list {
            if stop.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if last.is_some_and(|id| id >= schedule.id)
                || schedule.phases.is_empty()
                || schedule.phases.len() > MAX_PHASES
            {
                return Ok(false);
            }
            last = Some(schedule.id);
            let mut begin = 0;
            for phase in schedule.phases {
                if !self.accepts(phase.domain) || (length > 0 && phase.end_mm <= begin) {
                    return Ok(false);
                }
                begin = phase.end_mm;
            }
            if begin != length || (length == 0 && schedule.phases.len() != 1) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn schedules(&self) -> usize {
        match self.modes {
            Modes::Single => 1,
            Modes::Alternatives(list) => list.len(),
        }
    }
}
