//! 整网来源让行的合成用例：从来源路网走完整条转换流程，再从制品读回。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

mod signals;
mod stop_lines;

use laneflow_compiler::{GeometryDirectionProfile, RigidTwoAxleGeometryInput};
use laneflow_static_contract::{
    ConflictZoneOrdinal, EntityKind, LaneEdgeOrdinal, ManeuverGateOrdinal, ParticipantStreamOrdinal,
};
use laneflow_static_network::{ConflictPathAnchor, SharedNetworkRevision, SpatialBuildOption};

use super::SurveyedPlans;
use crate::{
    CheckFault, ModelFault, RejectionCode, Result,
    config::GapAcceptance,
    convert::{
        TopologyConvertOptions,
        arrival::Arrivals,
        profiles::VehicleProfiles,
        routes::compiled::{checked_revision_with_spatial, edge_ordinal},
        topology::convert_network_packages_with_splice,
    },
    output::{
        TopologyArtifacts,
        emit::{edge_key, junction_regeneration::JunctionSplice},
        geom::ReportSource,
        model::VehicleProfile,
    },
    sumo::{SumoNetwork, parse_sumo_network_xml},
};

type Point = [f64; 2];

/// 四向路口的半宽。入口车道靠行驶方向右侧，中心线离路中 1.75 m。
const HALF: f64 = 12.0;
const LANE: f64 = 1.75;
const ARM: f64 = 40.0;

/// 路口的一条进出车道，按行驶方向给出折线。
struct Lane {
    id: &'static str,
    entry: bool,
    shape: Vec<Point>,
}

/// 一条来源机动。`yields` 是它要让的机动在表中的序号。
struct Turn {
    from: &'static str,
    to: &'static str,
    yields: &'static [usize],
    /// 来源允许驶入后在内部等候时，给出内部等候点列出的来车和须等其清空的机动。
    waits: Option<Waiting>,
}

#[derive(Clone, Copy)]
struct Waiting {
    approaching: &'static [usize],
    occupied: &'static [usize],
}

const fn turn(from: &'static str, to: &'static str, yields: &'static [usize]) -> Turn {
    Turn {
        from,
        to,
        yields,
        waits: None,
    }
}

const fn waiting(
    from: &'static str,
    to: &'static str,
    yields: &'static [usize],
    occupied: &'static [usize],
) -> Turn {
    Turn {
        from,
        to,
        yields,
        waits: Some(Waiting {
            approaching: yields,
            occupied,
        }),
    }
}

/// 标准四向路口的车道。名字首字母是方位，`i` 驶入，`o` 驶出。
fn lane(id: &'static str) -> Lane {
    let far = HALF + ARM;
    let (entry, shape) = match id {
        "Si" => (true, [[LANE, -far], [LANE, -HALF]]),
        "So" => (false, [[-LANE, -HALF], [-LANE, -far]]),
        "Ni" => (true, [[-LANE, far], [-LANE, HALF]]),
        "No" => (false, [[LANE, HALF], [LANE, far]]),
        "Wi" => (true, [[-far, -LANE], [-HALF, -LANE]]),
        "Wo" => (false, [[-HALF, LANE], [-far, LANE]]),
        "Ei" => (true, [[far, LANE], [HALF, LANE]]),
        "Eo" => (false, [[HALF, -LANE], [far, -LANE]]),
        other => panic!("unknown standard lane {other}"),
    };
    Lane {
        id,
        entry,
        shape: shape.to_vec(),
    }
}

fn length(shape: &[Point]) -> f64 {
    shape
        .windows(2)
        .map(|pair| libm::hypot(pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]))
        .sum()
}

fn text(origin: Point, shape: &[Point]) -> String {
    shape
        .iter()
        .map(|[x, y]| format!("{:.3},{:.3}", origin[0] + x, origin[1] + y))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 写出只有一个路口 `J` 的来源路网。内部车道取连接两端的直线，在内部等候时从中点分成两段。
fn network(lanes: &[Lane], turns: &[Turn]) -> SumoNetwork {
    signalled_network(lanes, turns, &[])
}

/// 同 [`network`]，另给出各相位的秒数和灯色。灯色逐字对应机动，`.` 表示该机动不受控制。没有相位
/// 时是无信号路口。
fn signalled_network(lanes: &[Lane], turns: &[Turn], phases: &[(u32, &str)]) -> SumoNetwork {
    network_at([0.0; 2], lanes, turns, phases)
}

/// 同 [`signalled_network`]，路口中心移到 `origin`。
fn network_at(
    origin: Point,
    lanes: &[Lane],
    turns: &[Turn],
    phases: &[(u32, &str)],
) -> SumoNetwork {
    network_of(&[Site {
        id: "J",
        origin,
        lanes,
        turns,
        phases,
    }])
}

/// 路网里的一个路口。车道的坐标以路口中心为原点。
struct Site<'a> {
    id: &'a str,
    origin: Point,
    lanes: &'a [Lane],
    turns: &'a [Turn],
    phases: &'a [(u32, &'a str)],
}

