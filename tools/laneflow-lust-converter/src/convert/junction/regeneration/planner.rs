//! 为一个路口的机动选取接点并构造连接。
//!
//! 先按各机动所需的长度为每条车道的一端定下接点，同一端的机动共用。有机动因此取不到
//! 连接时，只为这些机动的车道另找接点；仍不成时，整个路口逐条机动另找接点。取得连接却没有
//! 达到目标半径或 80 m 渐变段的机动，再逐条改选接点。一次改选给出整个路口的一份结果，
//! 各机动都不比改选前差、整个路口更好时采用。最后，达到目标的转弯逐条改找占用更短、同样
//! 达到目标的接点，各机动离目标都不更远、来回拐都不更大时采用。仍有机动取不到连接时，最后
//! 单独为它们补，见 [`completion`]。
//!
//! 进出车道方向相差不到 0.17 rad 的机动按横移处理，适用渐变段的长度；其余按转弯处理。这个划分
//! 在选接点和构造连接之前就定下。
//!
//! 最小半径的目标：方向相差不小于 30° 的转弯是 6 m，不到 30° 的直行按道路限速定。直行因此使别的
//! 机动变差时，整个路口都以 6 m 为目标重新规划。

mod completion;
mod surveyed;

use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::{BTreeMap, HashMap, HashSet},
    ops::ControlFlow,
};

use laneflow_compiler::GeometryDirectionProfile;

use super::{
    ExternalLane, JunctionInput, ManeuverInput, PlanningSource, canonical_points, invalid_strip,
    regeneration_strip,
    stations::{Kept, LaneEnd, Side, source_arclength},
};
use crate::{
    ModelFault, RejectionCode, Result,
    output::{
        clearance::{BODY_CONTACT_METERS, Extent, may_touch, sources_touch},
        emit::{
            SUMO_LANE_WIDTH_METERS,
            junction_regeneration::{JunctionReplacement, JunctionStation},
        },
        geom::{
            junction_curve::{
                Anchor, Connection, ConnectionShape, Corner, Curve, MOTORWAY_TAPER_METERS,
                RELAXED_WEAVE_LIMIT_DEGREES, RadiusGoal, STRAIGHT_DEGREES, SingleCurveRejection,
                TARGET_RADIUS_METERS, WEAVE_LIMIT_DEGREES, reaches_target, single_curve,
                single_turn,
            },
            junction_sweep::{SweepRejection, SweepSurface},
        },
    },
    sumo::SUMO_ID_PREFIX,
};

pub(crate) use surveyed::SurveyedPlan;

type Point = [f64; 3];

/// 转弯在一条车道上最多占用的长度。转角很大时，6 m 半径需要的切线长会远超过它。
const TURN_REACH_METERS: f64 = 15.0;
/// 近似直行按实测求所需长度的精度。
const CURVE_LENGTH_PRECISION_METERS: f64 = 0.1;
/// 接点越过车道折点后重求占用长度的精度，与按实测求切线长的精度相同。
const SHORTENING_PRECISION_METERS: f64 = 1e-3;
/// 判断横移是否超过半条车道时容许的换算误差。来源坐标给到厘米，换算到规范坐标再相减的
/// 误差比它小几个数量级；恰好半条车道的横移不因路口所在的坐标改判。
const SHIFT_TOLERANCE_METERS: f64 = 1e-6;
/// 筛选路口外的车道时，在车身相接的距离之外另留的余量：连接和车道发布时各自舍入的移动
/// 都远小于它。
const NEARBY_SLACK_METERS: f64 = 0.01;
/// 横移的最大偏角约为 1.875 × 横移 / 长度。一来一回合计不超过 10° 时，长度约为横移的
/// 24 倍。
const TAPER_LENGTH_PER_SHIFT: f64 = 24.0;
/// 接点避开来源折点时，两端各可能少占将近 1 m。为保证长度，选接点时多要的长度。
const TAPER_MARGIN_METERS: f64 = 2.0;
/// 渐变段在普通道路的一条车道上最多占用的长度和比例。
const TAPER_REACH_METERS: f64 = 45.0;
const TAPER_SHARE: f64 = 0.4;
/// 为一条机动改选接点或缩短占用时，最多按几组新接点重算整个路口。
const IMPROVEMENT_TRIALS: usize = 8;
/// 在一组接点上核对各条候选的路面时，最多使用的计算量，其中每条候选至多用八分之一。
/// 核对一条候选的计算量随它的长度增加，两端接点相距较远时按距离多给，否则排在后面的候选
/// 轮不到。
const STATIONS_WORK: usize = 8_000_000;
const STATIONS_WORK_PER_METER: f64 = 250_000.0;
/// 渐变段改选接点时，一侧少占、另一侧补足的步长。
const TAPER_STEP_METERS: f64 = 5.0;

/// 候选没有通过的次数，按原因。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CandidateCounts {
    /// 中心线越出可用路面。
    pub(crate) outside_surface: usize,
    pub(crate) unproven: usize,
    pub(crate) invalid: usize,
    pub(crate) work_limit: usize,
    /// 来回拐超过上限。
    pub(crate) weave: usize,
    /// 与路口外的其他车道新靠近到车身可能相碰。
    pub(crate) near_lane: usize,
}

/// 一条机动没有取得连接的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MissingConnection {
    /// 进出车道上的到达站位不给接点留位置。
    Attachment(String),
    /// 候选都没有通过，按原因计数。只计按通常的来回拐上限规划整个路口时的候选，[`completion`] 单独
    /// 补连接时的候选不计入。
    Candidates(CandidateCounts),
}

impl MissingConnection {
    /// 候选最后差在哪一项：先留在路面内，再满足来回拐上限，最后才核对路口外的车道。
    pub(crate) fn code(&self) -> RejectionCode {
        match self {
            Self::Candidates(counts) if counts.near_lane > 0 => RejectionCode::ConnectionNearLane,
            Self::Candidates(counts) if counts.weave > 0 => RejectionCode::ConnectionWeave,
            _ => RejectionCode::ConnectionMissing,
        }
    }

    /// 全部机动原因相同时取该原因，否则只说明缺少连接。
    pub(super) fn shared_code<'a>(reasons: impl IntoIterator<Item = &'a Self>) -> RejectionCode {
        let mut codes = reasons.into_iter().map(Self::code);
        let first = codes.next().unwrap_or(RejectionCode::ConnectionMissing);
        if codes.all(|code| code == first) {
            first
        } else {
            RejectionCode::ConnectionMissing
        }
    }
}

/// 一条连接的形状，在规划的中心线上量得。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlannedShape {
    pub(crate) curve: ConnectionShape,
    /// 最小半径的目标。
    pub(crate) target_radius_m: f64,
    /// 高速公路出入口的渐变段连同路口内的部分按发布坐标量得的长度。其他连接没有这一项。
    pub(crate) taper_m: Option<f64>,
}

#[derive(Clone, Default)]
pub(super) struct JunctionPlan<'p> {
    /// 与所选机动的次序一致。
    pub(super) replacements: Vec<JunctionReplacement>,
    /// 与 `replacements` 一一对应。
    pub(super) shapes: Vec<PlannedShape>,
    pub(super) missing: Vec<(&'p str, MissingConnection)>,
}

impl<'p> JunctionPlan<'p> {
    /// 各机动的最小半径离转弯的目标、渐变段长度离它的目标还差的比例。没有取得连接的都为 1。
    fn turn_shortfalls(&self) -> BTreeMap<&str, [f64; 2]> {
        let planned = self.replacements.iter().zip(&self.shapes);
        let gaps = |shape: &PlannedShape| {
            shortfalls(
                shape.curve.min_radius_m,
                TARGET_RADIUS_METERS,
                shape.taper_m.map(|length| (length, MOTORWAY_TAPER_METERS)),
            )
        };
        (planned.map(|(row, shape)| (row.path_id.as_str(), gaps(shape))))
            .chain(self.missing.iter().map(|&(id, _)| (id, [1.0; 2])))
            .collect()
    }

    /// 没有取得连接的机动数，和来回拐放宽了的机动数。依次比较，小的更好。
    fn unmet(&self) -> (usize, usize) {
        let relaxed = (self.shapes.iter()).filter(|shape| !shape.curve.within_weave_limit(false));
        (self.missing.len(), relaxed.count())
    }

    /// 是否不如 `other`。先按 [`Self::unmet`] 比较；相同时，有机动的最小半径或渐变段长度比 `other`
    /// 里离转弯的目标、渐变段的目标更远，就不如它，一项更近不能抵消另一项更远。
    fn falls_behind(&self, other: &Self) -> bool {
        let order = self.unmet().cmp(&other.unmet());
        if order.is_ne() {
            return order.is_gt();
        }
        let gaps = self.turn_shortfalls();
        (other.turn_shortfalls().iter())
            .any(|(id, other)| gaps[id].iter().zip(other).any(|(gap, other)| gap > other))
    }
}

/// 最小半径和渐变段长度各自离目标还差的比例。达到目标时为零。
fn shortfalls(radius_m: f64, target_m: f64, taper: Option<(f64, f64)>) -> [f64; 2] {
    let taper = taper.map_or(0.0, |(length, least)| 1.0 - length / least);
    [1.0 - radius_m / target_m, taper].map(|gap| gap.max(0.0))
}

/// [`shortfalls`] 中较大的一个。
fn shortfall(radius_m: f64, target_m: f64, taper: Option<(f64, f64)>) -> f64 {
    let [radius, taper] = shortfalls(radius_m, target_m, taper);
    radius.max(taper)
}

/// 接点未定时先试哪里。
#[derive(Clone, Copy, Eq, PartialEq)]
enum Preference {
    /// 离按所需长度定下的接点近的在前，少影响共用该车道的其他机动。
    Assigned,
    /// 占用原车道较短的在前。
    Shortest,
    /// 渐变段先试够长的，不够长的由长到短；其余与 `Assigned` 相同。
    Target,
}

type EndKey<'a> = (&'a str, Side);
type Ends<'a> = BTreeMap<EndKey<'a>, std::result::Result<LaneEnd<'a>, String>>;
type Stations<'a> = BTreeMap<EndKey<'a>, JunctionStation>;
/// 一条机动在进出车道上的接点。
type Pair = (JunctionStation, JunctionStation);
/// 缩短一轮中已做过的预先核对：被核对的机动、它两端的接点，以及它是否更差。
type Prechecked = Vec<((usize, Pair), bool)>;

/// 一次规划的结果和所用的接点。
struct Attempt<'a, 'p> {
    plan: JunctionPlan<'p>,
    stations: Stations<'a>,
    /// 各机动离目标的差距，次序与 [`Planner::maneuvers`] 一致。没有取得连接的为 1。
    shortfalls: Vec<f64>,
    /// 各机动连接的来回拐，单位千分之一度，次序同上。没有取得连接的取最大值。
    weaves: Vec<u32>,
    /// 取得连接的机动在进出车道上占用的长度之和，共用的一端只计一次。
    occupied_m: f64,
}

impl Attempt<'_, '_> {
    /// 没有机动比 `floor` 里离目标更远。
    fn keeps(&self, floor: &[f64]) -> bool {
        let mut rows = self.shortfalls.iter().zip(floor);
        rows.all(|(new, old)| new <= old)
    }

    /// 与 `current` 相比，没有机动离目标更远或来回拐更大。
    fn holds(&self, current: &Self) -> bool {
        self.keeps(&current.shortfalls)
            && (self.weaves.iter().zip(&current.weaves)).all(|(new, old)| new <= old)
    }

    /// 没有达到目标的机动数，和各机动离目标的差距之和。两项依次比较，小的更好。占用只在
    /// [`Planner::shorten`] 里比较。
    fn score(&self) -> (usize, f64) {
        let short = self.shortfalls.iter().filter(|&&gap| gap > 0.0).count();
        (short, self.shortfalls.iter().sum())
    }
}

#[derive(Clone)]
struct Maneuver<'a, 'p> {
    path_id: &'p str,
    input: &'a ManeuverInput<'a>,
    /// 来源内部车道依次相连的点列。
    internal: Vec<Point>,
    rings: [Vec<[f64; 2]>; 3],
    /// 最小半径的目标：转弯为 6 m，直行按道路限速定。
    target: RadiusGoal,
    /// 规划采用的目标。整个路口改按转弯的目标规划时，直行的也是 6 m。
    goal: RadiusGoal,
    /// 进出车道上需要占用的长度。
    wanted: [f64; 2],
    /// 渐变段连同路口内的部分至少应有的长度。只有高速公路出入口不为零。
    taper_m: f64,
    /// 两条车道的方向相交出转角，不是近似直行。
    turns: bool,
    /// 按通常的上限取不到连接，来回拐放宽到 [`RELAXED_WEAVE_LIMIT_DEGREES`]。
    relaxed: bool,
}

pub(super) struct Planner<'a, 'p> {
    source: &'a PlanningSource<'a>,
    ends: Ends<'a>,
    /// 按所需长度定下的接点。
    assigned: Stations<'a>,
    maneuvers: Vec<Maneuver<'a, 'p>>,
    /// 连接可能靠近的路口外车道。
    nearby: Vec<&'a ExternalLane>,
    /// 曾使候选落选的路口外车道。候选新靠近多条车道时只记先查到的一条。
    blocking: RefCell<HashSet<&'a str>>,
    /// 同一入口分出的机动的出口车道，以及同一出口汇入的机动的入口车道。
    related: HashMap<&'a str, HashSet<&'a str>>,
}

