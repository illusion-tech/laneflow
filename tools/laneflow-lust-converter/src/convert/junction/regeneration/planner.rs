//! 为一个路口的机动选取接点并构造连接。
//!
//! 先按各机动所需的长度为每条车道的一端定下接点，同一端的机动共用。有机动因此取不到
//! 连接时，只为这些机动的车道另找接点；仍不成时，整个路口逐条机动另找接点。

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{
    ExternalLane, JunctionInput, ManeuverInput, PlanningSource, canonical_points, invalid_strip,
    regeneration_strip,
    stations::{Kept, LaneEnd, Side},
};
use crate::{
    ModelFault, RejectionCode, Result,
    output::{
        clearance::{BODY_CONTACT_METERS, Extent, may_touch},
        emit::{
            SUMO_LANE_WIDTH_METERS,
            junction_regeneration::{JunctionReplacement, JunctionStation},
        },
        geom::{
            junction_curve::{
                Anchor, Connection, ConnectionShape, Corner, Curve, RADIUS_STEPS_METERS,
                SingleCurveRejection, TARGET_RADIUS_METERS, WEAVE_LIMIT_DEGREES, single_curve,
                single_turn,
            },
            junction_sweep::{SweepRejection, SweepSurface},
        },
    },
    sumo::SUMO_ID_PREFIX,
};

type Point = [f64; 3];

/// 转弯在一条车道上最多占用的长度。转角很大时，6 m 半径需要的切线长会远超过它。
const TURN_REACH_METERS: f64 = 15.0;
/// 横移的最大偏角约为 1.875 × 横移 / 长度。一来一回合计不超过 10° 时，长度约为横移的
/// 24 倍。
const TAPER_LENGTH_PER_SHIFT: f64 = 24.0;
/// 高速公路出入口的渐变段长度。
const MOTORWAY_TAPER_METERS: f64 = 80.0;
/// 渐变段在普通道路的一条车道上最多占用的长度和比例。
const TAPER_REACH_METERS: f64 = 45.0;
const TAPER_SHARE: f64 = 0.4;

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

#[derive(Default)]
pub(super) struct JunctionPlan<'p> {
    /// 与所选机动的次序一致。
    pub(super) replacements: Vec<JunctionReplacement>,
    pub(super) missing: Vec<(&'p str, MissingConnection)>,
}

/// 接点未定时先试哪里。
#[derive(Clone, Copy)]
enum Preference {
    /// 离按所需长度定下的接点近的在前，少影响共用该车道的其他机动。
    Assigned,
    /// 占用原车道较短的在前。
    Shortest,
}

type EndKey<'a> = (&'a str, Side);
type Ends<'a> = BTreeMap<EndKey<'a>, std::result::Result<LaneEnd<'a>, String>>;
type Stations<'a> = BTreeMap<EndKey<'a>, JunctionStation>;

struct Maneuver<'a, 'p> {
    path_id: &'p str,
    input: &'a ManeuverInput<'a>,
    /// 来源内部车道依次相连的点列。
    internal: Vec<Point>,
    rings: [Vec<[f64; 2]>; 3],
    /// 进出车道上需要占用的长度。
    wanted: [f64; 2],
}