/// 写出有多个路口的来源路网。一个路口的驶出车道与另一个路口的驶入车道同名时，是连接两者的同一条
/// 车道，形状以在前的路口为准。
fn network_of(sites: &[Site<'_>]) -> SumoNetwork {
    let mut ends: BTreeMap<_, [Option<&str>; 2]> = BTreeMap::new();
    for site in sites {
        for lane in site.lanes {
            ends.entry(lane.id).or_default()[usize::from(lane.entry)] = Some(site.id);
        }
    }
    let mut roads = String::new();
    for site in sites {
        for lane in site.lanes {
            let Some([from, to]) = ends.remove(lane.id) else {
                continue;
            };
            let dead_end = format!("n{}", lane.id);
            write!(
                roads,
                r#"<edge id="{id}" from="{from}" to="{to}"><lane id="{id}_0" index="0" speed="8" length="{length:.3}" shape="{shape}"/></edge>"#,
                id = lane.id,
                from = from.unwrap_or(&dead_end),
                to = to.unwrap_or(&dead_end),
                length = length(&lane.shape),
                shape = text(site.origin, &lane.shape),
            )
            .unwrap();
            if from.is_none() || to.is_none() {
                write!(
                    roads,
                    r#"<junction id="{dead_end}" type="dead_end" incLanes="" intLanes=""/>"#
                )
                .unwrap();
            }
        }
    }
    let sites: String = sites.iter().map(Site::xml).collect();
    let xml = format!(
        r#"<net version="0.27"><location netOffset="0,0" convBoundary="-200,-200,200,200"/>{roads}{sites}</net>"#
    );
    parse_sumo_network_xml(&xml).unwrap()
}

impl Site<'_> {
    /// 路口、它的内部车道、信号和连接。
    fn xml(&self) -> String {
        let &Self {
            id: junction,
            origin,
            lanes,
            turns,
            phases,
        } = self;
        let link = |index: usize| match phases.first() {
            Some((_, state)) if state.as_bytes()[index] != b'.' => {
                format!(r#" tl="{junction}" linkIndex="{index}""#)
            }
            _ => String::new(),
        };
        let by_id: BTreeMap<_, _> = lanes.iter().map(|lane| (lane.id, lane)).collect();
        // 每条机动最后一段内部车道的标识，也是请求矩阵里的位置。
        let last = |index: usize| match turns[index].waits {
            Some(_) => format!(":{junction}_{}_0", turns.len() + index),
            None => format!(":{junction}_{index}_0"),
        };
        let mut edges = String::new();
        let mut links = String::new();
        let mut nodes = String::new();
        let mut requests = String::new();
        for (index, turn) in turns.iter().enumerate() {
            let start = *by_id[turn.from].shape.last().unwrap();
            let end = by_id[turn.to].shape[0];
            let middle = [(start[0] + end[0]) / 2.0, (start[1] + end[1]) / 2.0];
            let mut internal = |edge: usize, shape: &[Point]| {
                write!(
                edges,
                r#"<edge id=":{junction}_{edge}" function="internal"><lane id=":{junction}_{edge}_0" index="0" speed="8" length="{:.3}" shape="{}"/></edge>"#,
                length(shape),
                text(origin, shape),
            )
            .unwrap();
            };
            write!(
            links,
            r#"<connection from="{}" to="{}" fromLane="0" toLane="0" via=":{junction}_{index}_0"{}/>"#,
            turn.from,
            turn.to,
            link(index)
        )
        .unwrap();
            if let Some(waits) = turn.waits {
                let next = turns.len() + index;
                internal(index, &[start, middle]);
                internal(next, &[middle, end]);
                write!(
                links,
                r#"<connection from=":{junction}_{index}" to="{to}" fromLane="0" toLane="0" via=":{junction}_{next}_0"/><connection from=":{junction}_{next}" to="{to}" fromLane="0" toLane="0"/>"#,
                to = turn.to
            )
            .unwrap();
                let approach: String = waits
                    .approaching
                    .iter()
                    .map(|&target| format!(" {}_0", turns[target].from))
                    .collect();
                // 来车的首段内部车道同时列为须清空的车道。
                let occupied: BTreeSet<_> = waits
                    .approaching
                    .iter()
                    .map(|target| format!(":{junction}_{target}_0"))
                    .chain(waits.occupied.iter().map(|&target| last(target)))
                    .collect();
                write!(
                nodes,
                r#"<junction id=":{junction}_{next}_0" type="internal" incLanes=":{junction}_{index}_0{approach}" intLanes="{}"/>"#,
                occupied.into_iter().collect::<Vec<_>>().join(" ")
            )
            .unwrap();
            } else {
                internal(index, &[start, end]);
                write!(
                    links,
                    r#"<connection from=":{junction}_{index}" to="{}" fromLane="0" toLane="0"/>"#,
                    turn.to
                )
                .unwrap();
            }
            let bits = |set: &dyn Fn(usize) -> bool| -> String {
                (0..turns.len())
                    .rev()
                    .map(|other| if set(other) { '1' } else { '0' })
                    .collect()
            };
            write!(
                requests,
                r#"<request index="{index}" response="{}" foes="{}" cont="{}"/>"#,
                bits(&|other| turn.yields.contains(&other)),
                bits(&|other| turn.yields.contains(&other) || turns[other].yields.contains(&index)),
                u8::from(turn.waits.is_some())
            )
            .unwrap();
        }
        let internals: Vec<_> = (0..turns.len()).map(last).collect();
        // 轮廓包住全部进出车道靠路口的一端。
        let edge = 1.0
            + lanes
                .iter()
                .map(|lane| {
                    let [x, y] = if lane.entry {
                        *lane.shape.last().unwrap()
                    } else {
                        lane.shape[0]
                    };
                    x.abs().max(y.abs())
                })
                .fold(0.0, f64::max);
        let (kind, program) = if phases.is_empty() {
            ("priority", String::new())
        } else {
            let phases: String = phases
                .iter()
                .map(|(seconds, state)| {
                    let state = state.replace('.', "r");
                    format!(r#"<phase duration="{seconds}" state="{state}"/>"#)
                })
                .collect();
            let program = format!(
                r#"<tlLogic id="{junction}" type="static" programID="0" offset="0">{phases}</tlLogic>"#
            );
            ("traffic_light", program)
        };
        let outline = text(
            origin,
            &[[-edge, -edge], [edge, -edge], [edge, edge], [-edge, edge]],
        );
        format!(
            r#"{edges}{program}{nodes}
        <junction id="{junction}" type="{kind}" incLanes="" intLanes="{}" shape="{outline}">{requests}</junction>{links}"#,
            internals.join(" ")
        )
    }
}

fn standard(ids: &[&'static str], turns: &[Turn]) -> SumoNetwork {
    network(&ids.iter().map(|id| lane(id)).collect::<Vec<_>>(), turns)
}

struct Converted {
    artifacts: TopologyArtifacts,
    splice: JunctionSplice,
    revision: Arc<SharedNetworkRevision>,
}

/// 一条机动在制品里的门，以及各冲突区所用的门。
#[derive(Debug, PartialEq)]
struct Gates {
    declared: Vec<u32>,
    /// 对方机动、准入门的转换下标、本机动是否让行。
    zones: BTreeMap<String, (u32, bool)>,
}

/// 用例车型。车长取自 fixture，为 5 m。
const VEHICLE: RigidTwoAxleGeometryInput = RigidTwoAxleGeometryInput {
    wheelbase_m: 2.8,
    track_width_m: 1.6,
    reference_height_m: 0.5,
    rear_overhang_m: 1.1,
    width_m: 1.8,
    bottom_height_m: -0.3,
    top_height_m: 1.0,
    max_steering_angle_rad: 0.54,
    max_steering_rate_rad_s: 0.55,
};

fn convert_with(network: &SumoNetwork, gap: Option<GapAcceptance>) -> Result<Converted> {
    convert_vehicle(network, gap, VEHICLE)
}

fn convert_vehicle(
    network: &SumoNetwork,
    gap: Option<GapAcceptance>,
    vehicle: RigidTwoAxleGeometryInput,
) -> Result<Converted> {
    let mut profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))?
    .rows()[..1]
        .to_vec();
    profiles[0].geometry = Some(vehicle.into());
    convert_profiles(network, gap, &profiles)
}

fn convert_profiles(
    network: &SumoNetwork,
    gap: Option<GapAcceptance>,
    profiles: &[VehicleProfile],
) -> Result<Converted> {
    let options = TopologyConvertOptions {
        direction_profile: GeometryDirectionProfile::Compact5Deg,
        gap_acceptance: gap,
        regenerate_junction_geometry: true,
        ..TopologyConvertOptions::default()
    };
    let (artifacts, _, splice) = convert_network_packages_with_splice(
        network,
        &network.tl_logics,
        profiles,
        &options,
        ReportSource::unverified_unknown(),
        &Arrivals::default(),
        &SurveyedPlans::new(),
    )?;
    let revision = checked_revision_with_spatial(
        &artifacts.network_lfca,
        SpatialBuildOption::RetainAvailable,
    )?;
    Ok(Converted {
        artifacts,
        splice: splice.expect("regenerated junctions"),
        revision,
    })
}

fn convert(network: &SumoNetwork) -> Result<Converted> {
    convert_with(network, Some(GapAcceptance::UrbanConservativeV1))
}

fn rejection(network: &SumoNetwork) -> crate::Error {
    match convert(network) {
        Ok(_) => panic!("conversion should be rejected"),
        Err(error) => error,
    }
}

impl Converted {
    /// 来源机动的标识，按进出车道取。
    fn id(&self, from: &str, to: &str) -> &str {
        let lanes = format!(":{from}_0-to-{to}_0:");
        self.splice
            .connectors
            .keys()
            .find(|id| id.contains(&lanes))
            .unwrap_or_else(|| panic!("no maneuver {lanes}"))
    }

    fn route(&self, from: &str, to: &str) -> Vec<LaneEdgeOrdinal> {
        let entry = format!("sumo:{from}_0");
        let exit = format!("sumo:{to}_0");
        std::iter::once(&entry)
            .chain(&self.splice.connectors[self.id(from, to)])
            .chain(std::iter::once(&exit))
            .map(|id| edge_ordinal(&self.revision, &edge_key(id)).expect("published lane"))
            .collect()
    }

    fn record(&self, from: &str, to: &str) -> serde_json::Value {
        serde_json::to_value(&self.artifacts.junction_regeneration[self.id(from, to)]).unwrap()
    }

    /// 一条机动的入口车道、连接和出口车道在制品里的限速。连接被内部机动门分成几段时逐段给出。
    fn limits_mm_s(&self, from: &str, to: &str) -> Vec<u32> {
        let traffic = self.revision.traffic();
        let limits = traffic.lane_speed_limits_millimetres_per_second();
        (self.route(from, to).iter())
            .map(|lane| limits[lane.index()])
            .collect()
    }

    fn zone_count(&self) -> u32 {
        self.revision
            .traffic()
            .entity_counts()
            .count(EntityKind::ConflictZone)
    }

    /// `turns` 给出全部机动的进出车道，用来把对方换回名字。
    fn gates(&self, turns: &[Turn], index: usize) -> Gates {
        let traffic = self.revision.traffic();
        let conflict = self.revision.conflict();
        let routes: Vec<_> = turns
            .iter()
            .map(|turn| self.route(turn.from, turn.to))
            .collect();
        let count = |kind| traffic.entity_counts().count(kind);
        let owner = |path| {
            let edges = traffic.maneuvers().maneuver_path(path).unwrap().edges();
            routes.iter().position(|route| route == edges).unwrap()
        };
        let mut declared: Vec<_> = (0..count(EntityKind::ManeuverGate))
            .map(|gate| {
                traffic
                    .relations()
                    .maneuver_gate(ManeuverGateOrdinal::from_raw(gate))
                    .unwrap()
            })
            .filter(|gate| owner(gate.path()) == index)
            .map(|gate| gate.transition_index())
            .collect();
        declared.sort_unstable();
        let policy = self
            .revision
            .policy()
            .policy(laneflow_static_contract::RightOfWayPolicySetOrdinal::from_raw(0));
        let mut zones = BTreeMap::new();
        for zone in 0..self.zone_count() {
            let zone = ConflictZoneOrdinal::from_raw(zone);
            let streams = conflict.conflict_zone(zone).unwrap().participant_streams();
            let owners: Vec<_> = streams
                .iter()
                .map(|&stream| owner(conflict.participant_stream(stream).unwrap().maneuver_path()))
                .collect();
            let Some(side) = owners.iter().position(|&owner| owner == index) else {
                continue;
            };
            let stream: ParticipantStreamOrdinal = streams[side];
            let (row, passage) = conflict
                .participant_stream(stream)
                .unwrap()
                .passages()
                .iter()
                .enumerate()
                .find(|(_, passage)| passage.conflict_zone() == zone)
                .unwrap();
            let gate = traffic
                .relations()
                .maneuver_gate(passage.admission_gate())
                .unwrap();
            let policy = policy.unwrap();
            let rules = policy.stream_classes(stream);
            assert_eq!(rules.len(), count(EntityKind::ParticipantClass) as usize);
            let yields_for = |class| {
                policy
                    .yield_targets(stream, class, row as u32)
                    .is_some_and(|(_, targets)| {
                        targets
                            .iter()
                            .any(|target| target.stream() == streams[1 - side])
                    })
            };
            let yields = yields_for(rules.first().unwrap().class());
            assert!(rules.iter().all(|rule| yields_for(rule.class()) == yields));
            let other = &turns[owners[1 - side]];
            zones.insert(
                format!("{}-{}", other.from, other.to),
                (gate.transition_index(), yields),
            );
        }
        Gates { declared, zones }
    }
}

fn zones(rows: &[(&str, u32, bool)]) -> BTreeMap<String, (u32, bool)> {
    rows.iter()
        .map(|&(other, gate, yields)| (other.to_owned(), (gate, yields)))
        .collect()
}

#[test]
fn a_yield_without_interior_waiting_binds_both_sides_at_the_entry_stop() {
    let turns = [turn("Wi", "Eo", &[1]), turn("Ni", "So", &[])];
    let network = standard(&["Wi", "Eo", "Ni", "So"], &turns);
    let converted = convert(&network).unwrap();
    assert_eq!(
        converted.gates(&turns, 0),
        Gates {
            declared: vec![0],
            zones: zones(&[("Ni-So", 0, true)])
        }
    );
    assert_eq!(
        converted.gates(&turns, 1),
        Gates {
            declared: vec![0],
            zones: zones(&[("Wi-Eo", 0, false)])
        }
    );
    let record = converted.record("Wi", "Eo");
    assert!(record.get("interiorGate").is_none(), "{record}");
    assert!(record.get("removedSourceYields").is_none(), "{record}");

    // 间隙参数没有缺省值。
    let error = convert_with(&network, None)
        .err()
        .expect("no gap parameters");
    assert_eq!(error.rejection().0, RejectionCode::SourceYieldWithoutPlan);
}

/// 左转在路口内等候对向直行。横穿的直行让这两条机动，来源要求左转等它清空，但不要求让它。
const LEFT_TURN: [Turn; 3] = [
    waiting("Si", "Wo", &[1], &[2]),
    turn("Ni", "So", &[]),
    turn("Wi", "Eo", &[0, 1]),
];

#[test]
fn an_interior_waiting_maneuver_binds_every_relation_to_its_interior_gate() {
    let network = standard(&["Si", "Wo", "Ni", "So", "Wi", "Eo"], &LEFT_TURN);
    let converted = convert(&network).unwrap();
    assert_eq!(
        converted.gates(&LEFT_TURN, 0),
        Gates {
            declared: vec![1],
            zones: zones(&[("Ni-So", 1, true), ("Wi-Eo", 1, false)])
        }
    );
    assert_eq!(
        converted.gates(&LEFT_TURN, 2).zones,
        zones(&[("Ni-So", 0, true), ("Si-Wo", 0, true)])
    );
    let record = converted.record("Si", "Wo");
    assert_eq!(record["connectors"].as_array().unwrap().len(), 2);
    // 来源等候点在内部车道中点。
    assert_eq!(
        record["interiorGate"]["sourceWaitingPointMm"],
        (length(&[[LANE, -HALF], [-HALF, LANE]]) * 500.0).round() as u32
    );
    let gate = record["interiorGate"]["distanceMm"].as_u64().unwrap();
    // 横穿的直行占到离入口约 9.35 m 处，等候位置须早于它。
    assert!((1..9_350).contains(&gate), "{gate}");
}

#[test]
fn a_connection_is_limited_to_the_speed_its_sharpest_turn_allows() {
    let network = standard(&["Si", "Wo", "Ni", "So", "Wi", "Eo"], &LEFT_TURN);
    let converted = convert(&network).unwrap();
    // 车道都限速 8 m/s。左转按最小半径降速，内部机动门分成的两段相同；直行不降。
    let radius_mm = converted.record("Si", "Wo")["minRadiusMm"]
        .as_u64()
        .unwrap();
    let highest = (5.5 * radius_mm as f64 * 1_000.0).sqrt();
    let limits = converted.limits_mm_s("Si", "Wo");
    let limit = limits[1];
    assert_eq!(limits, [8_000, limit, limit, 8_000]);
    assert!(limit < 8_000, "{limit}");
    assert!(
        (f64::from(limit) - highest).abs() <= 1.0,
        "{limit} {highest}"
    );
    for (from, to) in [("Ni", "So"), ("Wi", "Eo")] {
        assert_eq!(converted.limits_mm_s(from, to), [8_000; 3]);
    }
}

#[test]
fn an_occupied_maneuver_without_any_relation_is_rejected() {
    // 横穿的直行与左转之间，请求矩阵没有给出先后，两条连接又相距够远，不会补占用互斥。
    let turns = [
        waiting("Si", "Wo", &[1], &[2]),
        turn("Ni", "So", &[]),
        turn("Ei", "No", &[]),
    ];
    let error = rejection(&standard(&["Si", "Wo", "Ni", "So", "Ei", "No"], &turns));
    assert_eq!(
        error.model_fault().map(|(fault, _)| fault),
        Some(ModelFault::ContinuationOccupiedUnprotected),
        "{error}"
    );
    let (code, subjects) = error.rejection();
    assert_eq!(code, RejectionCode::SourceContinuation);
    assert_eq!(subjects.len(), 2, "{subjects:?}");
}

#[test]
fn a_yield_to_a_maneuver_that_never_touches_is_removed_and_recorded() {
    // 左转让对向直行，来源还要求它让右转。右转全程离左转够远。
    let turns = [
        waiting("Si", "Wo", &[1, 2], &[]),
        turn("Ni", "So", &[]),
        turn("Ei", "No", &[]),
    ];
    let converted = convert(&standard(&["Si", "Wo", "Ni", "So", "Ei", "No"], &turns)).unwrap();
    assert_eq!(
        converted.gates(&turns, 0),
        Gates {
            declared: vec![1],
            zones: zones(&[("Ni-So", 1, true)])
        }
    );
    assert_eq!(
        converted.gates(&turns, 2),
        Gates {
            declared: vec![],
            zones: BTreeMap::new()
        }
    );
    let record = converted.record("Si", "Wo");
    let [removed] = record["removedSourceYields"].as_array().unwrap().as_slice() else {
        panic!("one removed yield in {record}");
    };
    assert_eq!(removed["yieldTo"], converted.id("Ei", "No"));
    // 证明覆盖两侧的进出车道，不只路口内的部分。
    for length in removed["separatedOverMm"].as_array().unwrap() {
        assert!(length.as_u64().unwrap() > (2.0 * ARM * 1_000.0) as u64);
    }

    // 唯一的让行也不接触时，不设任何门和冲突区。
    let turns = [turn("Si", "Wo", &[1]), turn("Ei", "No", &[])];
    let converted = convert(&standard(&["Si", "Wo", "Ei", "No"], &turns)).unwrap();
    assert_eq!(converted.zone_count(), 0);
    assert_eq!(converted.gates(&turns, 0).declared, [0_u32; 0]);
    assert_eq!(
        converted.record("Si", "Wo")["removedSourceYields"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_maneuver_that_only_waits_for_others_to_clear_still_waits_inside() {
    // 左转对右转的让行不接触，予以移除。横穿的直行让左转，来源仍要求左转在内部等它清空。
    let turns = [
        waiting("Si", "Wo", &[1], &[2]),
        turn("Ei", "No", &[]),
        turn("Wi", "Eo", &[0]),
    ];
    let converted = convert(&standard(&["Si", "Wo", "Ei", "No", "Wi", "Eo"], &turns)).unwrap();
    assert_eq!(
        converted.gates(&turns, 0),
        Gates {
            declared: vec![1],
            zones: zones(&[("Wi-Eo", 1, false)])
        }
    );
    let record = converted.record("Si", "Wo");
    assert!(record["interiorGate"]["distanceMm"].is_u64(), "{record}");
    assert_eq!(record["removedSourceYields"].as_array().unwrap().len(), 1);
}

/// 右转并入直行的出口车道。
const MERGE: [Turn; 2] = [turn("Si", "Eo", &[1]), turn("Wi", "Eo", &[])];

#[test]
fn ordinary_merge_hands_off_to_following_at_the_exit_start() {
    let converted = convert(&standard(&["Si", "Eo", "Wi"], &MERGE)).unwrap();
    assert_eq!(converted.zone_count(), 1);
    let conflict = converted.revision.conflict();
    let zone = ConflictZoneOrdinal::from_raw(0);
    for &stream in conflict.conflict_zone(zone).unwrap().participant_streams() {
        let view = conflict.participant_stream(stream).unwrap();
        // 机动依次是入口车道、一段连接和出口车道，出口车道从边界 2 开始。
        assert_eq!(
            view.passages()[0].exit(),
            ConflictPathAnchor::EdgeBoundary(2)
        );
    }
}

#[test]
fn shared_exit_returning_across_the_junction_keeps_the_second_contact_protected() {
    // 从东出口绕回，在 (-4.5, -1.75) 与西向东的直行连接相交。前车与后车后轴
    // 可以重合，此时沿路线仍相距 200 m 以上，跟车约束排除不了这次接触。
    let mut east = lane("Eo");
    let radius = 30.;
    let x = 50.;
    east.shape = vec![[HALF, -LANE], [x, -LANE]];
    for i in 1..=60 {
        let t = (f64::from(i) * 3.).to_radians();
        east.shape.push([
            x + radius * libm::sin(t),
            -LANE + radius * (1. - libm::cos(t)),
        ]);
    }
    east.shape.push([radius - 4.5, 2. * radius - LANE]);
    for i in 1..=30 {
        let t = (f64::from(i) * 3.).to_radians();
        east.shape.push([
            radius * (1. - libm::sin(t)) - 4.5,
            radius - LANE + radius * libm::cos(t),
        ]);
    }
    east.shape.push([-4.5, -20.]);
    let profiles = VehicleProfiles::engineered_fixture().unwrap();
    let converted = convert_profiles(
        &network(&[lane("Si"), east, lane("Wi")], &MERGE),
        Some(GapAcceptance::UrbanConservativeV1),
        profiles.rows(),
    )
    .unwrap();
    let route = converted.route("Si", "Eo");
    let traffic = converted.revision.traffic();
    let exit_length = traffic.lane_lengths_millimetres()[route[2].index()];
    // 交点在末端之前 18.25 m，取 passenger5 后悬。车尾恰到通行段终点即已清空。
    let rear_at_contact = exit_length - 18_250 - 2_015;
    assert!(rear_at_contact > 200_000);
    let conflict = converted.revision.conflict();
    let zone = conflict
        .conflict_zone(ConflictZoneOrdinal::from_raw(0))
        .unwrap();
    assert_eq!(converted.zone_count(), 1);
    let stream = zone
        .participant_streams()
        .iter()
        .map(|&s| conflict.participant_stream(s).unwrap())
        .find(|s| {
            traffic
                .maneuvers()
                .maneuver_path(s.maneuver_path())
                .unwrap()
                .edges()
                == route
        })
        .unwrap();
    assert!(matches!(stream.passages()[0].exit(),
        ConflictPathAnchor::Interior { path_edge_index: 2, progress_millimetres }
        if progress_millimetres > rear_at_contact
    ));
}

/// 同一入口车道的左转在路口内等候，右转在入口让行。
const SIBLINGS: [Turn; 4] = [
    waiting("Si", "Wo", &[1, 3], &[]),
    turn("Ni", "So", &[]),
    turn("Si", "Eo", &[3]),
    turn("Wi", "Eo", &[1]),
];

#[test]
fn a_sibling_entry_gate_is_shared_without_passages_for_the_waiting_maneuver() {
    let network = standard(&["Si", "Wo", "Ni", "So", "Eo", "Wi"], &SIBLINGS);
    let converted = convert(&network).unwrap();
    assert_eq!(
        converted.gates(&SIBLINGS, 0),
        Gates {
            declared: vec![0, 1],
            zones: zones(&[("Ni-So", 1, true), ("Wi-Eo", 1, true)])
        }
    );
    assert_eq!(
        converted.gates(&SIBLINGS, 2),
        Gates {
            declared: vec![0],
            zones: zones(&[("Wi-Eo", 0, true)])
        }
    );

    // 直行改为让左转时，右转等直行，直行等排在右转后面的左转，三辆车互相等待。
    let turns = [
        waiting("Si", "Wo", &[1], &[]),
        turn("Ni", "So", &[]),
        turn("Si", "Eo", &[3]),
        turn("Wi", "Eo", &[0, 1]),
    ];
    let converted = convert(&standard(&["Si", "Wo", "Ni", "So", "Eo", "Wi"], &turns)).unwrap();
    for speed_mm_s in [0, 3_000] {
        let queue = STOP_MM - u32::from(speed_mm_s > 0) * 4_000;
        assert_all_finish(
            &converted,
            &turns,
            &[
                (2, queue, speed_mm_s),
                (0, behind(queue), speed_mm_s),
                (3, queue, speed_mm_s),
            ],
        );
    }
}

/// 两条平行的直行。`exit` 是各自出口车道的后续折线。
fn parallel(entry_gap: f64, exits: [Vec<Point>; 2]) -> Vec<Lane> {
    let far = HALF + ARM;
    let entry = |y: f64| vec![[-far, y], [-HALF, y]];
    let [first, second] = exits;
    vec![
        Lane {
            id: "Ai",
            entry: true,
            shape: entry(0.0),
        },
        Lane {
            id: "Bi",
            entry: true,
            shape: entry(entry_gap),
        },
        Lane {
            id: "Ao",
            entry: false,
            shape: first,
        },
        Lane {
            id: "Bo",
            entry: false,
            shape: second,
        },
    ]
}

#[test]
fn contact_only_outside_the_junction_is_not_removed() {
    // 路口内相距 6 m，出口车道 20 m 以后靠到 1.5 m。
    let lanes = parallel(
        6.0,
        [
            vec![[HALF, 0.0], [HALF + 60.0, 0.0]],
            vec![[HALF, 6.0], [HALF + 20.0, 6.0], [HALF + 60.0, 1.5]],
        ],
    );
    let turns = [turn("Ai", "Ao", &[1]), turn("Bi", "Bo", &[])];
    let error = rejection(&network(&lanes, &turns));
    assert_eq!(
        error.check_fault().map(|(fault, _)| fault),
        Some(CheckFault::ContactOutsideJunction),
        "{error}"
    );
    let (code, subjects) = error.rejection();
    assert_eq!(code, RejectionCode::ConflictPassage);
    assert_eq!(subjects.len(), 2);
}

#[test]
fn gate_storage_accepts_a_vehicle_exactly_between_the_lane_start_and_the_gate() {
    let turns = [turn("Wi", "Eo", &[1]), turn("Ni", "So", &[])];
    let profiles = VehicleProfiles::engineered_fixture().unwrap();
    for (count, length, signal) in [(1, 5_000_u32, false), (6, 7_000, false), (6, 7_000, true)] {
        for available in [length - 1, length, length + 1] {
            let mut lanes = [lane("Wi"), lane("Eo"), lane("Ni"), lane("So")];
            let far = HALF + f64::from(available) / 1_000.;
            let (junction, index) = if signal {
                // 分相放行只保留占用互斥。原本无需等候的被让方也要核对储车。
                lanes[2].shape[0] = [-LANE, far];
                let phases = [(20, "Gr"), (3, "yr"), (20, "rG"), (3, "ry")];
                (signalled_network(&lanes, &turns, &phases), 1)
            } else {
                lanes[0].shape[0] = [-far, -LANE];
                (network(&lanes, &turns), 0)
            };
            let result = convert_profiles(
                &junction,
                Some(GapAcceptance::UrbanConservativeV1),
                &profiles.rows()[..count],
            );
            if available < length {
                let error = result.err().expect("short storage");
                assert_eq!(error.rejection().0, RejectionCode::GateStorage, "{error}");
            } else {
                let converted = result.unwrap();
                let edge = converted.route(turns[index].from, turns[index].to)[0];
                assert_eq!(
                    converted.revision.traffic().lane_lengths_millimetres()[edge.index()],
                    available
                );
            }
        }
    }
}

#[test]
fn places_that_cannot_hold_a_vehicle_are_rejected_with_stable_codes() {
    let shortened = |ids: &[&'static str], short: &str| -> Vec<Lane> {
        ids.iter()
            .map(|&id| {
                let mut lane = lane(id);
                if id == short {
                    // 只留靠路口的 4 m，短于 5 m 的车辆。
                    let far = usize::from(!lane.entry);
                    let near = lane.shape[1 - far];
                    lane.shape[far] = [0, 1]
                        .map(|axis| near[axis] + (lane.shape[far][axis] - near[axis]) * 4.0 / ARM);
                }
                lane
            })
            .collect()
    };
    let turns = [turn("Wi", "Eo", &[1]), turn("Ni", "So", &[])];
    let error = rejection(&network(
        &shortened(&["Wi", "Eo", "Ni", "So"], "Wi"),
        &turns,
    ));
    assert_eq!(error.rejection().0, RejectionCode::GateStorage, "{error}");

    let error = rejection(&network(&shortened(&["Si", "Eo", "Wi"], "Eo"), &MERGE));
    assert_eq!(
        error.check_fault().map(|(fault, _)| fault),
        Some(CheckFault::PassageExitRoomShort),
        "{error}"
    );
    assert_eq!(error.rejection().0, RejectionCode::ConflictPassage);
}

#[test]
fn a_straight_gives_up_its_wider_radius_when_the_junction_would_not_convert() {
    // 直行在路口中央偏转 25°。限速 20 m/s 时要约 73 m 的半径，两端各须占用约 5 m 的车道。
    let (cos, sin) = (
        libm::cos(25.0_f64.to_radians()),
        libm::sin(25.0_f64.to_radians()),
    );
    let along = |metres: f64| [metres * cos, metres * sin - LANE];
    let convert_entry = |metres: f64, speed: &str| {
        let mut entry = lane("Wi");
        entry.shape[0] = [-HALF - metres, -LANE];
        let exit = Lane {
            id: "Xo",
            entry: false,
            shape: vec![along(HALF), along(HALF + ARM)],
        };
        let lanes = [entry, exit, lane("Ni"), lane("So")];
        let mut network = network(&lanes, &[turn("Wi", "Xo", &[1]), turn("Ni", "So", &[])]);
        for lane in &mut network.lanes {
            lane.speed = speed.parse().unwrap();
        }
        let converted = convert(&network).unwrap();
        let limits = converted.limits_mm_s("Wi", "Xo");
        (converted.record("Wi", "Xo"), limits)
    };
    // 达到目标的直行与两端车道限速相同，来源限速不是整毫米每秒、发布时取整的也一样。
    for (speed, published) in [("20", 20_000), ("20.0004", 20_000), ("20.0006", 20_001)] {
        let (long, limits) = convert_entry(ARM, speed);
        assert_eq!(long.get("turnTargets"), None, "{long}");
        assert!(long["minRadiusMm"].as_u64().unwrap() >= 72_000, "{long}");
        assert_eq!(limits, [published; 3], "{speed}");
    }
    // 入口车道只有 5.6 m，再占用就停不下 5 m 的让行车辆，改按 6 m 的目标规划，限速随半径降低。
    let (short, limits) = convert_entry(5.6, "20");
    assert_eq!(short["turnTargets"], true, "{short}");
    assert!(short["minRadiusMm"].as_u64().unwrap() < 12_000, "{short}");
    assert!((5_744..8_124).contains(&limits[1]), "{limits:?}");
}

#[test]
fn a_straight_gives_up_its_wider_radius_when_the_next_junction_would_not_convert() {
    // 上游路口 J 的直行偏转 25°，驶出车道 `Mid` 只有 5.6 m，另一端是下游路口 K 的入口。直行多占
    // `Mid` 以后，K 的停止线前停不下 5 m 的让行车辆；报错只指出 K 的机动，它自己不占用 `Mid`。
    let (cos, sin) = (
        libm::cos(25.0_f64.to_radians()),
        libm::sin(25.0_f64.to_radians()),
    );
    let convert_middle = |metres: f64| {
        let start = [-HALF * cos, -HALF * sin - LANE];
        let upstream = [
            Lane {
                id: "Wi",
                entry: true,
                shape: vec![[start[0] - ARM * cos, start[1] - ARM * sin], start],
            },
            Lane {
                id: "Mid",
                entry: false,
                shape: vec![[HALF, -LANE], [HALF + metres, -LANE]],
            },
        ];
        let middle = Lane {
            id: "Mid",
            entry: true,
            shape: vec![[-HALF - metres, -LANE], [-HALF, -LANE]],
        };
        let mut network = network_of(&[
            Site {
                id: "J",
                origin: [0.0; 2],
                lanes: &upstream,
                turns: &[turn("Wi", "Mid", &[])],
                phases: &[],
            },
            Site {
                id: "K",
                origin: [2.0 * HALF + metres, 0.0],
                lanes: &[middle, lane("Eo"), lane("Ni"), lane("So")],
                turns: &[turn("Mid", "Eo", &[1]), turn("Ni", "So", &[])],
                phases: &[],
            },
        ]);
        for lane in &mut network.lanes {
            lane.speed = "20".parse().unwrap();
        }
        convert(&network).unwrap()
    };
    let long = convert_middle(ARM);
    let record = long.record("Wi", "Mid");
    assert_eq!(record.get("turnTargets"), None, "{record}");
    assert!(
        record["minRadiusMm"].as_u64().unwrap() >= 72_000,
        "{record}"
    );
    let short = convert_middle(5.6);
    for (from, to) in [("Wi", "Mid"), ("Mid", "Eo")] {
        let record = short.record(from, to);
        assert_eq!(record["turnTargets"], true, "{record}");
    }
    let record = short.record("Wi", "Mid");
    assert!(record["minRadiusMm"].as_u64().unwrap() < 12_000, "{record}");
}

#[test]
fn positions_before_the_sweep_begins_are_not_taken_as_clear() {
    // 车辆后轴到车头 3.9 m。入口车道更短时，车头在停止线附近的位置没有扫掠过。
    let entry = |keep: f64| {
        let mut entry = lane("Si");
        entry.shape[0] = [LANE, -HALF - keep];
        entry
    };
    let y = -HALF + 0.5;
    let crossing = |keep| {
        // 让行的横穿车紧贴停止线驶过，会碰到停在门前的优先车。
        let lanes = [
            entry(keep),
            lane("No"),
            Lane {
                id: "Bi",
                entry: true,
                shape: vec![[-HALF - ARM, y], [-HALF, y]],
            },
            Lane {
                id: "Bo",
                entry: false,
                shape: vec![[HALF, y], [HALF + ARM, y]],
            },
        ];
        let turns = [turn("Si", "No", &[]), turn("Bi", "Bo", &[0])];
        rejection(&network(&lanes, &turns))
    };
    let error = crossing(3.0);
    assert_eq!(
        error.check_fault().map(|(fault, _)| fault),
        Some(CheckFault::PassageSweepIncomplete),
        "{error}"
    );
    assert_eq!(error.rejection().0, RejectionCode::ConflictPassage);

    // 不接触的证明也要覆盖这些位置，否则不移除让行。
    let lanes = [entry(3.0), lane("Wo"), lane("Ei"), lane("No")];
    let turns = [turn("Si", "Wo", &[1]), turn("Ei", "No", &[])];
    let error = rejection(&network(&lanes, &turns));
    assert_eq!(
        error.check_fault().map(|(fault, _)| fault),
        Some(CheckFault::PassageSweepIncomplete),
        "{error}"
    );
}

/// 两侧各有一条左转和一条直行共用入口车道，左转让对向直行。
fn opposing_left_turns(waits: bool) -> [Turn; 4] {
    let left = |from, to, yields| {
        if waits {
            waiting(from, to, yields, &[])
        } else {
            turn(from, to, yields)
        }
    };
    [
        left("Si", "Wo", &[3]),
        turn("Si", "No", &[]),
        left("Ni", "Eo", &[1]),
        turn("Ni", "So", &[]),
    ]
}

#[test]
fn left_turns_that_hold_up_the_traffic_they_wait_for_all_clear() {
    let ids = ["Si", "Wo", "No", "Ni", "Eo", "So"];
    // 停止线移近路口中央以后，第一辆左转车等候时车尾仍在入口车道上。
    let near: Vec<_> = ids
        .iter()
        .map(|&id| {
            let mut lane = lane(id);
            if lane.entry {
                lane.shape[1][1] /= 2.0;
            }
            lane
        })
        .collect();
    let near_stop_mm = STOP_MM + (HALF * 500.0) as u32;
    let at_entry = opposing_left_turns(false);
    let inside = opposing_left_turns(true);
    // 每侧一辆左转、一辆直行；每侧两辆左转；一侧两辆、一侧一辆；每侧三辆左转，另有直行夹在中间。
    // 标准路口里第一辆左转车能完全驶入，第二辆的车尾仍占着入口车道。
    let queues: [[&[usize]; 2]; 4] = [
        [&[0, 1], &[2, 3]],
        [&[0, 0, 1], &[2, 2, 3]],
        [&[0, 0, 1], &[2, 3]],
        [&[0, 0, 1, 0], &[2, 2, 3, 2]],
    ];
    for (network, turns, stop_mm) in [
        (standard(&ids, &at_entry), &at_entry, STOP_MM),
        (network(&near, &inside), &inside, near_stop_mm),
        (standard(&ids, &inside), &inside, STOP_MM),
    ] {
        let converted = convert(&network).unwrap();
        for queue in queues {
            for speed_mm_s in [0, 3_000] {
                let starts: Vec<_> = queue
                    .into_iter()
                    .flat_map(|side| {
                        let first = stop_mm - u32::from(speed_mm_s > 0) * 4_000;
                        side.iter().scan(first, move |front, &turn| {
                            let start = (turn, *front, speed_mm_s);
                            *front = behind(*front);
                            Some(start)
                        })
                    })
                    .collect();
                assert_all_finish(&converted, turns, &starts);
            }
        }
    }
}

#[test]
fn a_queue_of_left_turns_clears_when_only_one_side_holds_up_its_followers() {
    // 对向没有左转，它的直行车不会被等候的车辆挡住。
    let turns = [
        waiting("Si", "Wo", &[2], &[]),
        turn("Si", "No", &[]),
        turn("Ni", "So", &[]),
    ];
    let converted = convert(&standard(&["Si", "Wo", "No", "Ni", "So"], &turns)).unwrap();
    let gate = STOP_MM
        + converted.record("Si", "Wo")["interiorGate"]["distanceMm"]
            .as_u64()
            .unwrap() as u32;
    let routes: Vec<_> = turns
        .iter()
        .map(|turn| converted.route(turn.from, turn.to))
        .collect();
    // 两辆左转车和一辆直行车排在一侧，对向是四辆直行车。
    let starts: Vec<_> = [
        (0, 36_000),
        (0, 28_000),
        (1, 20_000),
        (2, 36_000),
        (2, 28_000),
        (2, 20_000),
        (2, 12_000),
    ]
    .into_iter()
    .map(|(turn, front_mm)| Start {
        route: &routes[turn],
        front_mm,
        speed_mm_s: 3_000,
    })
    .collect();
    let seen = drive(&converted, &starts, 600);
    // 第一辆左转车停在门前时，第二辆的车尾占着入口车道，直行车被挡住。
    assert!(
        seen.iter().any(|tick| {
            tick[0].front_mm == gate
                && tick[..3].iter().all(|vehicle| vehicle.speed_mm_s == 0)
                && (STOP_MM + 1..STOP_MM + VEHICLE_MM).contains(&tick[1].front_mm)
        }),
        "{gate}"
    );
    assert!(
        seen.last().unwrap().iter().all(|vehicle| vehicle.completed),
        "{:?}",
        seen.last()
    );
}

#[test]
fn a_cycle_that_a_removed_yield_breaks_is_not_a_cycle() {
    // 来源的三条让行首尾相接，最后一对平行、全程不接触。移除它以后不再成环。
    let turns = [
        turn("Si", "No", &[1]),
        turn("Ei", "Wo", &[2]),
        turn("Ni", "So", &[0]),
    ];
    let converted = convert(&standard(&["Si", "No", "Ei", "Wo", "Ni", "So"], &turns)).unwrap();
    assert_eq!(converted.zone_count(), 2);
    assert_eq!(
        converted.record("Ni", "So")["removedSourceYields"][0]["yieldTo"],
        converted.id("Si", "No")
    );
}

#[test]
fn cyclic_yields_are_rejected() {
    let turns = [
        turn("Si", "No", &[1]),
        turn("Ei", "Wo", &[2]),
        turn("Ni", "So", &[3]),
        turn("Wi", "Eo", &[0]),
    ];
    let error = rejection(&standard(
        &["Si", "No", "Ei", "Wo", "Ni", "So", "Wi", "Eo"],
        &turns,
    ));
    assert_eq!(
        error.model_fault().map(|(fault, _)| fault),
        Some(ModelFault::YieldObligationsCyclic),
        "{error}"
    );
}

/// 正式运行时里的一辆车：路线、车头的初始里程和速度。
struct Start<'a> {
    route: &'a [LaneEdgeOrdinal],
    front_mm: u32,
    speed_mm_s: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Seen {
    front_mm: u32,
    speed_mm_s: u32,
    completed: bool,
}

/// 逐步推进，返回每一步各车的状态。里程从各自路线的起点算起。
fn drive(converted: &Converted, starts: &[Start<'_>], ticks: usize) -> Vec<Vec<Seen>> {
    use laneflow_runtime::{
        PolicyPin, RouteRegisterInput, TickInput, VehicleSpawnInput, VehicleStatus,
        WorldConfigInput, WorldPolicySelection,
    };
    use laneflow_static_contract::VehicleProfileOrdinal;

    let lengths = converted.revision.traffic().lane_lengths_millimetres();
    let stations = |route: &[LaneEdgeOrdinal]| {
        let mut end = 0;
        let mut stations = vec![0];
        for edge in route {
            end += lengths[edge.index()];
            stations.push(end);
        }
        stations
    };
    let mut world = crate::audit::world::install(
        &converted.revision,
        crate::output::emit::test_profiles(&converted.artifacts.profiles_lfps),
        WorldPolicySelection::Pinned(PolicyPin {
            policy: crate::output::emit::published_policy_id(),
        }),
        WorldConfigInput {
            vehicle_capacity: 16,
            route_capacity: 16,
            route_edge_occurrence_capacity: 256,
            route_conflict_occurrence_capacity: 128,
            fixed_delta_time_ms: 100,
        },
    )
    .unwrap();
    let vehicles: Vec<_> = starts
        .iter()
        .map(|start| {
            let stations = stations(start.route);
            let edge = stations.partition_point(|&at| at <= start.front_mm) - 1;
            let route = world
                .register_route(RouteRegisterInput::new(start.route.to_vec()))
                .unwrap();
            let vehicle = world
                .spawn_vehicle(
                    VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(0),
                        route,
                        edge as u32,
                        start.front_mm - stations[edge],
                        start.speed_mm_s,
                    )
                    .with_open_entrance(),
                )
                .unwrap();
            (vehicle, stations)
        })
        .collect();
    (0..ticks)
        .map(|_| {
            world.step(TickInput::new(100)).unwrap();
            vehicles
                .iter()
                .map(|(vehicle, stations)| {
                    let view = world.vehicle(*vehicle).unwrap();
                    Seen {
                        front_mm: stations[view.route_edge_index() as usize] + view.progress_mm(),
                        speed_mm_s: view.speed_mm_s(),
                        completed: view.status() == VehicleStatus::Completed,
                    }
                })
                .collect()
        })
        .collect()
}

const VEHICLE_MM: u32 = 5_000;
const MIN_GAP_MM: i64 = 1_500;
const STOP_MM: u32 = 40_000;

/// 跟在车头位于 `front_mm` 的车后面、留出最小间距再多一些时的车头里程。
const fn behind(front_mm: u32) -> u32 {
    front_mm - VEHICLE_MM - MIN_GAP_MM as u32 - 500
}

/// 从给定位置出发的车辆两分钟内全部驶出路线。每辆车依次是机动、车头里程和速度。
fn assert_all_finish(converted: &Converted, turns: &[Turn], starts: &[(usize, u32, u32)]) {
    let routes: Vec<_> = turns
        .iter()
        .map(|turn| converted.route(turn.from, turn.to))
        .collect();
    let cars: Vec<_> = starts
        .iter()
        .map(|&(turn, front_mm, speed_mm_s)| Start {
            route: &routes[turn],
            front_mm,
            speed_mm_s,
        })
        .collect();
    let seen = drive(converted, &cars, 1_200);
    let last = seen.last().unwrap();
    assert!(
        last.iter().all(|vehicle| vehicle.completed),
        "{starts:?}: {last:?}"
    );
}

/// 左转在路口内等候在停止线后 `offset` 米处横穿的来车，同车道的右转带来入口门。左转连接的首弦
/// 长约 3.58 m，其后各弦约 150 mm。
fn waiting_before_a_crossing(offset: f64) -> ([Turn; 3], Converted) {
    let y = -HALF + offset;
    let mut lanes = ["Si", "Wo", "Eo"].map(lane).into_iter().collect::<Vec<_>>();
    lanes.push(Lane {
        id: "Bi",
        entry: true,
        shape: vec![[-HALF - ARM, y], [-HALF, y]],
    });
    lanes.push(Lane {
        id: "Bo",
        entry: false,
        shape: vec![[HALF, y], [HALF + ARM, y]],
    });
    let turns = [
        waiting("Si", "Wo", &[1], &[]),
        turn("Bi", "Bo", &[]),
        turn("Si", "Eo", &[1]),
    ];
    let converted = convert(&network(&lanes, &turns)).unwrap();
    (turns, converted)
}

#[test]
fn a_waiting_vehicle_stands_inside_the_junction_with_its_tail_over_the_entry_gate() {
    // 等候时车尾还压着右转带来的入口门。
    let (turns, converted) = waiting_before_a_crossing(5.0);
    assert_waits_inside(&turns, &converted);
}

#[test]
fn a_gate_is_inserted_into_a_long_first_chord() {
    // 来车离停止线更近，最早可能的接触落在首弦内，前面没有规范点。
    let (turns, converted) = waiting_before_a_crossing(4.0);
    assert_waits_inside(&turns, &converted);
    let distance = converted.record("Si", "Wo")["interiorGate"]["distanceMm"]
        .as_u64()
        .unwrap() as u32;
    // 来车的车身从 3.1 m 处开始，门在它前面几毫米。
    assert!((3_080..3_100).contains(&distance), "{distance}");

    // 与门落在规范点上的连接相比，只多出插入的一点，它在首弦上。
    let points = |converted: &Converted| {
        let poses = converted.revision.spatial().unwrap().lane_pose().unwrap();
        let [_, before, after, _] = converted.route("Si", "Wo")[..] else {
            panic!("connector split once");
        };
        let [before, after] = [before, after].map(|edge| {
            let points = poses.lane_geometry(edge).unwrap().points();
            points.iter().map(|p| [p.x, p.y, p.z]).collect::<Vec<_>>()
        });
        assert_eq!(before.last(), after.first());
        [before, after[1..].to_vec()].concat()
    };
    let mut inserted = points(&converted);
    let point = inserted.remove(1);
    assert_eq!(inserted, points(&waiting_before_a_crossing(5.0).1));
    assert_eq!([inserted[0][0], inserted[1][0]], [point[0]; 2]);
}

/// 左转的入口方向略微倾斜，路口离原点 8.2 km，这里的发布坐标约每 1 mm 一档。横穿的来车使门插在首弦
/// 的 102 mm 处，插入的点因舍入偏离直弦，前一段的弦向随之略变。右侧相距 `gap` 米另有一条同向直行，
/// 来源要求左转让它。车宽 2.474 m，后悬取得很短，转弯时车尾几乎不外摆。
fn gate_inserted_beside_a_parallel_lane(gap: f64) -> Result<Converted> {
    let far = HALF + ARM;
    let along = |x: f64, y: f64| [x + 0.005 * (y + HALF), y];
    let y = -HALF + 1.414;
    let shaped = |id, entry, shape: [Point; 2]| Lane {
        id,
        entry,
        shape: shape.to_vec(),
    };
    let lanes = [
        shaped("Si", true, [along(0.0, -far), along(0.0, -HALF)]),
        lane("Wo"),
        shaped("Ri", true, [along(gap, -far), along(gap, -HALF)]),
        shaped("Ro", false, [along(gap, HALF), along(gap, far)]),
        shaped("Bi", true, [[-far, y], [-HALF, y]]),
        shaped("Bo", false, [[HALF, y], [far, y]]),
    ];
    let turns = [
        waiting("Si", "Wo", &[1, 2], &[]),
        turn("Ri", "Ro", &[2]),
        turn("Bi", "Bo", &[]),
    ];
    convert_vehicle(
        &network_at([8_200.0, 0.0], &lanes, &turns, &[]),
        Some(GapAcceptance::UrbanConservativeV1),
        RigidTwoAxleGeometryInput {
            width_m: 2.474,
            rear_overhang_m: 0.3,
            ..VEHICLE
        },
    )
}

#[test]
fn a_removed_yield_is_proved_again_after_the_gate_is_inserted() {
    // 插点之前双方刚好能证明不接触，插点之后不能。
    let error = gate_inserted_beside_a_parallel_lane(2.574)
        .err()
        .expect("the separation is lost");
    assert_eq!(
        error.check_fault().map(|(fault, _)| fault),
        Some(CheckFault::RemovedYieldContact),
        "{error}"
    );
    assert_eq!(error.rejection().0, RejectionCode::ConflictPassage);
    assert_eq!(error.rejection().1.len(), 2);

    // 相距再远一些，插点之后仍不接触，移除有效。
    let converted = gate_inserted_beside_a_parallel_lane(2.7).unwrap();
    let removed = &converted.record("Si", "Wo")["removedSourceYields"];
    assert_eq!(removed.as_array().unwrap().len(), 1);
    assert_eq!(removed[0]["yieldTo"], converted.id("Ri", "Ro"));
    let lengths = converted.revision.traffic().lane_lengths_millimetres();
    let whole = |route: Vec<LaneEdgeOrdinal>| -> u32 {
        route.iter().map(|edge| lengths[edge.index()]).sum()
    };
    assert_eq!(
        removed[0]["separatedOverMm"],
        serde_json::json!([
            whole(converted.route("Si", "Wo")),
            whole(converted.route("Ri", "Ro"))
        ])
    );
}

#[test]
fn an_inserted_gate_is_part_of_the_reported_connector() {
    let converted = gate_inserted_beside_a_parallel_lane(2.7).unwrap();
    let record = converted.record("Si", "Wo");
    // 门到最早接触留出 5 mm 后，恰好等于最短弦长。
    assert_eq!(record["interiorGate"]["distanceMm"], 102);
    let poses = converted.revision.spatial().unwrap().lane_pose().unwrap();
    let points: Vec<_> = converted.route("Si", "Wo")[1..3]
        .iter()
        .map(|&edge| poses.lane_geometry(edge).unwrap().points())
        .collect();
    let mut joined: Vec<_> = points[0]
        .iter()
        .chain(&points[1][1..])
        .map(|p| [f64::from(p.x), f64::from(p.z)])
        .collect();
    let reported = record["publishedLengthM"].as_f64().unwrap();
    assert!((reported - length(&joined)).abs() < 1.0e-9, "{reported}");
    // 插入的点不在原来的直弦上，去掉它以后长度不同。
    joined.remove(1);
    assert!(reported - length(&joined) > 1.0e-7, "{reported}");
}

/// 左转停在内部机动门前等来车驶离，随后各车都走完。
fn assert_waits_inside(turns: &[Turn], converted: &Converted) {
    assert_eq!(converted.gates(turns, 0).declared, [0, 1]);
    let gate = STOP_MM
        + converted.record("Si", "Wo")["interiorGate"]["distanceMm"]
            .as_u64()
            .unwrap() as u32;
    assert!(gate < STOP_MM + VEHICLE_MM, "{gate}");

    let left = converted.route("Si", "Wo");
    let through = converted.route("Bi", "Bo");
    let start = |route, front_mm| Start {
        route,
        front_mm,
        speed_mm_s: 6_000,
    };
    let seen = drive(
        converted,
        &[
            start(&left, 20_000),
            start(&through, 20_000),
            start(&through, 8_000),
        ],
        600,
    );
    // 来车车尾驶离相交处的里程：入口 40 m，加上到左转车身另一侧的距离和车长。
    let cleared = |vehicle: Seen| {
        vehicle.completed || vehicle.front_mm > STOP_MM + 14_000 + 1_000 + VEHICLE_MM
    };
    let waited = seen
        .iter()
        .filter(|tick| {
            let [subject, others @ ..] = tick.as_slice() else {
                unreachable!()
            };
            if !others.iter().all(|&other| cleared(other)) {
                assert!(subject.front_mm <= gate, "{tick:?}");
            }
            subject.speed_mm_s == 0 && (STOP_MM + 1..=gate).contains(&subject.front_mm)
        })
        .count();
    assert!(waited >= 2, "{waited}");
    assert!(
        seen.last().unwrap().iter().all(|vehicle| {
            vehicle.completed || vehicle.front_mm > STOP_MM + 20_000 + VEHICLE_MM
        })
    );
}

#[test]
fn a_merging_vehicle_enters_only_behind_the_vehicle_on_the_exit_lane() {
    // 出口车道加长到 60 m，让行车并入后，前面的直行车还没有驶出路线。
    let lanes = ["Si", "Eo", "Wi"].map(|id| {
        let mut lane = lane(id);
        if id == "Eo" {
            lane.shape[1][0] += 20.0;
        }
        lane
    });
    let converted = convert(&network(&lanes, &MERGE)).unwrap();
    let merging = converted.route("Si", "Eo");
    let through = converted.route("Wi", "Eo");
    let lengths = converted.revision.traffic().lane_lengths_millimetres();
    let exit_at = |route: &[LaneEdgeOrdinal]| -> u32 {
        route[..route.len() - 1]
            .iter()
            .map(|edge| lengths[edge.index()])
            .sum()
    };
    let (merging_exit, through_exit) = (exit_at(&merging), exit_at(&through));
    // 一辆车停在出口车道起点后 6 m，另一辆直行正驶向路口。
    let seen = drive(
        &converted,
        &[
            Start {
                route: &merging,
                front_mm: STOP_MM - 200,
                speed_mm_s: 0,
            },
            Start {
                route: &through,
                front_mm: through_exit + 6_000,
                speed_mm_s: 0,
            },
            Start {
                route: &through,
                front_mm: STOP_MM - 12_000,
                speed_mm_s: 6_000,
            },
        ],
        600,
    );
    let mut waited = 0;
    let mut followed = 0;
    for tick in &seen {
        let [subject, ahead, through] = tick[..] else {
            unreachable!()
        };
        // 按离出口车道起点的里程，比较前车车尾到后车车头的净距。
        let from_exit = |vehicle: Seen, exit: u32| i64::from(vehicle.front_mm) - i64::from(exit);
        let merged = from_exit(subject, merging_exit);
        for leader in [ahead, through] {
            if !leader.completed && !subject.completed && merged > 0 {
                let rear = from_exit(leader, through_exit) - i64::from(VEHICLE_MM);
                assert!(rear - merged >= MIN_GAP_MM, "{tick:?}");
                followed += usize::from(merged >= i64::from(VEHICLE_MM));
            }
        }
        if !through.completed && from_exit(through, through_exit) < i64::from(VEHICLE_MM) {
            assert!(subject.front_mm <= STOP_MM, "{tick:?}");
            waited += usize::from(subject.speed_mm_s == 0);
        }
    }
    assert!(waited >= 2, "{waited}");
    // 让行车完全驶入出口车道后，前车仍在同一条车道上，间距至少比较过几拍。
    assert!(followed >= 2, "{followed}");
    assert!(
        seen.last().unwrap().iter().all(|vehicle| vehicle.completed),
        "{:?}",
        seen.last()
    );
}