impl<'a, 'p> Planner<'a, 'p> {
    pub(super) fn new(
        junction: &'a JunctionInput<'a>,
        source: &'a PlanningSource<'a>,
        path_ids: &[&'p str],
    ) -> Result<Self> {
        let by_id: HashMap<_, _> = junction
            .maneuvers
            .iter()
            .map(|maneuver| (maneuver.path.id.as_str(), maneuver))
            .collect();
        let internal_lanes: HashMap<_, _> = source
            .network
            .lanes
            .iter()
            .filter(|lane| lane.function_internal)
            .map(|lane| (lane.id.as_str(), lane))
            .collect();
        let mut seen = HashSet::with_capacity(path_ids.len());
        let mut ends = Ends::new();
        let mut maneuvers = Vec::with_capacity(path_ids.len());
        for &path_id in path_ids {
            if !seen.insert(path_id) {
                return Err(ModelFault::RegenerationManeuverDuplicate.at(
                    [path_id.to_string()],
                    format!("duplicate regeneration maneuver {path_id:?}"),
                ));
            }
            let input = *by_id.get(path_id).ok_or_else(|| {
                ModelFault::RegenerationManeuverForeign.at(
                    [path_id.to_string()],
                    format!(
                        "regeneration maneuver {path_id:?} does not belong to selected junction"
                    ),
                )
            })?;
            let mut strips = Vec::with_capacity(2);
            for (lane, side) in [(input.entry, Side::Entry), (input.exit, Side::Exit)] {
                let points = canonical_points(source.network, lane)?;
                let width = lane
                    .width
                    .map(|width| width.to_f64())
                    .transpose()?
                    .unwrap_or(SUMO_LANE_WIDTH_METERS);
                strips.push(
                    regeneration_strip(&points, width, side == Side::Entry)
                        .ok_or_else(|| invalid_strip(&lane.id))?,
                );
                let laneflow_id = match side {
                    Side::Entry => &input.path.entry_edge_id,
                    Side::Exit => &input.path.exit_edge_id,
                };
                ends.entry((lane.id.as_str(), side)).or_insert_with(|| {
                    let kept = Kept {
                        stop_line: side == Side::Entry
                            && junction.fixed_departures.contains(laneflow_id),
                        arrivals: source.arrival_sites.get(&lane.id),
                        window: junction.source_windows.get(laneflow_id).copied(),
                    };
                    LaneEnd::new(lane, points, side, kept).map_err(|error| error.to_string())
                });
            }
            let mut internal = Vec::new();
            let mut speed = input.entry.speed.to_f64()?.min(input.exit.speed.to_f64()?);
            for id in &input.path.internal_edge_ids {
                if let Some(lane) = id
                    .strip_prefix(SUMO_ID_PREFIX)
                    .and_then(|id| internal_lanes.get(id))
                {
                    internal.extend(canonical_points(source.network, lane)?);
                    speed = speed.min(lane.speed.to_f64()?);
                }
            }
            let [entry, exit] = <[_; 2]>::try_from(strips).expect("two approach strips");
            maneuvers.push(Maneuver {
                path_id,
                input,
                internal,
                rings: [
                    junction.contour.iter().map(|&[x, _, z]| [x, z]).collect(),
                    entry,
                    exit,
                ],
                target: RadiusGoal::straight(speed),
                goal: RadiusGoal::turn(),
                wanted: [0.0; 2],
                taper_m: 0.0,
                turns: false,
                relaxed: false,
            });
        }
        for maneuver in &mut maneuvers {
            if let [Some(entry), Some(exit)] = maneuver.ends(&ends) {
                let [start, finish] = [entry, exit].map(|end| end.anchor(end.mouth()));
                maneuver.turns = Corner::between(start, finish).is_some();
                if turn_degrees(start, finish) >= STRAIGHT_DEGREES {
                    maneuver.target = RadiusGoal::turn();
                }
            }
            if !junction.turn_targets {
                maneuver.goal = maneuver.target.clone();
            }
            maneuver.want_lengths(source, &ends);
        }
        // 连接只会落在各机动的可用路面里：路口轮廓，以及进出车道按车道宽度展开的条带。
        // 条带比车道中心线宽，只按中心线取范围会漏掉靠近条带边缘的车道。
        let surface: Vec<Point> = maneuvers
            .iter()
            .flat_map(|maneuver| maneuver.rings.iter().flatten())
            .map(|&[x, z]| [x, 0.0, z])
            .collect();
        let area = Extent::of(&surface);
        let nearby = source
            .external
            .iter()
            .filter(|lane| {
                lane.extent
                    .within(area, BODY_CONTACT_METERS + NEARBY_SLACK_METERS)
            })
            .collect();
        let mut related: HashMap<_, HashSet<_>> = HashMap::new();
        for a in &junction.maneuvers {
            let lanes = related.entry(a.path.id.as_str()).or_default();
            for b in &junction.maneuvers {
                if a.entry.id == b.entry.id {
                    lanes.insert(b.exit.id.as_str());
                }
                if a.exit.id == b.exit.id {
                    lanes.insert(b.entry.id.as_str());
                }
            }
        }
        Ok(Self {
            source,
            assigned: Self::assign_stations(&ends, &maneuvers),
            ends,
            maneuvers,
            nearby,
            blocking: RefCell::default(),
            related,
        })
    }

    /// 把 `setbacks` 里各条入口车道的停止线从 `plan` 所用的接点起后移，单位毫米，返回实际后移的
    /// 距离。其余接点仍按原来的规则选取。有车道移不到位时返回 `None`。
    pub(super) fn set_back(
        &mut self,
        plan: &JunctionPlan<'p>,
        setbacks: &BTreeMap<&str, u32>,
    ) -> Option<BTreeMap<&'a str, u32>> {
        let mut moved = BTreeMap::new();
        for maneuver in &self.maneuvers {
            let [key, _] = maneuver.keys();
            let Some(&setback) = setbacks.get(maneuver.input.path.entry_edge_id.as_str()) else {
                continue;
            };
            if moved.contains_key(key.0) {
                continue;
            }
            let from = (plan.replacements.iter())
                .find(|replacement| replacement.path_id == maneuver.path_id)?
                .entry;
            let end = self.ends.get_mut(&key)?.as_mut().ok()?;
            moved.insert(key.0, end.set_back(from, setback)?);
        }
        self.assigned = Self::assign_stations(&self.ends, &self.maneuvers);
        Some(moved)
    }