pub(super) struct Planner<'a, 'p> {
    source: &'a PlanningSource<'a>,
    ends: Ends<'a>,
    /// 按所需长度定下的接点。
    assigned: Stations<'a>,
    maneuvers: Vec<Maneuver<'a, 'p>>,
    /// 连接可能靠近的路口外车道。
    nearby: Vec<&'a ExternalLane>,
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
            for id in &input.path.internal_edge_ids {
                if let Some(lane) = id
                    .strip_prefix(SUMO_ID_PREFIX)
                    .and_then(|id| internal_lanes.get(id))
                {
                    internal.extend(canonical_points(source.network, lane)?);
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
                wanted: [0.0; 2],
            });
        }
        for maneuver in &mut maneuvers {
            if let [Some(entry), Some(exit)] = maneuver.ends(&ends) {
                maneuver.wanted = wanted_lengths(source, entry, exit);
            }
        }
        // 连接只会落在路口轮廓和进出车道可占用的部分里。
        let area = Extent::of(
            junction
                .contour
                .iter()
                .chain(maneuvers.iter().flat_map(|maneuver| &maneuver.internal))
                .chain(ends.values().flatten().flat_map(|end| &end.points)),
        );
        let nearby = source
            .external
            .iter()
            .filter(|lane| lane.extent.within(area, BODY_CONTACT_METERS))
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
            related,
        })
    }

    /// 依次放宽接点，取第一个为全部机动取得连接的结果；都不成时返回缺得最少的一个。
    pub(super) fn plan(&self) -> JunctionPlan<'p> {
        let assigned = self.connect(self.assigned.clone(), Preference::Assigned);
        if assigned.missing.is_empty() {
            return assigned;
        }
        let mut kept = self.assigned.clone();
        for maneuver in &self.maneuvers {
            if assigned
                .missing
                .iter()
                .any(|(id, _)| *id == maneuver.path_id)
            {
                for key in maneuver.keys() {
                    kept.remove(&key);
                }
            }
        }
        let searched_all = kept.is_empty() && self.maneuvers.len() == 1;
        let mut best = assigned;
        let mut widen = |stations, preference| {
            let plan = self.connect(stations, preference);
            if plan.missing.len() < best.missing.len() {
                best = plan;
            }
            best.missing.is_empty()
        };
        // 只有一条机动时，两种次序试的是同一批接点。
        if !widen(kept, Preference::Assigned) && !searched_all {
            widen(Stations::new(), Preference::Shortest);
        }
        best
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
    fn connect(&self, mut stations: Stations<'a>, preference: Preference) -> JunctionPlan<'p> {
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
            if let Ok(replacement) = &outcome {
                let [entry, exit] = maneuver.keys();
                stations.insert(entry, replacement.entry);
                stations.insert(exit, replacement.exit);
            }
            outcomes[index] = Some(outcome);
        }
        let mut plan = JunctionPlan::default();
        for (maneuver, outcome) in self.maneuvers.iter().zip(outcomes) {
            match outcome.expect("every maneuver was tried") {
                Ok(replacement) => plan.replacements.push(replacement),
                Err(reason) => plan.missing.push((maneuver.path_id, reason)),
            }
        }
        plan
    }

    fn connect_maneuver(
        &self,
        maneuver: &Maneuver<'a, 'p>,
        stations: &Stations<'a>,
        preference: Preference,
    ) -> std::result::Result<JunctionReplacement, MissingConnection> {
        let end = |key: EndKey<'a>| {
            self.ends[&key]
                .as_ref()
                .map_err(|message| MissingConnection::Attachment(message.clone()))
        };
        let [entry_key, exit_key] = maneuver.keys();
        let (entry, exit) = (end(entry_key)?, end(exit_key)?);
        let choices = |key: EndKey<'a>, end: &LaneEnd<'_>| {
            stations
                .get(&key)
                .map_or_else(|| end.trial_stations(), |&station| vec![station])
        };
        let exits = choices(exit_key, exit);
        let mut pairs: Vec<_> = choices(entry_key, entry)
            .into_iter()
            .flat_map(|from| exits.iter().map(move |&to| (from, to)))
            .collect();
        let assigned = |key: EndKey<'a>, end: &LaneEnd<'_>| match preference {
            Preference::Assigned => end.occupied_m(self.assigned[&key]),
            Preference::Shortest => 0.0,
        };
        let (entry_m, exit_m) = (assigned(entry_key, entry), assigned(exit_key, exit));
        pairs.sort_by_cached_key(|&(from, to)| {
            let millimetres = |metres: f64| (metres * 1_000.0).round() as u64;
            let (entry_at, exit_at) = (entry.occupied_m(from), exit.occupied_m(to));
            (
                millimetres((entry_at - entry_m).abs() + (exit_at - exit_m).abs()),
                millimetres(entry_at + exit_at),
            )
        });

        let mut judge = match Judge::new(self, maneuver, [entry, exit], stations) {
            Ok(judge) => judge,
            Err(counts) => return Err(MissingConnection::Candidates(counts)),
        };
        let direction = self.source.direction;
        let anchors =
            |(from, to): (JunctionStation, JunctionStation)| (entry.anchor(from), exit.anchor(to));
        let mut found = None;
        'turns: for step in RADIUS_STEPS_METERS {
            for &pair in &pairs {
                let (start, finish) = anchors(pair);
                if let Some(connection) =
                    single_turn(start, finish, step, direction, |curve, points| {
                        judge.accepts(pair, curve, points)
                    })
                {
                    found = Some((pair, connection));
                    break 'turns;
                }
            }
        }
        if found.is_none() {
            for &pair in &pairs {
                let (start, finish) = anchors(pair);
                match single_curve(
                    start,
                    finish,
                    WEAVE_LIMIT_DEGREES.to_radians(),
                    direction,
                    |curve, points| judge.accepts(pair, curve, points),
                ) {
                    Ok(connection) => {
                        found = Some((pair, connection));
                        break;
                    }
                    Err(SingleCurveRejection::Weave) => judge.counts.weave += 1,
                    Err(SingleCurveRejection::NoCandidate) => {}
                }
            }
        }
        let Some(((entry, exit), Connection { curves, points })) = found else {
            return Err(MissingConnection::Candidates(judge.counts));
        };
        Ok(JunctionReplacement {
            path_id: maneuver.path_id.to_owned(),
            entry,
            exit,
            points,
            curves,
            sweep_surface: Some(maneuver.rings.clone()),
        })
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
}