    /// 直行按道路限速定的半径较大，可以多占进出车道，但不能使哪条机动因此取不到连接，或离转弯
    /// 的目标、渐变段的目标更远，也不能使来回拐须放宽的机动增多。有这样的情况时，整个路口都按转弯的
    /// 目标规划。
    pub(super) fn plan(&self) -> JunctionPlan<'p> {
        self.plan_with_fallback().0
    }

    /// 规划的结果。为它另按转弯的目标规划过时，一并给出那一次的规划器和结果。
    fn plan_with_fallback(&self) -> (JunctionPlan<'p>, Option<(Self, JunctionPlan<'p>)>) {
        let best = self.select();
        let turn = RadiusGoal::turn();
        if best
            .plan
            .turn_shortfalls()
            .values()
            .all(|&gaps| gaps == [0.0; 2])
            || self.maneuvers.iter().all(|maneuver| maneuver.goal == turn)
        {
            return (self.complete(best), None);
        }
        let settled = self.with_turn_targets();
        let other = settled.select();
        // 补连接会挤占别的机动，所以补之前就定下采用哪一份，补过以后另一份缺得更少、放宽得更少时
        // 才换。
        let behind = best.plan.falls_behind(&other.plan);
        let (plan, other) = (self.complete(best), settled.complete(other));
        (self.blocking.borrow_mut()).extend(settled.blocking.borrow().iter());
        let behind = match plan.unmet().cmp(&other.unmet()) {
            Ordering::Equal => behind,
            order => order.is_gt(),
        };
        let chosen = if behind { other.clone() } else { plan };
        (chosen, Some((settled, other)))
    }

    /// 同一路口，各机动都按转弯的目标规划。
    fn with_turn_targets(&self) -> Self {
        let mut maneuvers = self.maneuvers.clone();
        for maneuver in &mut maneuvers {
            maneuver.goal = RadiusGoal::turn();
            maneuver.want_lengths(self.source, &self.ends);
        }
        self.with_maneuvers(maneuvers)
    }

    /// 同一路口，机动换成 `maneuvers`。
    fn with_maneuvers(&self, maneuvers: Vec<Maneuver<'a, 'p>>) -> Self {
        Self {
            source: self.source,
            assigned: Self::assign_stations(&self.ends, &maneuvers),
            ends: self.ends.clone(),
            maneuvers,
            nearby: self.nearby.clone(),
            blocking: RefCell::default(),
            related: self.related.clone(),
        }
    }

    fn select(&self) -> Attempt<'a, 'p> {
        let mut best = self.fill();
        self.improve(&mut best);
        self.shorten(&mut best);
        best
    }

    /// 依次放宽接点，取第一个为全部机动取得连接的结果；都不成时返回缺得最少的一个。
    fn fill(&self) -> Attempt<'a, 'p> {
        let mut best = self.connect(self.assigned.clone(), Preference::Assigned);
        if best.plan.missing.is_empty() {
            return best;
        }
        let kept = self.without_missing(&best, &Stations::new(), &[]);
        let searched_all = kept.is_empty() && self.maneuvers.len() == 1;
        let mut widen = |stations, preference| {
            let attempt = self.connect(stations, preference);
            if attempt.plan.missing.len() < best.plan.missing.len() {
                best = attempt;
            }
            best.plan.missing.is_empty()
        };
        // 只有一条机动时，两种次序试的是同一批接点。
        if !widen(kept, Preference::Assigned) && !searched_all {
            widen(Stations::new(), Preference::Shortest);
        }
        best
    }

    /// 放开没有取得连接的机动的接点，`pinned` 中的接点和 `settled` 中的机动除外。
    fn without_missing(
        &self,
        attempt: &Attempt<'a, 'p>,
        pinned: &Stations<'a>,
        settled: &[&'p str],
    ) -> Stations<'a> {
        let mut stations = attempt.stations.clone();
        for maneuver in &self.maneuvers {
            let missing = &attempt.plan.missing;
            if missing.iter().any(|(id, _)| *id == maneuver.path_id)
                && !settled.contains(&maneuver.path_id)
            {
                for key in maneuver.keys() {
                    if !pinned.contains_key(&key) {
                        stations.remove(&key);
                    }
                }
            }
        }
        stations
    }

    /// 没有达到目标的机动逐条改选接点，其他机动跟着使用新的接点。两端原有的接点都留作候选，
    /// 可以只改一端。
    ///
    /// 一次改选得到整个路口的一份结果。各机动都不比改选前差，并且没有达到目标的机动更少，
    /// 或者同样多而差距之和更小时采用。一条机动的改选连带让别的机动达到目标，也由此算作
    /// 更好；先采用的小改善可以让给后来达到目标的改选。
    fn improve(&self, best: &mut Attempt<'a, 'p>) {
        let floor = best.shortfalls.clone();
        for (index, maneuver) in self.maneuvers.iter().enumerate() {
            let shortfall = best.shortfalls[index];
            if shortfall == 0.0 {
                continue;
            }
            let keys = maneuver.keys();
            let mut open = best.stations.clone();
            for key in &keys {
                open.remove(key);
            }
            // 没有位置或路面放连接时，保留原结果。
            let Ok(mut search) =
                self.search(maneuver, &open, &[&best.stations], Preference::Target)
            else {
                continue;
            };
            let mut tried = 0;
            let mut better: Option<Attempt<'a, 'p>> = None;
            // 这条机动自己的连接要比 `reached` 更近目标，才为它重算整个路口。一份结果让别的
            // 机动比现在差时，可以因整个路口更好而暂时领先，但不抬高这个门槛，也不结束尝试：
            // 后面可能有不牺牲别的机动的结果。每组接点只交出一次，重算时得到同一条连接。
            let mut reached = shortfall;
            let mut take = |pair, connection: Connection| {
                if maneuver.shortfall(&connection) >= reached {
                    return ControlFlow::Continue(());
                }
                tried += 1;
                let attempt = self.follow(&open, &stations_at(keys, pair), &[]);
                let leading = better.as_ref().unwrap_or(best);
                if attempt.keeps(&floor) && attempt.score() < leading.score() {
                    if attempt.keeps(&best.shortfalls) {
                        reached = attempt.shortfalls[index];
                    }
                    better = Some(attempt);
                }
                if reached == 0.0 || tried == IMPROVEMENT_TRIALS {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            };
            search.each(&mut take);
            if let Some(attempt) = better {
                *best = attempt;
            }
        }
    }

    /// 达到目标的转弯逐条改找占用更短的接点，其他机动跟着使用新的接点。每端的候选是各档位、
    /// 初配的接点和当前的接点；两端组合中取两端都不比现在长、合计更短的，按合计占用从短到长。
    /// 只量几何就达不到目标半径的先剔除，其余在这组接点上构造实测最好的转弯，核对路面和其他
    /// 车道。转弯达到目标、来回拐不比原连接大时，先单独核对用到被改动端点的其他机动，没有一条
    /// 离目标更远或来回拐更大才为它重算整个路口。重算至多 [`IMPROVEMENT_TRIALS`] 次，预先核对
    /// 跳过的候选不计入；取第一份符合 [`Attempt::holds`]、整个路口占用更短的结果。
    ///
    /// 重算后，缩短开始时就取不到连接的机动不再放开接点重选：初配放宽和改选已为它们另找过
    /// 接点。缺连接的机动在比较中记为离目标最远、来回拐最大，仍取不到连接不算更差。
    fn shorten(&self, best: &mut Attempt<'a, 'p>) {
        for (index, maneuver) in self.maneuvers.iter().enumerate() {
            if !maneuver.turns || best.shortfalls[index] > 0.0 {
                continue;
            }
            let [Some(entry), Some(exit)] = maneuver.ends(&self.ends) else {
                continue;
            };
            let keys = maneuver.keys();
            let [Some(from), Some(to)] = keys.map(|key| best.stations.get(&key).copied()) else {
                continue;
            };
            let occupied = |(from, to): Pair| entry.occupied_m(from) + exit.occupied_m(to);
            let (current, weave) = (occupied((from, to)), best.weaves[index]);
            let within = |(start, finish): Pair| {
                entry.occupied_m(start) <= entry.occupied_m(from)
                    && exit.occupied_m(finish) <= exit.occupied_m(to)
            };
            let mut open = best.stations.clone();
            for key in &keys {
                open.remove(key);
            }
            let previous = [&best.stations, &self.assigned];
            let candidates: Vec<_> = (self.pairs(
                maneuver,
                [entry, exit],
                &open,
                &previous,
                Preference::Shortest,
            ))
            .into_iter()
            .filter(|&pair| within(pair) && occupied(pair) < current)
            .filter(|&(start, finish)| {
                let direction = self.source.direction;
                let ends = [entry.anchor(start), exit.anchor(finish)];
                reaches_target(ends[0], ends[1], &maneuver.goal, direction)
            })
            .collect();
            if candidates.is_empty() {
                continue;
            }
            let Ok(mut search) = self.search(maneuver, &open, &[], Preference::Shortest) else {
                continue;
            };
            // 路口里有机动取不到连接时，重算会先为它们定接点，其他机动的核对随之改变，这时不
            // 预先核对。
            let precheck = best.plan.missing.is_empty();
            let settled: Vec<_> = best.plan.missing.iter().map(|(id, _)| *id).collect();
            let mut prechecked = Prechecked::new();
            let mut tried = 0;
            for pair in candidates {
                let Some(turn) = search.best_turn(pair) else {
                    continue;
                };
                if maneuver.shortfall(&turn) > 0.0 || turn.shape.weave_millidegrees() > weave {
                    continue;
                }
                if precheck && self.worsens_others(index, keys, pair, &open, best, &mut prechecked)
                {
                    continue;
                }
                let attempt = self.follow(&open, &stations_at(keys, pair), &settled);
                if attempt.holds(best) && attempt.occupied_m < best.occupied_m {
                    *best = attempt;
                    break;
                }
                tried += 1;
                if tried == IMPROVEMENT_TRIALS {
                    break;
                }
            }
        }
    }

    /// 第 `index` 条机动改用 `pair` 后，用到被改动端点的其他机动是否比 `best` 里离目标更远或
    /// 来回拐更大。接点表与 [`Self::follow`] 第一次重算时相同，计算与 [`Self::connect`] 相同；
    /// 取不到连接的机动由重算放宽接点处理，不算作更差。
    ///
    /// `prechecked` 只在一条目标机动的候选循环内沿用：其间 `open` 和 `best` 不变，被核对机动
    /// 的结果只取决于它自己和它两端的接点。与目标机动共用一端时，目标机动另一端的车道在它的
    /// 关联车道里，核对附近车道前已被排除。
    fn worsens_others(
        &self,
        index: usize,
        keys: [EndKey<'a>; 2],
        pair: Pair,
        open: &Stations<'a>,
        best: &Attempt<'a, 'p>,
        prechecked: &mut Prechecked,
    ) -> bool {
        let moved: Vec<_> = (keys.into_iter().zip([pair.0, pair.1]))
            .filter(|(key, station)| best.stations.get(key) != Some(station))
            .map(|(key, _)| key)
            .collect();
        let mut stations = open.clone();
        stations.extend(stations_at(keys, pair));
        self.maneuvers.iter().enumerate().any(|(other, maneuver)| {
            let ends = maneuver.keys();
            if other == index || !ends.iter().any(|key| moved.contains(key)) {
                return false;
            }
            let at = ends.map(|key| stations.get(&key).copied());
            let key = match at {
                [Some(from), Some(to)] => Some((other, (from, to))),
                _ => None,
            };
            if let Some(&(_, worse)) = prechecked.iter().find(|(seen, _)| Some(*seen) == key) {
                return worse;
            }
            note_precheck();
            let worse = self
                .connect_maneuver(maneuver, &stations, Preference::Assigned)
                .is_ok_and(|(_, connection)| {
                    maneuver.shortfall(&connection) > best.shortfalls[other]
                        || connection.shape.weave_millidegrees() > best.weaves[other]
                });
            if let Some(key) = key {
                prechecked.push((key, worse));
            }
            worse
        })
    }

    /// 改用 `fixed` 中的接点后重算整个路口。其他机动因此取不到连接时放开它们的接点重选，
    /// 并排的渐变段由此一起移到够长的位置。`fixed` 中的接点不再改动；`settled` 中的机动
    /// 取不到连接时保持原样，不放开重选。
    fn follow(
        &self,
        open: &Stations<'a>,
        fixed: &Stations<'a>,
        settled: &[&'p str],
    ) -> Attempt<'a, 'p> {
        let mut stations = open.clone();
        stations.extend(fixed);
        let attempt = self.connect(stations, Preference::Assigned);
        let widened = self.without_missing(&attempt, fixed, settled);
        if widened.len() == attempt.stations.len() {
            return attempt;
        }
        note_widened();
        self.connect(widened, Preference::Target)
    }

    /// 每条车道的一端取全部使用方所需长度的最大值。
    fn assign_stations(ends: &Ends<'a>, maneuvers: &[Maneuver<'a, 'p>]) -> Stations<'a> {
        let mut wanted: BTreeMap<EndKey<'a>, f64> = BTreeMap::new();
        for maneuver in maneuvers {
            for (key, metres) in maneuver.keys().into_iter().zip(maneuver.wanted) {
                let longest = wanted.entry(key).or_default();
                *longest = longest.max(metres);
            }
        }
        wanted
            .into_iter()
            .filter_map(|(key, metres)| {
                let end = ends[&key].as_ref().ok()?;
                Some((key, end.station_within(metres)))
            })
            .collect()
    }

    /// `stations` 里已有的接点不再改动；其余车道由第一条取得连接的机动定下接点。
    fn connect(&self, mut stations: Stations<'a>, preference: Preference) -> Attempt<'a, 'p> {
        // 接点未定的机动在前，其中需要较长车道的先定，其他机动接着使用它定下的位置。
        let rank = |index: usize| {
            let maneuver = &self.maneuvers[index];
            let open = maneuver
                .keys()
                .iter()
                .any(|key| !stations.contains_key(key));
            (open, maneuver.wanted.iter().sum::<f64>())
        };
        let mut order: Vec<_> = (0..self.maneuvers.len()).collect();
        order.sort_by(|&a, &b| {
            let ((open_a, length_a), (open_b, length_b)) = (rank(a), rank(b));
            open_b.cmp(&open_a).then(length_b.total_cmp(&length_a))
        });
        let mut outcomes: Vec<_> = self.maneuvers.iter().map(|_| None).collect();
        for index in order {
            let maneuver = &self.maneuvers[index];
            let outcome = self.connect_maneuver(maneuver, &stations, preference);
            if let Ok((pair, _)) = &outcome {
                stations.extend(maneuver.keys().into_iter().zip([pair.0, pair.1]));
            }
            outcomes[index] = Some(outcome);
        }
        let mut plan = JunctionPlan::default();
        let mut shortfalls = Vec::with_capacity(self.maneuvers.len());
        let mut weaves = Vec::with_capacity(self.maneuvers.len());
        let mut used = BTreeMap::new();
        for (maneuver, outcome) in self.maneuvers.iter().zip(outcomes) {
            match outcome.expect("every maneuver was tried") {
                Ok((pair, connection)) => {
                    debug_assert_eq!(
                        maneuver.keys().map(|key| stations[&key]),
                        [pair.0, pair.1],
                        "a later maneuver moved a shared station"
                    );
                    shortfalls.push(maneuver.shortfall(&connection));
                    weaves.push(connection.shape.weave_millidegrees());
                    for (key, station) in maneuver.keys().into_iter().zip([pair.0, pair.1]) {
                        if let Ok(end) = &self.ends[&key] {
                            used.insert(key, end.occupied_m(station));
                        }
                    }
                    plan.shapes.push(PlannedShape {
                        curve: connection.shape,
                        target_radius_m: maneuver.target.metres(),
                        taper_m: maneuver.taper_length(&connection),
                    });
                    plan.replacements.push(JunctionReplacement {
                        path_id: maneuver.path_id.to_owned(),
                        entry: pair.0,
                        exit: pair.1,
                        points: connection.points,
                        curves: connection.curves,
                        motorway_taper: maneuver.taper_m > 0.0,
                        stop_setback_mm: None,
                        sweep_surface: Some(maneuver.rings.clone()),
                    });
                }
                Err(reason) => {
                    shortfalls.push(1.0);
                    weaves.push(u32::MAX);
                    plan.missing.push((maneuver.path_id, reason));
                }
            }
        }
        Attempt {
            plan,
            stations,
            shortfalls,
            weaves,
            occupied_m: used.values().sum(),
        }
    }

    /// 取第一组可用接点上实测最好的连接，先按转弯构造，取不到时用一条曲线直接连接两端。
    fn connect_maneuver(
        &self,
        maneuver: &Maneuver<'a, 'p>,
        stations: &Stations<'a>,
        preference: Preference,
    ) -> std::result::Result<(Pair, Connection), MissingConnection> {
        let mut search = self.search(maneuver, stations, &[], preference)?;
        let mut found = None;
        let mut take = |pair, connection| {
            found = Some((pair, connection));
            ControlFlow::Break(())
        };
        search.each(&mut take);
        found.ok_or(MissingConnection::Candidates(search.judge.counts))
    }

    /// # Errors
    /// 进出车道上没有位置放接点，或可用路面无效时返回错误。
    fn search<'s>(
        &'s self,
        maneuver: &'s Maneuver<'a, 'p>,
        stations: &Stations<'a>,
        previous: &[&Stations<'a>],
        preference: Preference,
    ) -> std::result::Result<Search<'s, 'a>, MissingConnection> {
        let end = |key: EndKey<'a>| {
            self.ends[&key]
                .as_ref()
                .map_err(|message| MissingConnection::Attachment(message.clone()))
        };
        let [entry_key, exit_key] = maneuver.keys();
        let ends = [end(entry_key)?, end(exit_key)?];
        Ok(Search {
            pairs: self.pairs(maneuver, ends, stations, previous, preference),
            judge: Judge::new(self, maneuver, ends, stations)
                .map_err(MissingConnection::Candidates)?,
            ends,
            goal: &maneuver.goal,
            direction: self.source.direction,
        })
    }

    /// 须与 `maneuver` 的连接核对距离的路口外车道。已定接点的只取留给车道自身的部分。
    fn lanes_beside(
        &self,
        maneuver: &Maneuver<'a, 'p>,
        stations: &Stations<'a>,
    ) -> Vec<NearbyLane<'a>> {
        let related = &self.related[maneuver.input.path.id.as_str()];
        (self.nearby.iter())
            .filter(|lane| !related.contains(lane.id.as_str()))
            .flat_map(|lane| {
                let cut = [Side::Entry, Side::Exit].into_iter().find_map(|side| {
                    let (key, &station) = stations.get_key_value(&(lane.id.as_str(), side))?;
                    Some(self.ends[key].as_ref().ok()?.kept_points(station))
                });
                let source = cut.unwrap_or_else(|| lane.points.clone());
                // 车道还没有发射，按来源折线预估；读回过的另按它在制品中的中心线核对。
                let shapes = std::iter::once(published(&source)).chain(lane.published.clone());
                shapes.map(move |published| NearbyLane {
                    id: &lane.id,
                    extent: Extent::of(&published),
                    published,
                    source: source.clone(),
                })
            })
            .collect()
    }

    /// 可以尝试的两端接点，按 `preference` 的次序。`stations` 里已有的一端只取已定的接点；
    /// 未定的一端取各档位，以及它在 `previous` 各份里原有的接点。
    fn pairs(
        &self,
        maneuver: &Maneuver<'a, 'p>,
        [entry, exit]: [&LaneEnd<'a>; 2],
        stations: &Stations<'a>,
        previous: &[&Stations<'a>],
        preference: Preference,
    ) -> Vec<Pair> {
        let [entry_key, exit_key] = maneuver.keys();
        let fixed = [entry_key, exit_key].map(|key| stations.get(&key).copied());
        let choices = |key: EndKey<'a>, end: &LaneEnd<'_>, fixed: Option<JunctionStation>| {
            if let Some(station) = fixed {
                return vec![station];
            }
            let mut trial = end.trial_stations();
            for &station in previous.iter().filter_map(|stations| stations.get(&key)) {
                if !trial.contains(&station) {
                    trial.push(station);
                }
            }
            trial
        };
        let exits = choices(exit_key, exit, fixed[1]);
        let mut pairs: Vec<_> = choices(entry_key, entry, fixed[0])
            .into_iter()
            .flat_map(|from| exits.iter().map(move |&to| (from, to)))
            .collect();
        if preference == Preference::Target && maneuver.taper_m > 0.0 {
            let mouths = [entry, exit].map(|end| end.anchor(end.mouth()).point);
            let total = maneuver.taper_m + TAPER_MARGIN_METERS - length_m(&mouths);
            // 一端逐步多占，余下的长度按它实际占用的补在另一端。一端到头或已定时，差额仍
            // 落在另一端。
            let steps = |end: &LaneEnd<'_>, fixed: Option<JunctionStation>| {
                let count = (total / TAPER_STEP_METERS).ceil().max(0.0) as usize;
                let stations = (0..=count)
                    .map(|step| end.station_within((step as f64 * TAPER_STEP_METERS).min(total)));
                fixed.map_or_else(|| stations.collect(), |station| vec![station])
            };
            let rest = |end: &LaneEnd<'_>, fixed: Option<JunctionStation>, used: f64| {
                fixed.unwrap_or_else(|| end.station_within(total - used))
            };
            let from_entry = steps(entry, fixed[0])
                .into_iter()
                .map(|from| (from, rest(exit, fixed[1], entry.occupied_m(from))));
            let from_exit = steps(exit, fixed[1])
                .into_iter()
                .map(|to| (rest(entry, fixed[0], exit.occupied_m(to)), to));
            for pair in from_entry.chain(from_exit).collect::<Vec<_>>() {
                if !pairs.contains(&pair) {
                    pairs.push(pair);
                }
            }
        }
        let assigned = |key: EndKey<'a>, end: &LaneEnd<'_>| match preference {
            Preference::Assigned | Preference::Target => end.occupied_m(self.assigned[&key]),
            Preference::Shortest => 0.0,
        };
        let (entry_m, exit_m) = (assigned(entry_key, entry), assigned(exit_key, exit));
        pairs.sort_by_cached_key(|&(from, to)| {
            let millimetres = |metres: f64| (metres * 1_000.0).round() as u64;
            let (entry_at, exit_at) = (entry.occupied_m(from), exit.occupied_m(to));
            // 连接不短于两端接点的直线距离。
            let missing = match preference {
                Preference::Target => {
                    let ends = [entry.anchor(from), exit.anchor(to)].map(|end| end.point);
                    (maneuver.taper_m - length_m(&ends)).max(0.0)
                }
                Preference::Assigned | Preference::Shortest => 0.0,
            };
            (
                millimetres(missing),
                millimetres((entry_at - entry_m).abs() + (exit_at - exit_m).abs()),
                millimetres(entry_at + exit_at),
            )
        });
        pairs
    }
}

/// 一条机动两端的接点表。
fn stations_at<'a>(keys: [EndKey<'a>; 2], pair: Pair) -> Stations<'a> {
    keys.into_iter().zip([pair.0, pair.1]).collect()
}

/// 在一条机动可用的接点上逐个构造连接，交给 `take`，直到它不再要下一个。
struct Search<'s, 'a> {
    ends: [&'s LaneEnd<'a>; 2],
    pairs: Vec<Pair>,
    judge: Judge<'s, 'a>,
    goal: &'s RadiusGoal,
    direction: GeometryDirectionProfile,
}

impl Search<'_, '_> {
    /// 依次交出各组接点和它们的连接，初配和改选都按这个次序：先是一次转过去的转弯，从大到
    /// 小各级半径；各级半径、各组接点都构造不出转弯时，再试直接连接两端的曲线。每组接点只
    /// 交出一次。
    fn each(&mut self, take: &mut impl FnMut(Pair, Connection) -> ControlFlow<()>) {
        let mut turned = false;
        let turns = self.turns(self.goal.steps(), &mut |pair, connection| {
            turned = true;
            take(pair, connection)
        });
        if turns.is_continue() && !turned {
            self.curves(take);
        }
    }

    /// 先直行、再转一次、最后直行的连接，依次取 `steps` 各级的最小半径。
    ///
    /// 名义半径只决定尝试的次序：弯道短时，约 1 m 的测量窗口含有直行段，名义半径较小的
    /// 一级实测可以更大。所以一组接点在某一级第一次取得转弯后，接着试其后各级，取第一个
    /// 实测达到目标半径的，都达不到时取实测半径最大的；实测不超过已有结果的构形只量半径，
    /// 不再核对路面和其他车道。每组接点只交出这一条，整个路口重算时固定这组接点，得到的
    /// 也是同一条。
    fn turns(
        &mut self,
        steps: &[[f64; 2]],
        take: &mut impl FnMut(Pair, Connection) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let mut offered = Vec::new();
        for (index, &step) in steps.iter().enumerate() {
            for position in 0..self.pairs.len() {
                let pair = self.pairs[position];
                if offered.contains(&pair) {
                    continue;
                }
                let Some(found) = self.turn(pair, step, 0.0) else {
                    continue;
                };
                offered.push(pair);
                let best = self.continue_turn(pair, found, &steps[index + 1..]);
                take(pair, best)?;
            }
        }
        ControlFlow::Continue(())
    }

    /// 一组接点上实测最好的转弯，与 [`Self::turns`] 为这组接点交出的相同。
    fn best_turn(&mut self, pair: Pair) -> Option<Connection> {
        let steps = self.goal.steps();
        for (index, &step) in steps.iter().enumerate() {
            if let Some(found) = self.turn(pair, step, 0.0) {
                return Some(self.continue_turn(pair, found, &steps[index + 1..]));
            }
        }
        None
    }

    /// 从 `found` 起接着试 `later` 各级，取第一个实测达到目标半径的，都达不到时取实测半径
    /// 最大的。
    fn continue_turn(
        &mut self,
        pair: Pair,
        mut best: Connection,
        later: &[[f64; 2]],
    ) -> Connection {
        for &step in later {
            if self.goal.is_met(&best.shape) {
                break;
            }
            if let Some(turn) = self.turn(pair, step, best.shape.min_radius_m) {
                best = turn;
            }
        }
        best
    }

    /// 在一组接点上按一级半径构造实测超过 `exceeding` 的转弯。
    fn turn(&mut self, pair: Pair, step: [f64; 2], exceeding: f64) -> Option<Connection> {
        let Self {
            ends,
            judge,
            goal,
            direction,
            ..
        } = self;
        let (start, finish) = (ends[0].anchor(pair.0), ends[1].anchor(pair.1));
        judge.refill(start, finish);
        single_turn(
            start,
            finish,
            goal,
            step,
            *direction,
            exceeding,
            |curve, points| judge.on_surface(curve, points) && judge.clears_lanes(pair, points),
        )
    }

    /// 用一条曲线直接连接两端。
    fn curves(&mut self, take: &mut impl FnMut(Pair, Connection) -> ControlFlow<()>) {
        let Self {
            ends,
            pairs,
            judge,
            goal,
            direction,
        } = self;
        for &pair in &*pairs {
            let (start, finish) = (ends[0].anchor(pair.0), ends[1].anchor(pair.1));
            judge.refill(start, finish);
            let limit = if judge.relaxed {
                RELAXED_WEAVE_LIMIT_DEGREES
            } else {
                WEAVE_LIMIT_DEGREES
            };
            match single_curve(
                start,
                finish,
                goal,
                limit.to_radians(),
                *direction,
                |curve, points, shape| {
                    judge.on_surface(curve, points)
                        && judge.within_weave(shape)
                        && judge.clears_lanes(pair, points)
                },
            ) {
                Ok(connection) => {
                    if take(pair, connection).is_break() {
                        return;
                    }
                }
                Err(SingleCurveRejection::Weave) => judge.counts.weave += 1,
                Err(SingleCurveRejection::NoCandidate) => {}
            }
        }
    }
}

impl<'a> Maneuver<'a, '_> {
    fn keys(&self) -> [EndKey<'a>; 2] {
        [
            (self.input.entry.id.as_str(), Side::Entry),
            (self.input.exit.id.as_str(), Side::Exit),
        ]
    }

    fn ends<'e>(&self, ends: &'e Ends<'a>) -> [Option<&'e LaneEnd<'a>>; 2] {
        self.keys().map(|key| ends[&key].as_ref().ok())
    }

    /// 高速公路出入口的渐变段按发布坐标量得的长度。
    fn taper_length(&self, connection: &Connection) -> Option<f64> {
        (self.taper_m > 0.0).then(|| length_m(&published(&connection.points)))
    }

    /// 离规划采用的目标还差的比例。
    fn shortfall(&self, connection: &Connection) -> f64 {
        shortfall(
            connection.shape.min_radius_m,
            self.goal.metres(),
            (self.taper_length(connection)).map(|length| (length, self.taper_m)),
        )
    }

    /// 按 `goal` 定下进出车道上需要占用的长度。
    fn want_lengths(&mut self, source: &PlanningSource<'_>, ends: &Ends<'a>) {
        if let [Some(entry), Some(exit)] = self.ends(ends) {
            (self.wanted, self.taper_m) = wanted_lengths(source, entry, exit, &self.goal);
        }
    }
}

/// 发布所用的规范坐标。
fn published(points: &[Point]) -> Vec<Point> {
    points
        .iter()
        .map(|point| point.map(|value| f64::from(value as f32)))
        .collect()
}

fn length_m(points: &[Point]) -> f64 {
    source_arclength(points).last().copied().unwrap_or_default()
}

/// 一条机动的候选是否可用：中心线留在可用路面内，来回拐不超过上限，并且不新靠近路口外的
/// 其他车道。
struct Judge<'s, 'a> {
    surface: SweepSurface<'s>,
    /// 当前这组接点还可以使用的计算量，和其中一条候选至多使用的计算量。
    work: usize,
    proof_work: usize,
    counts: CandidateCounts,
    ends: [&'s LaneEnd<'a>; 2],
    internal: &'s [Point],
    /// 须核对的路口外车道。
    lanes: Vec<NearbyLane<'a>>,
    /// 来回拐是否放宽。
    relaxed: bool,
    blocking: &'s RefCell<HashSet<&'a str>>,
}

/// 连接按发布坐标与车道比较，来源按来源坐标比较，与制品读回时相同。
struct NearbyLane<'a> {
    id: &'a str,
    extent: Extent,
    published: Vec<Point>,
    source: Vec<Point>,
}

impl<'s, 'a> Judge<'s, 'a> {
    fn new(
        planner: &'s Planner<'a, '_>,
        maneuver: &'s Maneuver<'a, '_>,
        ends: [&'s LaneEnd<'a>; 2],
        stations: &Stations<'a>,
    ) -> std::result::Result<Self, CandidateCounts> {
        let mut work = STATIONS_WORK;
        let mut counts = CandidateCounts::default();
        let surface = match SweepSurface::prepare(&maneuver.rings, &mut work) {
            Ok(surface) => surface,
            Err(rejection) => {
                counts.record(rejection);
                return Err(counts);
            }
        };
        Ok(Self {
            surface,
            work,
            proof_work: 0,
            counts,
            ends,
            internal: &maneuver.internal,
            lanes: planner.lanes_beside(maneuver, stations),
            relaxed: maneuver.relaxed,
            blocking: &planner.blocking,
        })
    }

    /// 换一组接点时重新给足计算量。
    fn refill(&mut self, start: Anchor, finish: Anchor) {
        let apart = length_m(&[start.point, finish.point]);
        self.work = STATIONS_WORK.max((apart * STATIONS_WORK_PER_METER) as usize);
        self.proof_work = self.work / 8;
    }

    fn on_surface(&mut self, curve: &Curve, points: &[Point]) -> bool {
        if self.work == 0 {
            return false;
        }
        let allowance = self.work.min(self.proof_work);
        let mut remaining = allowance;
        let proof = self
            .surface
            .certify_centerline(curve.controls(), &mut remaining)
            .and_then(|()| {
                self.surface
                    .certify_centerline_chords(points, &mut remaining)
            });
        self.work -= allowance - remaining;
        if let Err(rejection) = proof {
            self.counts.record(rejection);
        }
        proof.is_ok()
    }

    fn within_weave(&mut self, shape: &ConnectionShape) -> bool {
        let within = shape.within_weave_limit(self.relaxed);
        self.counts.weave += usize::from(!within);
        within
    }

    fn clears_lanes(&mut self, pair: Pair, points: &[Point]) -> bool {
        let near = nears(&self.lanes, self.ends, self.internal, pair, points);
        if let Some(lane) = near {
            self.blocking.borrow_mut().insert(lane);
            self.counts.near_lane += 1;
        }
        near.is_none()
    }
}

/// 连接新靠近 `lanes` 中的哪一条车道，取先查到的一条。来源里相距不小于车身接触距离的车道，
/// 连接不得比它更近。
fn nears<'a>(
    lanes: &[NearbyLane<'a>],
    ends: [&LaneEnd<'_>; 2],
    internal: &[Point],
    (entry, exit): Pair,
    points: &[Point],
) -> Option<&'a str> {
    let points = published(points);
    let extent = Extent::of(&points);
    let mut source = None;
    let near = lanes.iter().find(|lane| {
        extent.within(lane.extent, BODY_CONTACT_METERS)
            && may_touch(&points, &lane.published)
            && !sources_touch(
                source.get_or_insert_with(|| {
                    let mut run = ends[0].replaced_points(entry);
                    run.extend_from_slice(internal);
                    run.extend(ends[1].replaced_points(exit));
                    run.dedup();
                    run
                }),
                &lane.source,
            )
    });
    near.map(|lane| lane.id)
}

impl CandidateCounts {
    fn record(&mut self, rejection: SweepRejection) {
        *match rejection {
            SweepRejection::OutsideSurface => &mut self.outside_surface,
            SweepRejection::Unproven => &mut self.unproven,
            SweepRejection::WorkLimit => &mut self.work_limit,
            SweepRejection::InvalidInput
            | SweepRejection::SteeringAngle
            | SweepRejection::SteeringRate => &mut self.invalid,
        } += 1;
    }
}

/// 一条机动需要在进出车道上占用的长度，以及高速公路出入口的渐变段至少应有的长度。两条车道
/// 成角相接时取实测达到目标半径的切线长超出路口的部分，接点越过车道折点时按实际方向缩短；
/// 方向相近时取渐变段超出路口的部分，渐变段须长到来回拐不超过上限、半径达到目标。
fn wanted_lengths(
    source: &PlanningSource<'_>,
    entry: &LaneEnd<'_>,
    exit: &LaneEnd<'_>,
    goal: &RadiusGoal,
) -> ([f64; 2], f64) {
    let [start, finish] = [entry, exit].map(|end| end.anchor(end.mouth()));
    if let Some(corner) = Corner::between(start, finish) {
        let length =
            corner.measured_tangent_length(goal.metres(), [start, finish], source.direction);
        let wanted = [corner.before_m, corner.after_m]
            .map(|room| (length - room).clamp(0.0, TURN_REACH_METERS));
        return (shortest_turn(source, [entry, exit], wanted, goal), 0.0);
    }
    let Some((shift, ahead)) = lateral_shift(start, finish) else {
        return ([0.0; 2], 0.0);
    };
    // 出入口至少错开半条车道。更小的错位是普通的接缝误差。
    let motorway = shift - SUMO_LANE_WIDTH_METERS / 2.0 > SHIFT_TOLERANCE_METERS
        && [entry, exit]
            .iter()
            .any(|end| source.motorways.contains(end.lane.edge_id.as_str()));
    let taper = TAPER_LENGTH_PER_SHIFT * shift;
    let length = taper.max(gentle_length(
        goal.metres(),
        turn_degrees(start, finish).to_radians(),
        shift,
    ));
    let (length, share, longest) = if motorway {
        let least = MOTORWAY_TAPER_METERS + TAPER_MARGIN_METERS;
        (length.max(least), 1.0, f64::INFINITY)
    } else {
        (length, TAPER_SHARE, TAPER_REACH_METERS)
    };
    let [entry_limit, exit_limit] =
        [entry, exit].map(|end| end.reach_m().min(end.length_m() * share).min(longest));
    // 两侧各担一半，横移的中点落在路口里，那里两条车道的条带才相接。一侧不够时由
    // 另一侧补足。
    let split = |length: f64| {
        let missing = (length - ahead).max(0.0);
        let back = (missing / 2.0).min(entry_limit);
        let on = (missing - back).min(exit_limit);
        [(missing - on).min(entry_limit), on]
    };
    if motorway {
        return (split(length), MOTORWAY_TAPER_METERS);
    }
    if *goal == RadiusGoal::turn() {
        return (split(taper), 0.0);
    }
    let reaches = |length: f64| {
        let [back, on] = split(length);
        let start = entry.anchor(entry.station_within(back));
        let finish = exit.anchor(exit.station_within(on));
        let limit = WEAVE_LIMIT_DEGREES.to_radians();
        single_curve(start, finish, goal, limit, source.direction, |_, _, _| true)
            .is_ok_and(|curve| goal.is_met(&curve.shape))
    };
    // 估算的长度可能偏长，取实测够用的最短长度，但不短于来回拐所需的长度。
    let (mut short, mut long) = (taper.max(ahead).min(length), length);
    if short < long && reaches(short) {
        long = short;
    } else if short < long && reaches(long) {
        while long - short > CURVE_LENGTH_PRECISION_METERS {
            let middle = (short + long) / 2.0;
            if reaches(middle) {
                long = middle;
            } else {
                short = middle;
            }
        }
    }
    (split(long), 0.0)
}

/// 一条曲线转过 `turn_rad` 并横移 `shift_m`、最小半径不小于 `radius_m` 时所需长度的估算值。长度为
/// $L$ 时，两端曲率为零的五次曲线最大曲率约为 $1.5θ/L + 5.77s/L^2$。
fn gentle_length(radius_m: f64, turn_rad: f64, shift_m: f64) -> f64 {
    let bend = 1.5 * turn_rad * radius_m / 2.0;
    bend + libm::sqrt(bend * bend + 5.77 * shift_m * radius_m)
}