/// 一条机动的候选是否可用：中心线留在可用路面内，来回拐不超过上限，并且不新靠近路口外的
/// 其他车道。
struct Judge<'s, 'a> {
    surface: SweepSurface<'s>,
    work: usize,
    counts: CandidateCounts,
    ends: [&'s LaneEnd<'a>; 2],
    internal: &'s [Point],
    /// 须核对的路口外车道。已定接点的只取留给车道自身的部分。
    lanes: Vec<(Extent, Vec<Point>)>,
}

impl<'s, 'a> Judge<'s, 'a> {
    fn new(
        planner: &'s Planner<'a, '_>,
        maneuver: &'s Maneuver<'a, '_>,
        ends: [&'s LaneEnd<'a>; 2],
        stations: &Stations<'a>,
    ) -> std::result::Result<Self, CandidateCounts> {
        const MANEUVER_WORK: usize = 8_000_000;

        let mut work = MANEUVER_WORK;
        let mut counts = CandidateCounts::default();
        let surface = match SweepSurface::prepare(&maneuver.rings, &mut work) {
            Ok(surface) => surface,
            Err(rejection) => {
                counts.record(rejection);
                return Err(counts);
            }
        };
        let related = &planner.related[maneuver.input.path.id.as_str()];
        let lanes = planner
            .nearby
            .iter()
            .filter(|lane| !related.contains(lane.id.as_str()))
            .map(|lane| {
                let cut = [Side::Entry, Side::Exit].into_iter().find_map(|side| {
                    let (key, &station) = stations.get_key_value(&(lane.id.as_str(), side))?;
                    Some(planner.ends[key].as_ref().ok()?.kept_points(station))
                });
                match cut {
                    Some(points) => (Extent::of(&points), points),
                    None => (lane.extent, lane.points.clone()),
                }
            })
            .collect();
        Ok(Self {
            surface,
            work,
            counts,
            ends,
            internal: &maneuver.internal,
            lanes,
        })
    }

    fn accepts(
        &mut self,
        stations: (JunctionStation, JunctionStation),
        curve: &Curve,
        points: &[Point],
    ) -> bool {
        const PROOF_WORK: usize = 1_000_000;

        if self.work == 0 {
            return false;
        }
        let allowance = self.work.min(PROOF_WORK);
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
            return false;
        }
        if ConnectionShape::measure(points).weave_rad > WEAVE_LIMIT_DEGREES.to_radians() {
            self.counts.weave += 1;
            return false;
        }
        if self.nears_another_lane(stations, points) {
            self.counts.near_lane += 1;
            return false;
        }
        true
    }

    /// 来源里相距不小于车身接触距离、连接却比它更近的车道。
    fn nears_another_lane(
        &self,
        (entry, exit): (JunctionStation, JunctionStation),
        points: &[Point],
    ) -> bool {
        let extent = Extent::of(points);
        let mut source = None;
        self.lanes.iter().any(|(bounds, lane)| {
            extent.within(*bounds, BODY_CONTACT_METERS)
                && may_touch(points, lane)
                && !may_touch(
                    source.get_or_insert_with(|| {
                        let mut run = self.ends[0].replaced_points(entry);
                        run.extend_from_slice(self.internal);
                        run.extend(self.ends[1].replaced_points(exit));
                        run.dedup();
                        run
                    }),
                    lane,
                )
        })
    }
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