/// 转弯的占用长度按路口一端的车道方向求得。接点越过车道折点后，接点处的车道方向变了，
/// 需要的长度可能更短。这时两端按同一比例缩短，取在实际接点上仍能达到目标的最短占用。
/// 原定的接点上也达不到时保持原值，由改选处理。
///
/// 越过的折点不止一个时，方向可能转回去，能达到目标的比例可以分成几段。两端的折点把
/// 比例分成若干区间，区间内两端接点各在一条弦上，比例越大越容易达到。由短到长检查各区间
/// 的上端，在第一个达到的区间内二分；各区间都达不到时才保持原值。
fn shortest_turn(
    source: &PlanningSource<'_>,
    ends: [&LaneEnd<'_>; 2],
    wanted: [f64; 2],
    goal: &RadiusGoal,
) -> [f64; 2] {
    let stations = |share: f64| {
        let [entry, exit] = [0, 1].map(|side| ends[side].station_within(wanted[side] * share));
        (entry, exit)
    };
    let (entry, exit) = stations(1.0);
    if entry.chord == ends[0].mouth().chord && exit.chord == ends[1].mouth().chord {
        return wanted;
    }
    let reaches = |share: f64| {
        let (entry, exit) = stations(share);
        let [start, finish] =
            [(ends[0], entry), (ends[1], exit)].map(|(end, station)| end.anchor(station));
        reaches_target(start, finish, goal, source.direction)
    };
    // 各区间的上端取在折点之前，接点还在靠路口的一条弦上。
    let mut tops: Vec<f64> = [0, 1]
        .into_iter()
        .flat_map(|side| {
            let metres = wanted[side];
            ends[side]
                .vertex_distances()
                .into_iter()
                .filter(move |&vertex| vertex < metres)
                .map(move |vertex| (vertex - SHORTENING_PRECISION_METERS) / metres)
        })
        .filter(|&share| share > 0.0)
        .collect();
    tops.push(1.0);
    tops.sort_by(f64::total_cmp);
    let longest = wanted[0].max(wanted[1]);
    let mut short = 0.0;
    for top in tops {
        if top <= short || !reaches(top) {
            short = short.max(top);
            continue;
        }
        let mut long = top;
        while (long - short) * longest > SHORTENING_PRECISION_METERS {
            let middle = (short + long) / 2.0;
            if reaches(middle) {
                long = middle;
            } else {
                short = middle;
            }
        }
        return wanted.map(|metres| metres * long);
    }
    wanted
}

/// 两端方向的夹角，0 到 180°。
fn turn_degrees(start: Anchor, finish: Anchor) -> f64 {
    let ([ux, _, uz], [vx, _, vz]) = (start.tangent, finish.tangent);
    libm::atan2((ux * vz - uz * vx).abs(), ux * vx + uz * vz).to_degrees()
}

/// 两端方向大致相同时，终点相对起点沿平均方向的横移和前进距离。
fn lateral_shift(start: Anchor, finish: Anchor) -> Option<(f64, f64)> {
    let unit = |[x, _, z]: Point| {
        let length = libm::hypot(x, z);
        (length > 0.0).then(|| [x / length, z / length])
    };
    let (u, v) = (unit(start.tangent)?, unit(finish.tangent)?);
    if u[0] * v[0] + u[1] * v[1] <= 0.0 {
        return None;
    }
    let [x, z] = unit([u[0] + v[0], 0.0, u[1] + v[1]])?;
    let gap = [
        finish.point[0] - start.point[0],
        finish.point[2] - start.point[2],
    ];
    Some(((gap[0] * z - gap[1] * x).abs(), gap[0] * x + gap[1] * z))
}

#[cfg(test)]
thread_local! {
    static PRECHECK_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_precheck() {
    PRECHECK_COUNT.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
fn note_precheck() {}

#[cfg(test)]
thread_local! {
    static WIDENED_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_widened() {
    WIDENED_COUNT.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
fn note_widened() {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{
        convert::junction::{RequestBindings, StubWeldGate, normalize_junctions},
        sumo::{SumoNetwork, parse_sumo_network_xml},
    };

    /// 路口 `J` 只有一条从 `W_0` 到 `E_0` 的机动。`extra` 是路口外的其他道路和它们的节点。
    fn one_maneuver(
        road_type: &str,
        [entry, internal, exit]: [&str; 3],
        contour: &str,
        extra: &str,
    ) -> SumoNetwork {
        parse_sumo_network_xml(&format!(
            r#"<net>
              <location netOffset="0,0" convBoundary="-7000,-6000,7000,6000"/>
              <edge id="W" from="w" to="J" type="{road_type}"><lane id="W_0" index="0" length="{}" speed="5" shape="{entry}"/></edge>
              <edge id="E" from="J" to="e" type="{road_type}"><lane id="E_0" index="0" length="{}" speed="5" shape="{exit}"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="10" speed="5" shape="{internal}"/></edge>
              {extra}
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0" shape="{contour}">
                <request index="0" response="0" foes="0" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
            </net>"#,
            shape_length(entry),
            shape_length(exit),
        ))
        .unwrap()
    }

    fn shape_length(shape: &str) -> f64 {
        let points: Vec<[f64; 2]> = shape
            .split(' ')
            .map(|point| {
                let (x, y) = point.split_once(',').unwrap();
                [x, y].map(|value| value.parse().unwrap())
            })
            .collect();
        points
            .windows(2)
            .map(|w| libm::hypot(w[1][0] - w[0][0], w[1][1] - w[0][1]))
            .sum()
    }

    /// 两条长 `reach` 的车道隔着 10 m 宽的路口相对，出口车道偏开 `shift`。
    fn offset_lanes(reach: f64, shift: f64, road_type: &str) -> SumoNetwork {
        let end = reach + 5.0;
        offset_exit(&format!("-{end},0 -5,0"), reach, shift, road_type)
    }

    fn offset_exit(entry: &str, reach: f64, shift: f64, road_type: &str) -> SumoNetwork {
        let end = reach + 5.0;
        one_maneuver(
            road_type,
            [
                entry,
                &format!("-5,0 5,{shift}"),
                &format!("5,{shift} {end},{shift}"),
            ],
            "-6,-6 6,-6 6,9 -6,9",
            "",
        )
    }

    /// 为 `J` 的全部机动建立规划器。`stop_lines` 时各入口车道的接点留在停止线上。
    fn with_planner<T>(
        network: &SumoNetwork,
        stop_lines: bool,
        read: impl FnOnce(&Planner<'_, '_>) -> T,
    ) -> T {
        let keep = |input: &mut JunctionInput<'_>| {
            if stop_lines {
                let entries: Vec<_> = input
                    .maneuvers
                    .iter()
                    .map(|maneuver| maneuver.path.entry_edge_id.clone())
                    .collect();
                for entry in entries {
                    input.keep_source_departure(&entry);
                }
            }
        };
        with_input(network, keep, read)
    }

    /// 为 `J` 的全部机动建立规划器，`adjust` 先调整规划的输入。
    fn with_input<T>(
        network: &SumoNetwork,
        adjust: impl FnOnce(&mut JunctionInput<'_>),
        read: impl FnOnce(&Planner<'_, '_>) -> T,
    ) -> T {
        let topology = normalize_junctions(network, &StubWeldGate::Unrestricted).unwrap();
        let requests = RequestBindings::new(network, &topology);
        let junction = network.junction("J").unwrap();
        let mut input = JunctionInput::from_source(network, &topology, &requests, junction)
            .unwrap()
            .unwrap();
        adjust(&mut input);
        let sites = BTreeMap::new();
        let source =
            PlanningSource::new(network, GeometryDirectionProfile::Compact5Deg, &sites).unwrap();
        let paths: Vec<_> = input
            .maneuvers
            .iter()
            .map(|maneuver| maneuver.path.id.as_str())
            .collect();
        read(&Planner::new(&input, &source, &paths).unwrap())
    }

    type Outcome = std::result::Result<(JunctionReplacement, ConnectionShape), RejectionCode>;

    /// 规划 `J` 的唯一一条机动，同时给出它在进出车道上需要占用的长度。
    fn plan(network: &SumoNetwork) -> ([f64; 2], Outcome) {
        plan_with(network, false)
    }

    fn plan_with(network: &SumoNetwork, stop_lines: bool) -> ([f64; 2], Outcome) {
        with_planner(network, stop_lines, |planner| {
            let mut plan = planner.plan();
            let outcome = match plan.missing.pop() {
                Some((_, reason)) => Err(reason.code()),
                None => Ok((plan.replacements.remove(0), plan.shapes[0].curve)),
            };
            (planner.maneuvers[0].wanted, outcome)
        })
    }

    /// 一个 90° 转弯，入口向东，出口向北，转角在原点。
    fn right_angle(shapes: [&str; 3], contour: &str) -> SumoNetwork {
        one_maneuver("highway.secondary", shapes, contour, "")
    }

    /// 入口向东，在原点偏转 `degrees` 后驶出，两端车道各离原点 5 m、长 100 m。各车道限速 `speed`。
    fn bent_road(degrees: f64, speed: &str) -> SumoNetwork {
        bent_road_within(BENT_CONTOUR, 100.0, degrees, speed)
    }

    const BENT_CONTOUR: &str = "-6,-6 6,-6 6,6 -6,6";

    fn bent_road_within(contour: &str, arm: f64, degrees: f64, speed: &str) -> SumoNetwork {
        let (cos, sin) = (
            libm::cos(degrees.to_radians()),
            libm::sin(degrees.to_radians()),
        );
        let at = |metres: f64| format!("{},{}", metres * cos, metres * sin);
        let shapes: [&str; 3] = [
            &format!("{},0 -5,0", -5.0 - arm),
            &format!("-5,0 0,0 {}", at(5.0)),
            &format!("{} {}", at(5.0), at(5.0 + arm)),
        ];
        let mut network = right_angle(shapes, contour);
        for lane in &mut network.lanes {
            lane.speed = speed.parse().unwrap();
        }
        network
    }

    #[test]
    fn a_straight_bends_gently_enough_for_the_road_speed() {
        // 限速 50 km/h 时直行要约 35 m 的半径。偏转 5° 的按横移处理，偏转 29° 的一次转过去；偏转
        // 31° 起是转弯，仍以 6 m 为目标。进出车道只占用取得这个半径所需的长度。
        for (degrees, target, within) in [(5.0, 35.08, 2.0), (29.0, 35.08, 6.0), (31.0, 6.0, 0.0)] {
            let (occupied, shape) = with_planner(&bent_road(degrees, "13.89"), false, |planner| {
                let plan = planner.plan();
                let ends = planner.maneuvers[0].ends(&planner.ends).map(Option::unwrap);
                let row = &plan.replacements[0];
                let occupied = [ends[0].occupied_m(row.entry), ends[1].occupied_m(row.exit)];
                (occupied, plan.shapes[0])
            });
            assert!(
                (shape.target_radius_m - target).abs() < 0.01,
                "{degrees} {shape:?}"
            );
            assert!(
                shape.curve.min_radius_m >= target - 0.01,
                "{degrees} {shape:?}"
            );
            assert!(
                occupied.iter().all(|&metres| metres <= within),
                "{degrees} {occupied:?}"
            );
        }
    }

    #[test]
    fn the_slowest_lane_sets_the_radius_of_a_straight() {
        for (lane, expected) in [("W_0", 18.18), ("E_0", 18.18), (":J_0_0", 18.18)] {
            let mut network = bent_road(20.0, "13.89");
            let slow = network.lanes.iter_mut().find(|row| row.id == lane).unwrap();
            slow.speed = "10".parse().unwrap();
            let metres = with_planner(&network, false, |planner| {
                planner.maneuvers[0].target.metres()
            });
            assert!((metres - expected).abs() < 0.01, "{lane}: {metres}");
        }
    }

    #[test]
    fn a_straight_planned_with_the_turn_target_keeps_to_the_junction() {
        // 整个路口按转弯的目标规划时，直行不多占车道，半径较小；报告仍按道路限速的目标比较。
        let network = bent_road(29.0, "13.89");
        let read = |planner: &Planner<'_, '_>| {
            let plan = planner.plan();
            (planner.maneuvers[0].wanted, plan.shapes[0])
        };
        let (wanted, tight) = with_input(&network, |input| input.use_turn_targets(), read);
        assert_eq!(wanted, [0.0; 2]);
        assert!((6.0..12.0).contains(&tight.curve.min_radius_m), "{tight:?}");
        let (wanted, gentle) = with_planner(&network, false, read);
        assert!(wanted[0] > 0.0, "{wanted:?}");
        assert!(gentle.curve.min_radius_m >= 35.0, "{gentle:?}");
        assert_eq!(tight.target_radius_m, gentle.target_radius_m);
    }

    #[test]
    fn a_longer_taper_does_not_make_up_for_a_smaller_radius() {
        with_planner(&bent_road(5.0, "13.89"), false, |planner| {
            let plan = planner.plan();
            let with = |radius_m, taper_m| {
                let mut plan = plan.clone();
                plan.shapes[0].curve.min_radius_m = radius_m;
                plan.shapes[0].taper_m = Some(taper_m);
                plan
            };
            let current = with(5.5, 30.0);
            // 一项更近不能抵消另一项更远。
            assert!(with(5.0, 40.0).falls_behind(&current));
            assert!(with(5.6, 20.0).falls_behind(&current));
            assert!(!with(5.6, 40.0).falls_behind(&current));
            // 超过目标的部分不计。
            assert!(!with(6.0, 80.0).falls_behind(&with(9.0, 90.0)));
            // 来回拐放宽了的不如没有放宽的，缺连接的又不如放宽了的，都不论离目标多远。
            let mut relaxed = with(9.0, 90.0);
            relaxed.shapes[0].curve.weave_rad = 15.0_f64.to_radians();
            assert!(relaxed.falls_behind(&with(1.0, 1.0)));
            assert!(!with(1.0, 1.0).falls_behind(&relaxed));
            let mut missing = current.clone();
            missing.replacements.clear();
            missing.shapes.clear();
            let reason = MissingConnection::Candidates(CandidateCounts::default());
            missing.missing.push((planner.maneuvers[0].path_id, reason));
            assert!(missing.falls_behind(&relaxed) && !relaxed.falls_behind(&missing));
        });
    }

    fn published_length(connection: &JunctionReplacement) -> f64 {
        length_m(&published(&connection.points))
    }

    #[test]
    fn a_lateral_shift_takes_a_taper_shared_by_both_lanes() {
        // 渐变段的长度是横移的 24 倍，高速公路出入口取 80 m 和 2 m 余量。路口内已有 10 m。
        for (road_type, shift, expected) in [
            ("highway.secondary", 2.0, 19.0),
            ("highway.motorway_link", 2.0, 36.0),
            ("highway.motorway", 3.0, 36.0),
            // 错开恰好半条车道的不是出入口，略超过时就是。
            ("highway.motorway", 1.6, 14.2),
            ("highway.motorway", 1.61, 36.0),
            ("highway.motorway", 1.0, 7.0),
            ("highway.secondary", 0.2, 0.0),
        ] {
            let (wanted, outcome) = plan(&offset_lanes(100.0, shift, road_type));
            for metres in wanted {
                assert!(
                    (metres - expected).abs() < 1e-6,
                    "{road_type} {shift} {wanted:?}"
                );
            }
            let (_, shape) = outcome.unwrap();
            assert!(
                shape.weave_rad.to_degrees() <= WEAVE_LIMIT_DEGREES,
                "{road_type} {shift} {shape:?}"
            );
        }
    }

    #[test]
    fn half_a_lane_is_judged_the_same_wherever_the_junction_is() {
        // 同一对高速公路车道放在原点和坐标 4096 m 附近。恰好错开半条车道时，两处换算出的
        // 横移相差约 4e-13 m，都不算超过；略超过时两处都按出入口处理。
        let lanes = |[x, y]: [f64; 2], shift: f64| {
            let at = |dx: f64, dy: f64| format!("{},{}", x + dx, y + dy);
            one_maneuver(
                "highway.motorway",
                [
                    &format!("{} {}", at(-100.0, 0.0), at(0.0, 0.0)),
                    &format!("{} {}", at(0.0, 0.0), at(10.0, shift)),
                    &format!("{} {}", at(10.0, shift), at(110.0, shift)),
                ],
                &[at(-1.0, -6.0), at(11.0, -6.0), at(11.0, 9.0), at(-1.0, 9.0)].join(" "),
                "",
            )
        };
        for (shift, expected) in [(1.6, 14.2), (1.61, 36.0)] {
            for origin in [[0.0, 0.0], [4132.0, 4096.0]] {
                let (wanted, outcome) = plan(&lanes(origin, shift));
                for metres in wanted {
                    assert!(
                        (metres - expected).abs() < 1e-6,
                        "{shift} {origin:?} {wanted:?}"
                    );
                }
                outcome.unwrap();
            }
        }
    }

    #[test]
    fn a_lane_beside_the_approach_strip_is_checked() {
        // 入口车道在接点附近侧弯，连接沿它的条带伸到中心线的范围之外。车道 N 离这个范围
        // 2.51 m，离首选的连接却只有约 2.45 m；按完整的可用路面筛选才会核对到它。
        let network = one_maneuver(
            "highway.motorway",
            [
                "-105,0.8 -40,1.6 -15,0 -5,0",
                "-5,0 5,-1.65",
                "5,-1.65 105,-1.65",
            ],
            "-6,-5 6,-5 6,1.6 -6,1.6",
            r#"<edge id="N" from="a" to="b"><lane id="N_0" index="0" length="22" speed="5" shape="-37,4.11 -15,4.11"/></edge>
              <junction id="a" type="dead_end" intLanes=""/>
              <junction id="b" type="dead_end" intLanes=""/>"#,
        );
        let (connection, _) = plan(&network).1.unwrap();
        assert!(published_length(&connection) >= MOTORWAY_TAPER_METERS);
        let lane = canonical_points(&network, network.lane("N_0").unwrap()).unwrap();
        assert!(!may_touch(
            &published(&connection.points),
            &published(&lane)
        ));
    }

    /// [`a_lane_beside_the_approach_strip_is_checked`] 的路口，另加 `lanes` 中的车道：`N` 离首选的
    /// 连接约 2.45 m，`F` 在出口车道旁，离各条候选都超过 2.5 m。
    fn beside_the_strip(lanes: &[&str]) -> SumoNetwork {
        let extra: String = lanes
            .iter()
            .map(|&id| {
                let shape = match id {
                    "N" => "-37,4.11 -15,4.11",
                    "F" => "60,-5.5 80,-5.5",
                    _ => unreachable!(),
                };
                format!(
                    r#"<edge id="{id}" from="{id}a" to="{id}b"><lane id="{id}_0" index="0" length="22" speed="5" shape="{shape}"/></edge>
                      <junction id="{id}a" type="dead_end" intLanes=""/>
                      <junction id="{id}b" type="dead_end" intLanes=""/>"#
                )
            })
            .collect();
        one_maneuver(
            "highway.motorway",
            [
                "-105,0.8 -40,1.6 -15,0 -5,0",
                "-5,0 5,-1.65",
                "5,-1.65 105,-1.65",
            ],
            "-6,-5 6,-5 6,1.6 -6,1.6",
            &extra,
        )
    }

    fn outcome_of(plan: &JunctionPlan<'_>) -> String {
        format!("{:?}", (&plan.replacements, &plan.shapes, &plan.missing))
    }

    #[test]
    fn a_surveyed_plan_is_reused_while_the_lanes_that_rejected_candidates_remain() {
        // 核查时 N 和 F 都在，首选的连接因离 N 太近落选，F 没有让候选落选。转换裁去 F 时，
        // 每次核对附近车道的结果都不变，取用核查的结果，与重新规划相同。裁去 N 时首选的
        // 连接不再落选，须重新规划。
        let (surveyed, expected) = with_planner(&beside_the_strip(&["N", "F"]), false, |planner| {
            let nearby: Vec<_> = planner.nearby.iter().map(|lane| lane.id.as_str()).collect();
            assert_eq!(nearby, ["W_0", "E_0", "N_0", "F_0"]);
            let (surveyed, plan) = SurveyedPlan::record(planner);
            assert_eq!(
                planner.blocking.borrow().iter().collect::<Vec<_>>(),
                [&"N_0"]
            );
            (surveyed, outcome_of(&plan))
        });
        let reused = |lanes: &[&str]| {
            with_planner(&beside_the_strip(lanes), false, |planner| {
                let reused = surveyed.plan_for(planner).map(|plan| outcome_of(&plan));
                (reused, outcome_of(&planner.plan()))
            })
        };
        assert_eq!(reused(&["N"]), (Some(expected.clone()), expected.clone()));
        let (none, replanned) = reused(&[]);
        assert_eq!(none, None);
        assert_ne!(replanned, expected);
    }

    #[test]
    fn a_survey_keeps_the_plan_it_made_with_turn_targets() {
        // 路口轮廓只到入口一侧，直行取不到连接。核查为比较而按转弯的目标另规划一次，转换改按
        // 转弯的目标规划时取用它。取得连接并达到 6 m 的路口不另规划，也就没有可取用的。
        for (contour, kept) in [("-6,-6 -4,-6 -4,6 -6,6", true), (BENT_CONTOUR, false)] {
            let network = bent_road_within(contour, 5.0, 29.0, "13.89");
            let surveyed = with_planner(&network, false, |planner| SurveyedPlan::record(planner).0);
            let turn_targets = |input: &mut JunctionInput<'_>| input.use_turn_targets();
            with_input(&network, turn_targets, |planner| {
                let reused = surveyed.plan_for(planner).map(|plan| outcome_of(&plan));
                assert_eq!(reused, kept.then(|| outcome_of(&planner.plan())));
            });
        }
    }

    #[test]
    fn a_surveyed_plan_is_not_reused_for_other_stations() {
        // 入口车道上保留来源的换道窗口后，接点的范围变了，不取用核查的结果。
        let network = beside_the_strip(&["N"]);
        let surveyed = with_planner(&network, false, |planner| SurveyedPlan::record(planner).0);
        let window = BTreeMap::from([("sumo:W_0", [10.0, 95.0])]);
        let keep = |input: &mut JunctionInput<'_>| input.keep_source_windows(&window);
        assert!(!with_input(&network, keep, |planner| surveyed
            .plan_for(planner)
            .is_some()));
        let same = with_planner(&network, false, |planner| {
            surveyed.plan_for(planner).is_some()
        });
        assert!(same);
    }

    #[test]
    fn a_motorway_taper_keeps_80_m_when_its_stations_move() {
        // 入口车道在接点附近侧弯，两侧各 35 m 的接点越出路面；或有一个共线折点，接点须避开它。
        for entry in [
            "-105,0 -42,0 -32,3.5 -25,0 -5,0",
            "-105,0 -40,0 -5,0",
            "-105,0 -5,0",
        ] {
            let network = offset_exit(entry, 100.0, 2.0, "highway.motorway_link");
            let (connection, _) = plan(&network).1.unwrap();
            let length = published_length(&connection);
            assert!(length >= MOTORWAY_TAPER_METERS, "{entry}: {length}");
        }
    }

    #[test]
    fn a_motorway_taper_uses_the_length_it_has() {
        // 两条车道各长 35 m，连同路口内的 10 m 取不到 80 m。
        let (connection, shape) = plan(&offset_lanes(35.0, 2.0, "highway.motorway_link"))
            .1
            .unwrap();
        let length = published_length(&connection);
        assert!((60.0..70.0).contains(&length), "{length}");
        assert!(shape.weave_rad.to_degrees() <= WEAVE_LIMIT_DEGREES);
    }

    #[test]
    fn lanes_that_meet_at_an_angle_turn_instead_of_tapering() {
        // 出口车道偏开 2.5 m，方向与入口车道相差 0.16 rad 时按横移处理，高速公路上要 80 m；
        // 相差 0.18 rad 时按转弯处理，一次转过去，不适用渐变段的长度。这时两端各占 0.5 m
        // 只能用直接连接两端的曲线，合计少占 3.3 m，却有 9.7° 的来回拐，不采用。
        let lanes = |turn: f64| {
            let (x, y) = (5.0 + 100.0 * libm::cos(turn), 2.5 + 100.0 * libm::sin(turn));
            one_maneuver(
                "highway.motorway_link",
                ["-105,0 -5,0", "-5,0 5,2.5", &format!("5,2.5 {x},{y}")],
                "-6,-6 6,-6 6,9 -6,9",
                "",
            )
        };
        let read = |turn: f64| {
            with_planner(&lanes(turn), false, |planner| {
                let maneuver = &planner.maneuvers[0];
                let plan = planner.plan();
                let shape = plan.missing.is_empty().then(|| plan.shapes[0]);
                (maneuver.turns, maneuver.taper_m, shape)
            })
        };
        let (turns, taper_m, _) = read(0.16);
        assert_eq!((turns, taper_m), (false, MOTORWAY_TAPER_METERS));
        let (turns, taper_m, shape) = read(0.18);
        assert_eq!((turns, taper_m), (true, 0.0));
        let shape = shape.expect("one turn connects the lanes");
        assert_eq!((shape.taper_m, shape.curve.weave_rad), (None, 0.0));
        assert_shortest_among_candidates(&lanes(0.18), false);
    }

    #[test]
    fn the_weave_is_measured_on_the_planned_centerline() {
        // 同一条高速公路渐变段，放在原点和坐标 4096 m 附近。来回拐在规划的中心线上计算，
        // 与坐标大小无关。发布的点列只是把它逐点舍入，每点移动不到 1 mm；在约 0.15 m 一段
        // 的点列上，这样的舍入会让逐段转角累加出数十度，所以不在发布的点列上复算。
        let lanes = |x: f64, y: f64| {
            let at = |dx: f64, dy: f64| format!("{},{}", x + dx, y + dy);
            one_maneuver(
                "highway.motorway",
                [
                    &format!("{} {}", at(-100.0, 0.0), at(0.0, 0.0)),
                    &format!("{} {}", at(0.0, 0.0), at(10.0, 3.3)),
                    &format!("{} {}", at(10.0, 3.3), at(110.0, 3.3)),
                ],
                &[at(-1.0, -6.0), at(11.0, -6.0), at(11.0, 9.0), at(-1.0, 9.0)].join(" "),
                "",
            )
        };
        let east = [1.0, 0.0, 0.0];
        let (near, _) = plan(&lanes(0.0, 0.0)).1.unwrap();
        let (far, shape) = plan(&lanes(4132.0, 4096.0)).1.unwrap();
        assert!(
            shape.weave_rad.to_degrees() <= WEAVE_LIMIT_DEGREES,
            "{shape:?}"
        );
        assert_eq!(shape, ConnectionShape::measure(&far.points, [east; 2]));
        let weave = |connection: &JunctionReplacement| {
            ConnectionShape::measure(&connection.points, [east; 2])
                .weave_rad
                .to_degrees()
        };
        assert!((weave(&near) - weave(&far)).abs() < 0.01);
        for (planned, published) in far.points.iter().zip(published(&far.points)) {
            for axis in 0..3 {
                assert!((planned[axis] - published[axis]).abs() < 0.001);
            }
        }
    }

    #[test]
    fn a_shift_too_short_for_the_weave_limit_is_relaxed() {
        // 进出车道都只有 6 m。横移 3 m 时来回拐做不到 10°，放宽后取得半径不小于 6 m 的连接；横移
        // 5 m 时放宽后仍没有补上，拒绝的原因取自按 10° 上限的规划。
        let network = offset_lanes(6.0, 3.0, "highway.secondary");
        let (_, outcome) = plan(&network);
        let (_, shape) = outcome.unwrap();
        let weave = shape.weave_rad.to_degrees();
        assert!(weave > WEAVE_LIMIT_DEGREES && shape.within_weave_limit(true));
        // 核查留下的结果照样取用。
        with_planner(&network, false, |planner| {
            let (surveyed, plan) = SurveyedPlan::record(planner);
            let reused = surveyed.plan_for(planner).map(|plan| outcome_of(&plan));
            assert_eq!(reused, Some(outcome_of(&plan)));
        });
        let (_, outcome) = plan(&offset_lanes(6.0, 5.0, "highway.secondary"));
        assert_eq!(outcome.err(), Some(RejectionCode::ConnectionWeave));
    }

    /// 入口两条车道并排，相距 2.8 m：靠右的 `W_0` 横移 2 m 驶入只有 12 m 长的 `E_0`，靠左的 `W_1`
    /// 左转驶入 `N_0`。
    fn a_shift_beside_a_left_turn() -> SumoNetwork {
        parse_sumo_network_xml(
            r#"<net>
              <location netOffset="0,0" convBoundary="-7000,-6000,7000,6000"/>
              <edge id="W" from="w" to="J" type="highway.secondary">
                <lane id="W_0" index="0" length="20" speed="5" shape="-25,0 -5,0"/>
                <lane id="W_1" index="1" length="20" speed="5" shape="-25,2.8 -5,2.8"/>
              </edge>
              <edge id="E" from="J" to="e" type="highway.secondary"><lane id="E_0" index="0" length="12" speed="5" shape="5,2 17,2"/></edge>
              <edge id="N" from="J" to="n" type="highway.secondary"><lane id="N_0" index="0" length="12" speed="5" shape="4,13 4,25"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="10.20" speed="5" shape="-5,0 5,2"/></edge>
              <edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" length="15" speed="5" shape="-5,2.8 1,5 4,13"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="n" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0 :J_1_0" shape="-6,-3 6,-3 6,14 -6,14">
                <request index="0" response="00" foes="00" cont="0"/>
                <request index="1" response="00" foes="00" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from="W" to="N" fromLane="1" toLane="0" via=":J_1_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
              <connection from=":J_1" to="N" fromLane="0" toLane="0"/>
            </net>"#,
        )
        .unwrap()
    }

    #[test]
    fn a_lane_beside_a_missing_connection_moves_back_with_it() {
        // 横移要从入口车道上较远处开始，途中离 `W_1` 不到 2.5 m。左转本来不必多占 `W_1`，横移
        // 因此取不到连接；补连接时 `W_1` 的接点一起后移，两条都取得连接，不必放宽来回拐。
        with_planner(&a_shift_beside_a_left_turn(), false, |planner| {
            let before = planner.select();
            let missing: Vec<_> = before.plan.missing.iter().map(|(id, _)| *id).collect();
            assert_eq!(missing, ["sumo:J:W_0-to-E_0::J_0_0"]);
            let end = planner.ends[&("W_1", Side::Entry)].as_ref().unwrap();
            let from = before.stations[&("W_1", Side::Entry)];
            let plan = planner.complete(before);
            assert!(plan.missing.is_empty(), "{:?}", plan.missing);
            let (shift, turn) = (&plan.replacements[0], &plan.replacements[1]);
            assert!(end.occupied_m(turn.entry) > end.occupied_m(from));
            let touches = |station| {
                let kept = published(&end.kept_points(station));
                may_touch(&published(&shift.points), &kept)
            };
            assert!(touches(from) && !touches(turn.entry));
            for shape in &plan.shapes {
                assert!(shape.curve.within_weave_limit(false), "{shape:?}");
                assert!(shape.curve.min_radius_m >= TARGET_RADIUS_METERS);
            }
        });
    }

    #[test]
    fn the_turn_off_the_entry_lane_counts_toward_the_weave() {
        // 初选的接点上，首弦到末弦的来回拐不足 10°，计入两端车道方向后超过。
        let (_, outcome) = plan(&offset_lanes(12.5, 1.58, "highway.secondary"));
        let (connection, shape) = outcome.unwrap();
        let east = [1.0, 0.0, 0.0];
        assert!(shape.weave_rad.to_degrees() <= WEAVE_LIMIT_DEGREES);
        assert_eq!(
            shape,
            ConnectionShape::measure(&connection.points, [east; 2])
        );
    }

    #[test]
    fn a_turn_looks_for_stations_that_reach_the_target_radius() {
        // 两端各需占用 0.29 m 和 0.09 m，都不足一个步长。留在车道端点只有 5.7 m。
        let network = one_maneuver(
            "highway.secondary",
            ["-106,0 -6,0", "-6,0 -2,0.5 0,2.5 0,6.2", "0,6.2 0,106.2"],
            "-7,-2 2,-2 2,7 -7,7",
            "",
        );
        let (wanted, outcome) = plan(&network);
        assert!(
            wanted.iter().all(|&metres| metres > 0.0 && metres < 0.5),
            "{wanted:?}"
        );
        let (_, shape) = outcome.unwrap();
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
    }

    #[test]
    fn a_turn_takes_no_more_of_the_lanes_than_the_target_needs() {
        // 120° 的左转，两端车道端点离转角各 11.22 m。按各种转角都成立的比例估算要 11.74 m，
        // 两端各占 0.52 m；这个转角的弯道在 11.22 m 上实测已有 6.04 m，不必占用原车道。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-36.22,0 -11.22,0",
                "-11.22,0 -6,2 -5.61,9.717",
                "-5.61,9.717 -18.11,31.368",
            ],
            "-14,-4 4,-4 4,15 -14,15",
            "",
        );
        let (wanted, outcome) = plan(&network);
        assert_eq!(wanted, [0.0; 2]);
        let (connection, shape) = outcome.unwrap();
        assert_eq!(
            (connection.entry.fraction, connection.exit.fraction),
            (1.0, 0.0)
        );
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");

        // 端点离转角只有 3 m 的直角弯要占用原车道。占用的长度刚好让实测半径达到 6 m。
        let network = right_angle(
            ["-103,0 -3,0", "-3,0 -1,0.5 0,2 0,3", "0,3 0,103"],
            "-4,-2 2,-2 2,4 -4,4",
        );
        let (wanted, outcome) = plan(&network);
        let estimate = TARGET_RADIUS_METERS / 0.885 - 3.0;
        assert!(
            wanted
                .iter()
                .all(|&metres| metres > 0.0 && metres < estimate),
            "{wanted:?}"
        );
        let (_, shape) = outcome.unwrap();
        assert!(
            (TARGET_RADIUS_METERS..TARGET_RADIUS_METERS + 0.01).contains(&shape.min_radius_m),
            "{shape:?}"
        );
    }

    /// 规划 `J` 的唯一一条机动，给出连接、形状和进出车道上的占用长度。
    fn plan_occupying(
        network: &SumoNetwork,
        stop_lines: bool,
    ) -> (JunctionReplacement, ConnectionShape, [f64; 2], [Point; 2]) {
        with_planner(network, stop_lines, |planner| {
            let mut plan = planner.plan();
            assert!(plan.missing.is_empty());
            let connection = plan.replacements.remove(0);
            let [Some(entry), Some(exit)] = planner.maneuvers[0].ends(&planner.ends) else {
                panic!("both lane ends are usable");
            };
            let occupied = [
                entry.occupied_m(connection.entry),
                exit.occupied_m(connection.exit),
            ];
            let ends = [
                entry.anchor(connection.entry).tangent,
                exit.anchor(connection.exit).tangent,
            ];
            (connection, plan.shapes[0].curve, occupied, ends)
        })
    }

    #[test]
    fn a_long_lead_does_not_hide_a_sharp_bend() {
        // 两端都留在车道端点时，0.8 m 的弯道转过 14°，后接 7.85 m 的直行段。按整条直行段
        // 取窗口量得 19.26 m，不会再改选；直行段按 0.15 m 写出各点时只有 4.16 m。
        let network = one_maneuver(
            "highway.secondary",
            ["-100.4,0 -0.4,0", "-0.4,0 0,0 8,2", "8,2 108,27"],
            "-2,-3 10,-3 10,5 -2,5",
            "",
        );
        let (connection, shape, occupied, ends) = plan_occupying(&network, false);
        let mut pieces = vec![connection.points[0]];
        for pair in connection.points.windows(2) {
            let count = (length_m(pair) / 0.15).ceil();
            pieces.extend((1..=count as usize).map(|index| {
                let share = index as f64 / count;
                std::array::from_fn(|axis| pair[0][axis] + share * (pair[1][axis] - pair[0][axis]))
            }));
        }
        let fine = ConnectionShape::measure(&pieces, ends);
        assert!(
            (shape.min_radius_m - fine.min_radius_m).abs() < 1e-6,
            "{shape:?} {fine:?}"
        );
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
        assert!(occupied.iter().any(|&metres| metres > 0.0), "{occupied:?}");
    }

    #[test]
    fn a_turn_past_a_lane_vertex_takes_only_what_the_lane_there_needs() {
        // 进出车道离路口 1 m 处各有一个折点，越过折点后转角小了 9°。按路口一端的车道方向求得
        // 两端各占 3.59 m，半径 6.80 m；按接点处的车道方向，各占约 2.87 m 就达到 6 m。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-28.7,-2 -3.7,0 -2.7,0",
                "-2.7,0 -1,0.5 0,2 0,2.7",
                "0,2.7 0,3.7 2,28.7",
            ],
            "-4,-2 2,-2 2,4 -4,4",
            "",
        );
        let (_, shape, occupied, _) = plan_occupying(&network, false);
        assert!(
            occupied.iter().all(|metres| (2.8..2.9).contains(metres)),
            "{occupied:?}"
        );
        assert!(
            (TARGET_RADIUS_METERS..TARGET_RADIUS_METERS + 0.01).contains(&shape.min_radius_m),
            "{shape:?}"
        );
    }

    #[test]
    fn a_turn_past_two_lane_vertices_finds_the_shorter_reach() {
        // 两端离路口 1 m 和约 3.14 m 处各有一个折点。中间一段的方向偏向转弯，越过第二个折点
        // 又转回原方向。按同一比例缩短时，接点在中间一段上和越过第二个折点后都能达到 6 m，
        // 前者每端约占 2.64 m，后者约占 3.92 m。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-30.10,-0.40 -5.10,-0.40 -3.00,0 -2,0",
                "-2,0 -1,0.3 -0.3,1 0,2",
                "0,2 0,3.00 0.40,5.10 0.40,30.10",
            ],
            "-7,-3 3,-3 3,8 -7,8",
            "",
        );
        let (_, shape, occupied, _) = plan_occupying(&network, false);
        assert!(occupied.iter().all(|&metres| metres < 2.7), "{occupied:?}");
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
    }

    #[test]
    fn a_turn_that_falls_short_at_full_length_still_finds_a_shorter_reach() {
        // 与上例同样的两个折点，两端远处的方向改变后，全长每端 4.29 m 只有 5.90 m。中间一段
        // 上每端约 2.61 m 就达到 6 m，不能因全长达不到就交给改选。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-30.10,1.10 -5.10,-0.40 -3.00,0 -2,0",
                "-2,0 -1,0.3 -0.3,1 0,2",
                "0,2 0,3.00 0.40,5.10 -1.10,30.10",
            ],
            "-8,-3 3,-3 3,9 -8,9",
            "",
        );
        let (_, shape, occupied, _) = plan_occupying(&network, false);
        assert!(occupied.iter().all(|&metres| metres < 2.7), "{occupied:?}");
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
    }

    #[test]
    fn a_station_pair_keeps_the_turn_of_any_step_that_reaches_the_target() {
        // 约 10° 的转弯，入口留在停止线上。两端都不占用时，名义 4 至 4.5 m 一级实测 5.84 m，
        // 名义 3.5 至 4 m 一级的弯道短，测量窗口含有直行段，实测 6.40 m。这组接点接着试其后
        // 各级，整个路口重算时得到同一条，不必占用出口。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-45.4,0 -20.4,0",
                "-20.4,0 -13.2,1.2",
                "-13.2,1.2 88.8,19.2",
            ],
            "-24,-4 -9,-4 -9,6 -24,6",
            "",
        );
        let (_, shape, occupied, _) = plan_occupying(&network, true);
        assert_eq!(occupied, [0.0; 2]);
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
    }

    /// 只有一条机动的路口，规划结果达到目标，并且在两端各档位、初配接点和最终接点组成的
    /// 候选中占用最短：没有哪组候选上的转弯同样达到目标、来回拐不更大，而两端都不更长、
    /// 合计更短。
    fn assert_shortest_among_candidates(network: &SumoNetwork, stop_lines: bool) {
        with_planner(network, stop_lines, |planner| {
            let plan = planner.plan();
            assert!(plan.missing.is_empty());
            let maneuver = &planner.maneuvers[0];
            let [Some(entry), Some(exit)] = maneuver.ends(&planner.ends) else {
                panic!("both lane ends are usable");
            };
            let occupied = |(from, to): Pair| entry.occupied_m(from) + exit.occupied_m(to);
            let (chosen, shape) = (&plan.replacements[0], plan.shapes[0].curve);
            assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
            let chosen_m = occupied((chosen.entry, chosen.exit));
            let chosen_ends = [entry.occupied_m(chosen.entry), exit.occupied_m(chosen.exit)];
            let mut chosen_at = Stations::new();
            chosen_at.extend(maneuver.keys().into_iter().zip([chosen.entry, chosen.exit]));
            let previous = [&planner.assigned, &chosen_at];
            let mut search = planner
                .search(maneuver, &Stations::new(), &previous, Preference::Target)
                .expect("candidate stations");
            for position in 0..search.pairs.len() {
                let pair = search.pairs[position];
                let Some(turn) = search.best_turn(pair) else {
                    continue;
                };
                let beats = maneuver.shortfall(&turn) == 0.0
                    && turn.shape.weave_millidegrees() <= shape.weave_millidegrees()
                    && entry.occupied_m(pair.0) <= chosen_ends[0]
                    && exit.occupied_m(pair.1) <= chosen_ends[1]
                    && occupied(pair) < chosen_m - 1e-3;
                assert!(
                    !beats,
                    "{} m beats {chosen_m} m: {:?}",
                    occupied(pair),
                    turn.shape
                );
            }
        });
    }

    #[test]
    fn a_reselection_takes_the_shortest_station_pair_that_reaches_the_target() {
        // 入口留在停止线上，两端都不占用时实测 5.999 m。出口各档位都能达到 6 m，改选按
        // 占用从短到长复核，取出口 0.5 m，不取先构造出来的 80 m。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-45.44,0 -20.44,0",
                "-20.44,0 -13.16,1.28",
                "-13.16,1.28 55.24,14.08 89.44,20.49",
            ],
            "-24,-4 -9,-4 -9,6 -24,6",
            "",
        );
        let (_, shape, occupied, _) = plan_occupying(&network, true);
        assert_eq!(occupied, [0.0, 0.5]);
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
        assert_shortest_among_candidates(&network, true);
    }

    #[test]
    fn a_reached_turn_still_moves_to_a_shorter_station() {
        // 出口同一条弦上，占用 3 m 达到 6 m，3.34 m 又达不到，3.59 m 起再次达到。按比例
        // 二分定下 3.59 m，已经达到目标，改选仍取占用更短的 3 m 档。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-31.14,0 -6.14,0",
                "-6.14,0 -2,0.1 -0.5,0.5 0,2",
                "0,2 0,4.4 5.4,29.4",
            ],
            "-9,-3 7,-3 7,12 -9,12",
            "",
        );
        let (_, shape, occupied, _) = plan_occupying(&network, true);
        assert!(occupied[0] == 0.0 && occupied[1] <= 3.0, "{occupied:?}");
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
        assert_shortest_among_candidates(&network, true);
    }

    #[test]
    fn a_shorter_station_may_return_to_the_assigned_one() {
        // 初配入口 0.99 m 不在档位上，改选换成 1.5 m 后，缩短时仍可换回它，出口也随之缩短。
        let network = one_maneuver(
            "highway.secondary",
            ["-35,0 -5.3,0", "-5.3,0 0,2", "0,2 0,6.07 0.3,6.13 0.3,30"],
            "-8,-3 3,-3 3,8 -8,8",
            "",
        );
        let (_, _, occupied, _) = plan_occupying(&network, false);
        assert!(occupied.iter().sum::<f64>() < 6.0, "{occupied:?}");
        assert_shortest_among_candidates(&network, false);
    }

    /// 一条入口车道分出两条机动，共用入口的接点。
    fn two_from_one_entry() -> SumoNetwork {
        let shapes = [
            "-38,0 -3,0",
            "0,2 0,4 17.68,21.68",
            "-12.73,-12.73 -26.87,-26.87",
        ];
        let [entry, east, south] = shapes.map(shape_length);
        parse_sumo_network_xml(&format!(
            r#"<net>
              <location netOffset="0,0" convBoundary="-7000,-6000,7000,6000"/>
              <edge id="W" from="w" to="J" type="highway.secondary"><lane id="W_0" index="0" length="{entry}" speed="5" shape="{}"/></edge>
              <edge id="E" from="J" to="e" type="highway.secondary"><lane id="E_0" index="0" length="{east}" speed="5" shape="{}"/></edge>
              <edge id="F" from="J" to="f" type="highway.secondary"><lane id="F_0" index="0" length="{south}" speed="5" shape="{}"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="10" speed="5" shape="-3,0 -0.9,0.5 0,2"/></edge>
              <edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" length="10" speed="5" shape="-3,0 -1.5,-1 -4,-5 -12.73,-12.73"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="f" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0 :J_1_0" shape="-24,-22 7,-22 7,8 -24,8">
                <request index="0" response="00" foes="00" cont="0"/>
                <request index="1" response="00" foes="00" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from="W" to="F" fromLane="0" toLane="0" via=":J_1_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
              <connection from=":J_1" to="F" fromLane="0" toLane="0"/>
            </net>"#,
            shapes[0], shapes[1], shapes[2],
        ))
        .unwrap()
    }

    #[test]
    fn a_shared_station_that_fails_does_not_use_up_the_trials() {
        // 共用入口缩短到 4.5、6、8、10 m 都会让另一条机动离目标更远。这些候选不重算整个
        // 路口，也不计次数，只缩短独占出口的候选因而轮得到。另一条机动只用到共用入口，
        // 入口相同、只换出口的候选沿用已有的预先核对，4 个入口位置各核对一次。
        let network = two_from_one_entry();
        with_planner(&network, false, |planner| {
            super::PRECHECK_COUNT.with(|count| count.set(0));
            let plan = planner.plan();
            assert!(plan.missing.is_empty(), "{:?}", plan.missing);
            assert_eq!(super::PRECHECK_COUNT.with(std::cell::Cell::get), 4);
            let rows: Vec<_> = (planner.maneuvers.iter().zip(&plan.replacements))
                .map(|(maneuver, row)| {
                    let [Some(entry), Some(exit)] = maneuver.ends(&planner.ends) else {
                        panic!("both lane ends are usable");
                    };
                    [entry.occupied_m(row.entry), exit.occupied_m(row.exit)]
                })
                .collect();
            assert!((rows[0][0] - 12.824).abs() < 1e-3, "{rows:?}");
            assert_eq!(rows[0][0], rows[1][0]);
            assert!(rows[0][1] <= 3.0 && rows[1][1] == 0.0, "{rows:?}");
            for shape in &plan.shapes {
                assert!(
                    shape.curve.min_radius_m >= TARGET_RADIUS_METERS,
                    "{shape:?}"
                );
            }
        });
    }

    /// 在 [`two_from_one_entry`] 的北面另加一条出口偏开 `shift` 的机动，进出车道都只有 6 m。
    fn two_from_one_entry_and_a_short_shift(shift: f64) -> SumoNetwork {
        let shapes = [
            "-38,0 -3,0",
            "0,2 0,4 17.68,21.68",
            "-12.73,-12.73 -26.87,-26.87",
            "-11,40 -5,40",
            &format!("5,{0} 11,{0}", 40.0 + shift),
        ];
        let [entry, east, south, north, shifted] = shapes.map(shape_length);
        parse_sumo_network_xml(&format!(
            r#"<net>
              <location netOffset="0,0" convBoundary="-7000,-6000,7000,6000"/>
              <edge id="W" from="w" to="J" type="highway.secondary"><lane id="W_0" index="0" length="{entry}" speed="5" shape="{}"/></edge>
              <edge id="E" from="J" to="e" type="highway.secondary"><lane id="E_0" index="0" length="{east}" speed="5" shape="{}"/></edge>
              <edge id="F" from="J" to="f" type="highway.secondary"><lane id="F_0" index="0" length="{south}" speed="5" shape="{}"/></edge>
              <edge id="G" from="g" to="J" type="highway.secondary"><lane id="G_0" index="0" length="{north}" speed="5" shape="{}"/></edge>
              <edge id="H" from="J" to="h" type="highway.secondary"><lane id="H_0" index="0" length="{shifted}" speed="5" shape="{}"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="10" speed="5" shape="-3,0 -0.9,0.5 0,2"/></edge>
              <edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" length="10" speed="5" shape="-3,0 -1.5,-1 -4,-5 -12.73,-12.73"/></edge>
              <edge id=":J_2" function="internal"><lane id=":J_2_0" index="0" length="10" speed="5" shape="-5,40 5,{}"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="f" type="dead_end" intLanes=""/>
              <junction id="g" type="dead_end" intLanes=""/>
              <junction id="h" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0 :J_1_0 :J_2_0" shape="-24,-22 7,-22 7,48 -24,48">
                <request index="0" response="000" foes="000" cont="0"/>
                <request index="1" response="000" foes="000" cont="0"/>
                <request index="2" response="000" foes="000" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from="W" to="F" fromLane="0" toLane="0" via=":J_1_0"/>
              <connection from="G" to="H" fromLane="0" toLane="0" via=":J_2_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
              <connection from=":J_1" to="F" fromLane="0" toLane="0"/>
              <connection from=":J_2" to="H" fromLane="0" toLane="0"/>
            </net>"#,
            shapes[0],
            shapes[1],
            shapes[2],
            shapes[3],
            shapes[4],
            40.0 + shift,
        ))
        .unwrap()
    }

    #[test]
    fn a_maneuver_already_missing_is_not_reopened_when_shortening() {
        // 北面的机动来回拐超过放宽后的上限，始终取不到连接。缩短共用入口的两条机动时，
        // 每次重算后它仍取不到连接，不再放开它的接点重选；两条机动照常取得连接并缩短。
        let network = two_from_one_entry_and_a_short_shift(5.0);
        with_planner(&network, false, |planner| {
            super::WIDENED_COUNT.with(|count| count.set(0));
            let plan = planner.plan();
            let missing: Vec<_> = (plan.missing.iter())
                .map(|(id, reason)| (*id, reason.code()))
                .collect();
            assert_eq!(
                missing,
                [("sumo:J:G_0-to-H_0::J_2_0", RejectionCode::ConnectionWeave)]
            );
            assert_eq!(super::WIDENED_COUNT.with(std::cell::Cell::get), 0);
            let rows: Vec<_> = (plan.replacements.iter())
                .map(|row| {
                    let maneuver = (planner.maneuvers.iter())
                        .find(|maneuver| maneuver.path_id == row.path_id)
                        .expect("planned maneuver");
                    let [Some(entry), Some(exit)] = maneuver.ends(&planner.ends) else {
                        panic!("both lane ends are usable");
                    };
                    [entry.occupied_m(row.entry), exit.occupied_m(row.exit)]
                })
                .collect();
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert!((rows[0][0] - 12.824).abs() < 1e-3, "{rows:?}");
            assert_eq!(rows[0][0], rows[1][0]);
            assert!(
                (rows[0][1] - 4.287).abs() < 1e-3 && rows[1][1] == 0.0,
                "{rows:?}"
            );
            for shape in &plan.shapes {
                assert!(
                    shape.curve.min_radius_m >= TARGET_RADIUS_METERS,
                    "{shape:?}"
                );
            }
        });
    }

    #[test]
    fn only_the_missing_maneuver_is_relaxed() {
        // 北面的机动放宽后取得连接。另外两条机动的连接与没有它时相同，来回拐不放宽。
        let rows = |network: &SumoNetwork| {
            with_planner(network, false, |planner| {
                let plan = planner.plan();
                assert!(plan.missing.is_empty(), "{:?}", plan.missing);
                (plan.replacements.into_iter().zip(plan.shapes))
                    .map(|(row, shape)| (row.path_id, (row.points, shape)))
                    .collect::<BTreeMap<_, _>>()
            })
        };
        let alone = rows(&two_from_one_entry());
        let mut together = rows(&two_from_one_entry_and_a_short_shift(3.0));
        let (_, relaxed) = together.remove("sumo:J:G_0-to-H_0::J_2_0").unwrap();
        assert!(!relaxed.curve.within_weave_limit(false));
        assert!(relaxed.curve.within_weave_limit(true));
        assert_eq!(together, alone);
        assert!((alone.values()).all(|(_, shape)| shape.curve.within_weave_limit(false)));
    }

    #[test]
    fn a_loop_past_half_a_turn_is_not_published() {
        // 入口朝东、出口朝北，可用路面只容得下顺时针绕 270° 的连接。来回拐 180°，超过上限。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-6,0 0,0",
                "0,0 7.07,-2.93 10,-10 7.07,-17.07 0,-20 -7.07,-17.07 -10,-10",
                "-10,-10 -10,-4",
            ],
            "-13,-24 16,-24 16,5 -13,5",
            "",
        );
        with_planner(&network, false, |planner| {
            let plan = planner.plan();
            let [(_, MissingConnection::Candidates(counts))] = &plan.missing[..] else {
                panic!("{:?} {:?}", plan.missing, plan.shapes);
            };
            assert!(counts.weave > 0, "{counts:?}");
        });
    }

    #[test]
    fn earlier_examples_are_the_shortest_among_their_candidates() {
        let networks = [
            (
                [
                    "-45.4,0 -20.4,0",
                    "-20.4,0 -13.2,1.2",
                    "-13.2,1.2 88.8,19.2",
                ],
                "-24,-4 -9,-4 -9,6 -24,6",
                true,
            ),
            (
                [
                    "-30.10,1.10 -5.10,-0.40 -3.00,0 -2,0",
                    "-2,0 -1,0.3 -0.3,1 0,2",
                    "0,2 0,3.00 0.40,5.10 -1.10,30.10",
                ],
                "-8,-3 3,-3 3,9 -8,9",
                false,
            ),
            (
                [
                    "-27.6,0 -2.6,0",
                    "-2.6,0 -1,0 0.7,0.7 2.18,2.18",
                    "2.18,2.18 22.18,22.18",
                ],
                "-4,-3 4,-3 4,4 -4,4",
                false,
            ),
        ];
        for (shapes, contour, stop_lines) in networks {
            let network = one_maneuver("highway.secondary", shapes, contour, "");
            assert_shortest_among_candidates(&network, stop_lines);
        }
    }

    #[test]
    fn a_station_pair_keeps_its_own_turn_that_reaches_the_target() {
        // 两端都留在车道端点时，接点允许的最大半径 5.56 m 只余 0.48 m，出口不另留直行段，
        // 实测 5.63 m；名义 5.5 m 余 0.51 m，留出直行段后实测达到 6 m，不必再占用出口。
        let network = one_maneuver(
            "highway.secondary",
            [
                "-27.6,0 -2.6,0",
                "-2.6,0 -1,0 0.7,0.7 2.18,2.18",
                "2.18,2.18 22.18,22.18",
            ],
            "-4,-3 4,-3 4,4 -4,4",
            "",
        );
        let (_, shape, occupied, _) = plan_occupying(&network, false);
        assert_eq!(occupied, [0.0; 2]);
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
    }

    #[test]
    fn a_station_pair_keeps_its_own_curve_that_reaches_the_target() {
        // 入口留在停止线上，出口也不占用时，直接连接的曲线按估计半径排第一的实测不到 6 m，
        // 后面的构形达到 6 m，不必再占用出口。
        let network = one_maneuver(
            "highway.secondary",
            ["-25.6,0 -0.6,0", "-0.6,0 27,20.25", "27,20.25 47,35.25"],
            "-3,-4 32,-4 32,26 -3,26",
            "",
        );
        let (_, shape, occupied, _) = plan_occupying(&network, true);
        assert_eq!(occupied, [0.0; 2]);
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
        assert!(
            shape.weave_rad <= WEAVE_LIMIT_DEGREES.to_radians(),
            "{shape:?}"
        );
    }

    #[test]
    fn a_turn_keeps_the_station_that_already_fits_one_lane() {
        // 入口长 5 m，按所需长度定下的接点占用 3.78 m，不在逐个尝试的档位上。只改出口的
        // 接点才达到 6 m。
        let network = right_angle(
            ["-8,0 -3,0", "-3,0 -1,0.5 0,2.5 0,6.3", "0,6.3 0,21.3"],
            "-4,-2 2,-2 2,8 -4,8",
        );
        let (connection, shape) = plan(&network).1.unwrap();
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
        assert_ne!(connection.entry.fraction, 1.0);
    }

    #[test]
    fn a_turn_keeps_the_best_stations_it_tried() {
        // 入口的接点留在停止线上。出口占用 0.5 m 时半径略有提高，占用 1.5 m 时才达到 6 m。
        let network = right_angle(
            [
                "-31.3,0 -6.3,0",
                "-6.3,0 -2,0.5 0,2.5 0,6.2",
                "0,6.2 0,21.2",
            ],
            "-8,-2 2,-2 2,9 -8,9",
        );
        let (_, shape) = plan_with(&network, true).1.unwrap();
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
        // 达不到 6 m 时取试到的最大半径，它不在名义范围最高的一级里。
        let network = right_angle(
            [
                "-31.2,0 -6.2,0",
                "-6.2,0 -2,0.5 0,2.5 0,6.6",
                "0,6.6 0,21.6",
            ],
            "-8,-2 2,-2 2,9 -8,9",
        );
        let (_, shape) = plan_with(&network, true).1.unwrap();
        assert!(
            (5.9..TARGET_RADIUS_METERS).contains(&shape.min_radius_m),
            "{shape:?}"
        );
    }

    #[test]
    fn a_reselection_tries_the_curve_the_first_plan_used() {
        // 入口的接点留在停止线上，到两条切线的交点只有 0.6 m，一次转过去的转弯连最小一级
        // 半径都构造不成，初配用的是直接连接两端的曲线。改选也要试这种曲线：出口多占一段
        // 之后达到 6 m。
        let network = one_maneuver(
            "highway.secondary",
            ["-25.6,0 -0.6,0", "-0.6,0 15,9", "15,9 60,36"],
            "-3,-3 20,-3 20,14 -3,14",
            "",
        );
        let (_, shape) = plan_with(&network, true).1.unwrap();
        assert!(shape.min_radius_m >= TARGET_RADIUS_METERS, "{shape:?}");
        assert!(
            shape.weave_rad.to_degrees() <= WEAVE_LIMIT_DEGREES,
            "{shape:?}"
        );
    }

    #[test]
    fn a_reselection_is_judged_for_the_whole_junction() {
        let attempt = |shortfalls: &[f64], weaves: &[u32], occupied_m: f64| Attempt {
            plan: JunctionPlan::default(),
            stations: Stations::new(),
            shortfalls: shortfalls.to_vec(),
            weaves: weaves.to_vec(),
            occupied_m,
        };
        let flat = [0; 3];
        let before = attempt(&[0.4, 0.3, 0.0], &flat, 5.0);
        let floor = &before.shortfalls;
        // 连带让别的机动达到目标，比只让自己近一些更好；两者都比改选前好。
        let reaches = attempt(&[0.4, 0.0, 0.0], &flat, 9.0);
        let nearer = attempt(&[0.2, 0.3, 0.0], &flat, 9.0);
        assert!(reaches.score() < nearer.score());
        assert!(nearer.score() < before.score());
        assert!(reaches.keeps(floor) && nearer.keeps(floor));
        // 让别的机动比改选前差的结果不采用，即使没有达到目标的机动更少。
        let trades = attempt(&[0.0, 0.31, 0.0], &flat, 5.0);
        assert!(trades.score() < before.score());
        assert!(!trades.keeps(floor));
        // 缩短占用时，各机动离目标都不更远、来回拐都不更大。
        assert!(attempt(&[0.4, 0.3, 0.0], &flat, 4.0).holds(&before));
        assert!(!attempt(&[0.4, 0.3, 0.0], &[0, 0, 1], 4.0).holds(&before));
        assert!(!attempt(&[0.4, 0.0, 0.01], &flat, 4.0).holds(&before));
    }

    #[test]
    fn tapers_from_one_entry_lane_share_its_station() {
        // 高速公路的一条车道分到两条匝道，其中一条只有 32 m 长。
        let network = parse_sumo_network_xml(
            r#"<net>
              <location netOffset="0,0" convBoundary="-7000,-6000,7000,6000"/>
              <edge id="W" from="w" to="J" type="highway.motorway"><lane id="W_0" index="0" length="95" speed="5" shape="-100,0 -5,0"/></edge>
              <edge id="E" from="J" to="e" type="highway.motorway_link"><lane id="E_0" index="0" length="95" speed="5" shape="5,4 100,4"/></edge>
              <edge id="F" from="J" to="f" type="highway.motorway_link"><lane id="F_0" index="0" length="32" speed="5" shape="5,-4 37,-4"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="10.77" speed="5" shape="-5,0 5,-4"/></edge>
              <edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" length="10.77" speed="5" shape="-5,0 5,4"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="f" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0 :J_1_0" shape="-6,-7 6,-7 6,7 -6,7">
                <request index="0" response="00" foes="00" cont="0"/>
                <request index="1" response="00" foes="00" cont="0"/>
              </junction>
              <connection from="W" to="F" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_1_0"/>
              <connection from=":J_0" to="F" fromLane="0" toLane="0"/>
              <connection from=":J_1" to="E" fromLane="0" toLane="0"/>
            </net>"#,
        )
        .unwrap();
        with_planner(&network, false, |planner| {
            let mut attempt = planner.fill();
            planner.improve(&mut attempt);
            assert!(
                attempt.plan.missing.is_empty(),
                "{:?}",
                attempt.plan.missing
            );
            let [first, second] = &attempt.plan.replacements[..] else {
                panic!("two connections");
            };
            assert_eq!(first.entry, second.entry);
            for (maneuver, connection) in planner.maneuvers.iter().zip(&attempt.plan.replacements) {
                assert_eq!(
                    maneuver.keys().map(|key| attempt.stations[&key]),
                    [connection.entry, connection.exit]
                );
            }
        });
    }

    #[test]
    fn lanes_are_compared_at_published_precision() {
        // 首选的接点上，中心距量化前为 2.500075 m，量化后为 2.499809 m。
        let network = one_maneuver(
            "highway.secondary",
            [
                "4968,5000 4988,5000",
                "4988,5000 4996,5000 5000,5004 5000,5012",
                "5000,5012 5000,5032",
            ],
            "4987,4999 5001,4999 5001,5013 4999,5013 4987,5001",
            r#"<edge id="X" from="a" to="b"><lane id="X_0" index="0" length="28.284" speed="5" shape="4975.38,5024.8 4995.38,5004.8"/></edge>
              <junction id="a" type="dead_end" intLanes=""/>
              <junction id="b" type="dead_end" intLanes=""/>"#,
        );
        let (connection, _) = plan(&network).1.unwrap();
        let lane = network.lane("X_0").unwrap();
        let lane = canonical_points(&network, lane).unwrap();
        assert!(!may_touch(
            &published(&connection.points),
            &published(&lane)
        ));
    }
}