/// 一条机动需要在进出车道上占用的长度。转弯取 6 m 半径的切线长超出路口的部分；近似直行的
/// 机动横移时，取渐变段超出路口的部分。
fn wanted_lengths(
    source: &PlanningSource<'_>,
    entry: &LaneEnd<'_>,
    exit: &LaneEnd<'_>,
) -> [f64; 2] {
    let [start, finish] = [entry, exit].map(|end| end.anchor(end.mouth()));
    if let Some(corner) = Corner::between(start, finish) {
        let length = corner.tangent_length(TARGET_RADIUS_METERS);
        return [corner.before_m, corner.after_m]
            .map(|room| (length - room).clamp(0.0, TURN_REACH_METERS));
    }
    let Some((shift, ahead)) = lateral_shift(start, finish) else {
        return [0.0; 2];
    };
    // 出入口至少错开半条车道。更小的错位是普通的接缝误差。
    let motorway = shift > SUMO_LANE_WIDTH_METERS / 2.0
        && [entry, exit]
            .iter()
            .any(|end| source.motorways.contains(end.lane.edge_id.as_str()));
    let length = TAPER_LENGTH_PER_SHIFT * shift;
    let (length, share, longest) = if motorway {
        (length.max(MOTORWAY_TAPER_METERS), 1.0, f64::INFINITY)
    } else {
        (length, TAPER_SHARE, TAPER_REACH_METERS)
    };
    let missing = (length - ahead).max(0.0);
    let [entry_limit, exit_limit] =
        [entry, exit].map(|end| end.reach_m().min(end.length_m() * share).min(longest));
    // 两侧各担一半，横移的中点落在路口里，那里两条车道的条带才相接。一侧不够时由
    // 另一侧补足。
    let back = (missing / 2.0).min(entry_limit);
    let on = (missing - back).min(exit_limit);
    [(missing - on).min(entry_limit), on]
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
mod tests {
    use std::collections::BTreeMap;

    use laneflow_compiler::GeometryDirectionProfile;

    use super::*;
    use crate::{
        convert::junction::{RequestBindings, StubWeldGate, normalize_junctions},
        sumo::{SumoNetwork, parse_sumo_network_xml},
    };

    /// 两条长 `reach` 的车道隔着 10 m 宽的路口相对，出口车道偏开 `shift`。
    fn offset_lanes(reach: f64, shift: f64, road_type: &str) -> SumoNetwork {
        let end = reach + 5.0;
        parse_sumo_network_xml(&format!(
            r#"<net>
              <location netOffset="0,0" convBoundary="-200,-200,200,200"/>
              <edge id="W" from="w" to="J" type="{road_type}"><lane id="W_0" index="0" length="{reach}" speed="5" shape="-{end},0 -5,0"/></edge>
              <edge id="E" from="J" to="e" type="{road_type}"><lane id="E_0" index="0" length="{reach}" speed="5" shape="5,{shift} {end},{shift}"/></edge>
              <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="10" speed="5" shape="-5,0 5,{shift}"/></edge>
              <junction id="w" type="dead_end" intLanes=""/>
              <junction id="e" type="dead_end" intLanes=""/>
              <junction id="J" type="priority" intLanes=":J_0_0" shape="-6,-6 6,-6 6,9 -6,9">
                <request index="0" response="0" foes="0" cont="0"/>
              </junction>
              <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
              <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
            </net>"#
        ))
        .unwrap()
    }

    /// 规划 `J` 的唯一一条机动，同时给出它在进出车道上需要占用的长度。
    fn plan(
        network: &SumoNetwork,
    ) -> (
        [f64; 2],
        std::result::Result<JunctionReplacement, RejectionCode>,
    ) {
        let topology = normalize_junctions(network, &StubWeldGate::Unrestricted).unwrap();
        let requests = RequestBindings::new(network, &topology);
        let junction = network.junction("J").unwrap();
        let input = JunctionInput::from_source(network, &topology, &requests, junction)
            .unwrap()
            .unwrap();
        let sites = BTreeMap::new();
        let source =
            PlanningSource::new(network, GeometryDirectionProfile::Compact5Deg, &sites).unwrap();
        let path = input.maneuvers[0].path.id.as_str();
        let wanted = Planner::new(&input, &source, &[path]).unwrap().maneuvers[0].wanted;
        let outcome = input
            .plan(&source, &[path])
            .map(|mut plans| plans.remove(0))
            .map_err(|error| error.rejection().0);
        (wanted, outcome)
    }

    #[test]
    fn a_lateral_shift_takes_a_taper_shared_by_both_lanes() {
        // 渐变段的长度是横移的 24 倍，高速公路出入口至少 80 m。路口内已有 10 m。
        for (road_type, shift, expected) in [
            ("highway.secondary", 2.0, 19.0),
            ("highway.motorway_link", 2.0, 35.0),
            ("highway.motorway", 3.0, 35.0),
            // 错开不到半条车道的不是出入口。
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
            let connection = outcome.unwrap();
            let shape = ConnectionShape::measure(&connection.points);
            assert!(
                shape.weave_rad.to_degrees() <= WEAVE_LIMIT_DEGREES,
                "{road_type} {shift} {shape:?}"
            );
        }
    }

    #[test]
    fn a_shift_too_short_for_the_weave_limit_is_rejected() {
        let (_, outcome) = plan(&offset_lanes(6.0, 3.0, "highway.secondary"));
        assert_eq!(outcome.err(), Some(RejectionCode::ConnectionWeave));
    }
}
