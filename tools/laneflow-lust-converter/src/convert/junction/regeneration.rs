//! 从同一个来源路口取得整组内连接再生成的输入。

mod planner;
mod stations;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::{
    Error, ModelFault, Result,
    output::{
        clearance::Extent,
        emit::junction_regeneration::{JunctionReplacement, ReadbackFindings},
        model::{ManeuverPath, Movement},
    },
    sumo::{SUMO_ID_PREFIX, SumoLane, SumoNetwork, net::SumoJunction},
};

use super::{NormalizedTopology, RequestBindings, requests::RequestBinding};
use planner::Planner;
pub(crate) use planner::{CandidateCounts, MissingConnection, PlannedShape, SurveyedPlan};

pub(crate) struct JunctionInput<'a> {
    /// 按来源环顺序投影到与车道一致的规范坐标。
    pub contour: Vec<[f64; 3]>,
    #[cfg(test)]
    pub approaches: Vec<&'a SumoLane>,
    pub maneuvers: Vec<ManeuverInput<'a>>,
    fixed_departures: BTreeSet<String>,
    source_windows: BTreeMap<String, [f64; 2]>,
    /// 停止线须后移的入口车道和距离，单位毫米。
    setbacks: BTreeMap<String, u32>,
    /// 直行也按转弯的目标半径规划。
    turn_targets: bool,
}

/// 各条机动所取得连接的形状，或者没有取得连接的原因。
type SurveyedRows<'p> = BTreeMap<&'p str, std::result::Result<PlannedShape, MissingConnection>>;

pub(crate) struct ManeuverInput<'a> {
    pub movement: &'a Movement,
    pub path: &'a ManeuverPath,
    pub entry: &'a SumoLane,
    pub exit: &'a SumoLane,
    pub request: Option<&'a RequestBinding>,
}

/// 规划所需的整网来源资料。
pub(super) struct PlanningSource<'a> {
    network: &'a SumoNetwork,
    direction: laneflow_compiler::GeometryDirectionProfile,
    /// 各车道上须保留的到达站位，来源毫米。
    arrival_sites: &'a BTreeMap<String, BTreeSet<u32>>,
    external: Vec<ExternalLane>,
    motorways: HashSet<&'a str>,
}

/// 路口外的一条来源车道。
struct ExternalLane {
    id: String,
    points: Vec<[f64; 3]>,
    /// 上一次读回发现有连接新靠近它时，它在制品中的中心线。
    published: Option<Vec<[f64; 3]>>,
    extent: Extent,
}

impl<'a> PlanningSource<'a> {
    /// # Errors
    /// 来源坐标不能换算时返回错误。
    pub(super) fn new(
        network: &'a SumoNetwork,
        direction: laneflow_compiler::GeometryDirectionProfile,
        arrival_sites: &'a BTreeMap<String, BTreeSet<u32>>,
    ) -> Result<Self> {
        let mut external = Vec::new();
        for lane in network.lanes.iter().filter(|lane| !lane.function_internal) {
            let points = canonical_points(network, lane)?;
            external.push(ExternalLane {
                id: lane.id.clone(),
                extent: Extent::of(&points),
                points,
                published: None,
            });
        }
        Ok(Self {
            network,
            direction,
            arrival_sites,
            external,
            motorways: network
                .edges
                .iter()
                .filter(|edge| {
                    edge.road_type
                        .as_deref()
                        .is_some_and(|kind| kind.starts_with("highway.motorway"))
                })
                .map(|edge| edge.id.as_str())
                .collect(),
        })
    }
}

impl PlanningSource<'_> {
    /// 读回过的外部车道另按它们在制品中的中心线核对。
    pub(super) fn with_readback(mut self, findings: &ReadbackFindings) -> Self {
        for lane in &mut self.external {
            if let Some(points) = findings.near_lane(&format!("{SUMO_ID_PREFIX}{}", lane.id)) {
                lane.extent = Extent::of(lane.points.iter().chain(points));
                lane.published = Some(points.to_vec());
            }
        }
        self
    }
}

fn canonical_points(network: &SumoNetwork, lane: &SumoLane) -> Result<Vec<[f64; 3]>> {
    let origin = network.location.canonical_origin()?;
    lane.shape
        .iter()
        .map(|&point| network.location.canonical_point(origin, point))
        .collect()
}

impl<'a> JunctionInput<'a> {
    /// 缺少来源轮廓时返回 `None`，保留轮廓与请求旁证各自的缺失状态。
    pub(crate) fn from_source(
        network: &'a SumoNetwork,
        topology: &'a NormalizedTopology,
        requests: &'a RequestBindings,
        junction: &SumoJunction,
    ) -> Result<Option<Self>> {
        let Some(shape) = junction.shape()? else {
            return Ok(None);
        };
        let origin = network.location.canonical_origin()?;
        let contour = shape
            .into_iter()
            .map(|point| network.location.canonical_point(origin, point))
            .collect::<Result<_>>()?;

        let roads: HashSet<_> = network
            .edges
            .iter()
            .filter(|edge| {
                !edge.function_internal
                    && (edge.from_junction_id.as_deref() == Some(junction.id.as_str())
                        || edge.to_junction_id.as_deref() == Some(junction.id.as_str()))
            })
            .map(|edge| edge.id.as_str())
            .collect();
        let approaches: Vec<_> = network
            .lanes
            .iter()
            .filter(|lane| roads.contains(lane.edge_id.as_str()))
            .collect();
        let lanes_by_id: HashMap<_, _> = approaches
            .iter()
            .map(|&lane| (lane.id.as_str(), lane))
            .collect();
        let junction_id = format!("{SUMO_ID_PREFIX}{}", junction.id);
        let movements: HashMap<_, _> = topology
            .movements
            .iter()
            .filter(|movement| movement.junction_id == junction_id)
            .map(|movement| (movement.id.as_str(), movement))
            .collect();
        let approach = |id: &str| {
            id.strip_prefix(SUMO_ID_PREFIX)
                .and_then(|id| lanes_by_id.get(id).copied())
                .ok_or_else(|| {
                    ModelFault::ApproachLaneUnknown.at(
                        [junction.id.to_string(), id.to_string()],
                        format!(
                            "junction {:?} maneuver references an unknown approach lane {id:?}",
                            junction.id
                        ),
                    )
                })
        };
        let maneuvers = topology
            .maneuver_paths
            .iter()
            .filter_map(|path| {
                movements
                    .get(path.movement_id.as_str())
                    .map(|&movement| (path, movement))
            })
            .map(|(path, movement)| {
                Ok(ManeuverInput {
                    movement,
                    path,
                    entry: approach(&path.entry_edge_id)?,
                    exit: approach(&path.exit_edge_id)?,
                    request: requests.binding(&path.id),
                })
            })
            .collect::<Result<_>>()?;

        Ok(Some(Self {
            contour,
            #[cfg(test)]
            approaches,
            maneuvers,
            fixed_departures: BTreeSet::new(),
            source_windows: BTreeMap::new(),
            setbacks: BTreeMap::new(),
            turn_targets: false,
        }))
    }
}

impl JunctionInput<'_> {
    pub(crate) fn keep_source_departure(&mut self, lane_id: &str) {
        self.fixed_departures.insert(lane_id.to_owned());
    }

    pub(super) fn keep_source_windows(&mut self, extents: &BTreeMap<&str, [f64; 2]>) {
        for maneuver in &self.maneuvers {
            for lane in [&maneuver.path.entry_edge_id, &maneuver.path.exit_edge_id] {
                if let Some(&extent) = extents.get(lane.as_str()) {
                    self.source_windows.insert(lane.clone(), extent);
                }
            }
        }
    }

    /// 按读回的发现后移停止线。
    pub(super) fn set_back_stop_lines(&mut self, findings: &ReadbackFindings) {
        for maneuver in &self.maneuvers {
            let lane = &maneuver.path.entry_edge_id;
            if let Some(&setback) = findings.setbacks().get(lane) {
                self.setbacks.insert(lane.clone(), setback);
            }
        }
    }

    /// 直行也按转弯的目标半径规划。
    pub(super) fn use_turn_targets(&mut self) {
        self.turn_targets = true;
    }

    /// 为显式选择的来源机动计算连接。共享车道在同一方向只取一个接点。
    /// 有限候选失败只表示本轮找不到已核验的连接，不能当成全局无解。
    ///
    /// `surveyed` 是整网核查留下的同一路口的结果，能确定与重新规划相同时直接取用。
    ///
    /// 有停止线须后移时，先照常规划，再从所得的接点起后移，按新的接点重新选取整个路口的连接。
    ///
    /// # Errors
    /// 来源几何无效、停止线移不到位，或有机动没有取得连接时返回错误。
    pub(super) fn plan(
        &self,
        source: &PlanningSource<'_>,
        path_ids: &[&str],
        surveyed: Option<&SurveyedPlan>,
    ) -> Result<Vec<JunctionReplacement>> {
        let mut planner = Planner::new(self, source, path_ids)?;
        let mut plan = surveyed
            .and_then(|surveyed| surveyed.plan_for(&planner))
            .unwrap_or_else(|| planner.plan());
        if !self.setbacks.is_empty() && plan.missing.is_empty() {
            let setbacks = (self.setbacks.iter())
                .map(|(lane, &setback)| (lane.as_str(), setback))
                .collect();
            let moved = planner.set_back(&plan, &setbacks).ok_or_else(|| {
                ModelFault::StopLineSetbackUnavailable.at(
                    setbacks.keys().copied(),
                    format!("no room to set the stop lines back: {setbacks:?} mm"),
                )
            })?;
            plan = planner.plan();
            let entries: HashMap<_, _> = (self.maneuvers.iter())
                .map(|maneuver| (maneuver.path.id.as_str(), maneuver.entry.id.as_str()))
                .collect();
            for replacement in &mut plan.replacements {
                replacement.stop_setback_mm =
                    moved.get(entries[replacement.path_id.as_str()]).copied();
            }
        }
        if plan.missing.is_empty() {
            return Ok(plan.replacements);
        }
        Err(ModelFault::ConnectionsUnqualified
            .because(format!(
                "qualified {}/{} regeneration maneuvers; missing: {:?}",
                plan.replacements.len(),
                path_ids.len(),
                plan.missing,
            ))
            .rejected(
                MissingConnection::shared_code(plan.missing.iter().map(|(_, reason)| reason)),
                plan.missing.iter().map(|row| row.0),
            ))
    }

    /// 供逐条机动的核查使用：取得连接的机动给出连接的形状，其余给出原因。另外返回整个路口的
    /// 规划结果，供逐来源组转换取用。
    ///
    /// # Errors
    /// 来源几何无效时返回错误。
    pub(super) fn survey<'p>(
        &self,
        source: &PlanningSource<'_>,
        path_ids: &[&'p str],
    ) -> Result<(SurveyedRows<'p>, SurveyedPlan)> {
        let (surveyed, plan) = SurveyedPlan::record(&Planner::new(self, source, path_ids)?);
        let mut rows: BTreeMap<_, _> = plan
            .missing
            .into_iter()
            .map(|(path, reason)| (path, Err(reason)))
            .collect();
        for &path in path_ids {
            let found = plan.replacements.iter().zip(&plan.shapes);
            if let Some((_, &shape)) = found.into_iter().find(|(row, _)| row.path_id == path) {
                rows.insert(path, Ok(shape));
            }
        }
        Ok((rows, surveyed))
    }
}

fn invalid_strip(id: &str) -> Error {
    ModelFault::ApproachStripInvalid.at(
        [id.to_string()],
        format!("invalid approach strip for junction regeneration lane {id:?}"),
    )
}

// 名义车道条带的 30 mm 接缝重叠只沿切向，覆盖来源边界的厘米级拼接误差。
fn regeneration_strip(points: &[[f64; 3]], width: f64, entry: bool) -> Option<Vec<[f64; 2]>> {
    if points.len() < 2 || !width.is_finite() || width <= 0.0 {
        return None;
    }
    let mut spine: Vec<_> = points.iter().map(|&[x, _, z]| [x, z]).collect();
    let directions: Vec<_> = spine
        .windows(2)
        .map(|pair| {
            let [x, z] = [pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]];
            let length = libm::hypot(x, z);
            (length.is_finite() && length > 0.0).then_some([x / length, z / length])
        })
        .collect::<Option<_>>()?;
    let last = spine.len() - 1;
    let (join, [x, z], scale) = if entry {
        (last, directions[last - 1], 0.03)
    } else {
        (0, directions[0], -0.03)
    };
    spine[join][0] += x * scale;
    spine[join][1] += z * scale;
    let mut left = Vec::with_capacity(spine.len());
    let mut right = Vec::with_capacity(spine.len());
    for (i, [x, z]) in spine.into_iter().enumerate() {
        let [in_x, in_z] = directions[i.saturating_sub(1)];
        let [out_x, out_z] = directions[i.min(directions.len() - 1)];
        let denominator = 1.0 + in_x * out_x + in_z * out_z;
        if denominator <= 0.0 {
            return None;
        }
        let miter = width * 0.5 / denominator;
        let [dx, dz] = [-miter * (in_z + out_z), miter * (in_x + out_x)];
        left.push([x + dx, z + dz]);
        right.push([x - dx, z - dz]);
    }
    left.extend(right.into_iter().rev());
    Some(left)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Delivery,
        convert::{
            junction::{StubWeldGate, normalize_junctions},
            profiles::VehicleProfiles,
        },
        source::verify::prepare_verified_lust_inputs,
        sumo::parse_sumo_network_xml,
    };
    use laneflow_compiler::GeometryDirectionProfile;

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3"]
    fn lust_158_has_one_input_for_all_eight_source_maneuvers() {
        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        let topology = normalize_junctions(
            &network,
            &StubWeldGate::VerifiedDomain {
                net_digest: source.report_source().net_digest().map(str::to_owned),
            },
        )
        .expect("normalize the source topology");
        let requests = RequestBindings::new(&network, &topology);
        let junction = network.junction("-158").expect("source junction");
        let input = JunctionInput::from_source(&network, &topology, &requests, junction)
            .expect("regeneration input")
            .expect("source contour");

        assert_eq!(input.contour.len(), 6);
        assert_eq!(input.contour[0], [-435.39, 0.0, 1_291.36]);
        assert_eq!(input.contour[5], [-435.61, 0.0, 1_275.0]);
        assert_eq!(input.approaches.len(), 14);
        assert_eq!(input.maneuvers.len(), 8);
        assert!(input.maneuvers.iter().all(|maneuver| {
            maneuver.request.is_some() && maneuver.movement.junction_id == "sumo:-158"
        }));

        let turn_id =
            &topology.path_by_connection[&("-30892#2".to_owned(), 2, "-30298".to_owned(), 1)];
        let turn = input
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.path.id == *turn_id)
            .expect("source left turn");
        assert_eq!(
            turn.path.internal_edge_ids,
            ["sumo::-158_3_0", "sumo::-158_8_0"]
        );
        assert_eq!(turn.entry.id, "-30892#2_2");
        assert_eq!(turn.exit.id, "-30298_1");
        let request = turn.request.expect("terminal request binding");
        assert_eq!(request.index, 3);
        assert_eq!(request.internal_lane_id, "sumo::-158_8_0");
        assert_eq!(request.response, "11100000");
        assert_eq!(request.cont, Some(true));
        let through = input
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.entry.id == turn.entry.id && maneuver.exit.id == "-30892#3_2")
            .expect("shared-entry through maneuver");
        assert_eq!(requests.foes(&turn.path.id, &through.path.id), Some(false));
        // 同入口直行没有来源让行义务，也不允许驶入路口候让。
        let through_yield = requests
            .source_yield(&through.path.id)
            .expect("through source yield");
        assert!(through_yield.yield_to.is_empty());
        assert_eq!(through_yield.cont, Some(false));
        let opposite: Vec<_> = input
            .maneuvers
            .iter()
            .filter(|maneuver| maneuver.movement.from_road_edge_id == "--30892#3")
            .filter(|maneuver| maneuver.movement.to_road_edge_id == "--30892#2")
            .collect();
        assert_eq!(opposite.len(), 3);
        assert!(
            opposite
                .iter()
                .all(|maneuver| { requests.foes(&turn.path.id, &maneuver.path.id) == Some(true) })
        );

        let obligations = requests.source_yield(&turn.path.id).expect("source yield");
        assert_eq!(obligations.cont, Some(true));
        let expected: HashSet<_> = opposite
            .iter()
            .map(|maneuver| maneuver.path.id.as_str())
            .collect();
        assert_eq!(
            obligations.yield_to.into_iter().collect::<HashSet<_>>(),
            expected
        );
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3; scoped yield control trial"]
    fn lust_158_scoped_seven_compile_with_source_yield() {
        use crate::output::{
            emit::junction_regeneration::{GapParameters, JunctionTrial},
            geom::ReportSource,
        };
        use laneflow_static_contract::EntityKind;

        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let mut network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        slice_source_owners(&mut network, &["-158", "-28070"]);
        assert!(network.connections.iter().all(|link| link.tl_id.is_none()));
        network.tl_logics.clear();
        let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted)
            .expect("normalize the complete source owner");
        let requests = RequestBindings::new(&network, &topology);
        let input = JunctionInput::from_source(
            &network,
            &topology,
            &requests,
            network.junction("-158").expect("source junction"),
        )
        .expect("source owner")
        .expect("source contour");
        assert_eq!(input.maneuvers.len(), 8);
        let by_request = |index| {
            input
                .maneuvers
                .iter()
                .find(|row| row.request.is_some_and(|request| request.index == index))
                .expect("source request")
        };
        let left = by_request(3);
        let unresolved = by_request(4);
        assert_eq!(unresolved.path.internal_edge_ids, ["sumo::-158_4_0"]);
        let mut continuations = Vec::with_capacity(3);
        for lane in 0..3 {
            let continuation_id = &topology.path_by_connection
                [&("--30892#2".to_owned(), lane, "--30892#1".to_owned(), lane)];
            let continuation = topology
                .maneuver_paths
                .iter()
                .find(|path| path.id == *continuation_id)
                .expect("source priority route continuation");
            assert_eq!(
                continuation.internal_edge_ids,
                [format!("sumo::-28070_4_{lane}")]
            );
            let continuation_yield = requests
                .source_yield(continuation_id)
                .expect("complete source continuation requests");
            assert!(continuation_yield.yield_to.is_empty());
            continuations.push(continuation);
        }
        let mut ordered = vec![left.path.id.as_str()];
        ordered.extend(
            input
                .maneuvers
                .iter()
                .filter(|row| row.path.id != left.path.id && row.path.id != unresolved.path.id)
                .map(|row| row.path.id.as_str()),
        );
        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("vehicle geometry");
        let passenger = profiles
            .rows()
            .iter()
            .find(|profile| profile.id == "sumo:passenger1")
            .expect("passenger1");
        let direction = GeometryDirectionProfile::Balanced2Deg;
        let trial_profiles = std::slice::from_ref(passenger);
        let mut arrival_sites = BTreeMap::new();
        {
            use crate::convert::arrival::{arrival_key, station_mm};
            // h39525c1:1 在此车道结束，完整前驱链已独立按来源核实。
            let lane = by_request(1).entry;
            assert_eq!(lane.id, "-30892#2_1");
            let source_length = lane.length.to_f64().unwrap();
            let station = station_mm(
                arrival_key("h39525c1:1"),
                (source_length * 1_000.0).round() as u32,
            )
            .expect("actual source arrival station");
            assert_eq!(station, 7_218);
            arrival_sites.insert(lane.id.clone(), BTreeSet::from([station]));
        }
        let replacements = input
            .plan(
                &PlanningSource::new(&network, direction, &arrival_sites).expect("source lanes"),
                &ordered,
                None,
            )
            .expect("jointly qualified connection curves from the general planner");
        let left_plan = replacements
            .iter()
            .find(|plan| plan.path_id == left.path.id)
            .expect("left path was planned");
        let origin = network.location.canonical_origin().expect("origin");
        let entry = left
            .entry
            .shape
            .iter()
            .map(|&point| {
                network
                    .location
                    .canonical_point(origin, point)
                    .expect("canonical point")
            })
            .collect::<Vec<_>>();
        let distance = |a: [f64; 3], b: [f64; 3]| libm::hypot(a[0] - b[0], a[2] - b[2]);
        let retained = &entry[..=left_plan.entry.chord];
        let mut progress = retained
            .windows(2)
            .map(|p| distance(p[0], p[1]))
            .sum::<f64>()
            + distance(retained[retained.len() - 1], left_plan.points[0]);
        let holding = 5.5;
        let gate = left_plan
            .points
            .windows(2)
            .position(|points| {
                progress += distance(points[0], points[1]);
                progress >= holding
            })
            .expect("candidate reaches the upstream wait line")
            + 1;
        let trial = crate::convert::topology::convert_junction_trial(
            &network,
            &[],
            trial_profiles,
            direction,
            ReportSource::unverified_unknown(),
            &topology,
            JunctionTrial {
                junctions: &["sumo:-158"],
                gate_points: [(left.path.id.clone(), gate)].into_iter().collect(),
                yield_policy: Some(GapParameters {
                    name: "trial",
                    version: "lust-158-yield-trial-v1",
                    lead_ms: 5_000,
                    lag_ms: 2_000,
                    clearance_ms: 500,
                }),
                yield_pairs: Vec::new(),
                yield_gate_transitions: Default::default(),
                occupancy_pairs: Vec::new(),
                excluded_paths: [unresolved.path.id.clone()].into_iter().collect(),
                continuation_paths: continuations.iter().map(|path| path.id.clone()).collect(),
                replacements,
            },
        );
        let (artifact, splice) =
            trial.expect("compile and read back the scoped source yield trial");
        assert_eq!(
            artifact.counts.maneuver_paths,
            7 + continuations.len() as u64
        );
        assert_eq!(artifact.junction_regeneration.len(), 7);
        let intervals: Vec<_> = splice
            .source_parts
            .iter()
            .filter(|(id, part)| **id == part.lane)
            .map(|(id, part)| (id.as_str(), [part.from_m, part.to_m]))
            .collect();
        eprintln!("-158 retained source stations in metres: {intervals:?}");
        // 到达位置离这条短车道的末端只有 102 mm，接点设在车道末端，车道整条保留。
        for id in arrival_sites.keys() {
            assert!(!splice.source_parts.contains_key(&format!("sumo:{id}")));
        }
        let report = &artifact.junction_regeneration[&left.path.id];
        let comparison = serde_json::to_value(report).expect("source deviation report");
        assert!(comparison["sourceDeviation"]["upperM"].as_f64().unwrap() > 0.5);
        eprintln!("-158 regenerated left turn: {comparison}");
        let revision = crate::convert::routes::compiled::checked_revision(&artifact.network_lfca)
            .expect("read scoped LFCA");
        let counts = revision.traffic().entity_counts();
        assert_eq!(counts.count(EntityKind::RightOfWayPolicySet), 1);
        assert_eq!(counts.count(EntityKind::ParticipantStream), 4);
        assert_eq!(counts.count(EntityKind::ConflictZone), 3);
        let admitted: Vec<_> = input
            .maneuvers
            .iter()
            .filter(|maneuver| maneuver.path.id != unresolved.path.id)
            .collect();
        let mut route_source = network.clone();
        route_source.lanes.retain(|lane| {
            admitted
                .iter()
                .any(|maneuver| lane.id == maneuver.entry.id || lane.id == maneuver.exit.id)
                || continuations.iter().any(|continuation| {
                    lane.laneflow_id() == continuation.exit_edge_id
                        || continuation.internal_edge_ids.contains(&lane.laneflow_id())
                })
        });
        use crate::convert::routes::compiled::{Network, edge_ordinal};
        use laneflow_static_contract::ManeuverPathOrdinal;

        let route_network = Network::new_with_splice(
            &revision,
            &route_source,
            &crate::output::emit::LaneCuts::default(),
            Some(&splice),
        )
        .expect("bind admitted LFCA lanes to the original source");
        let mut chains = HashMap::new();
        for maneuver in admitted {
            let path = maneuver.path;
            let chain: Vec<_> = std::iter::once(&path.entry_edge_id)
                .chain(&splice.connectors[&path.id])
                .chain(std::iter::once(&path.exit_edge_id))
                .map(|id| edge_ordinal(&revision, id).expect("compiled edge"))
                .collect();
            assert!((0..counts.count(EntityKind::ManeuverPath)).any(|ordinal| {
                revision
                    .traffic()
                    .maneuvers()
                    .maneuver_path(ManeuverPathOrdinal::from_raw(ordinal))
                    .is_some_and(|compiled| compiled.edges() == chain)
            }));
            let route = route_network
                .catalog_route(path.id.clone(), &chain, Vec::new())
                .expect("register exact admitted path in the route catalog");
            assert_eq!(route.edge_ids.len(), chain.len());
            assert_eq!(route.edge_ids.first(), Some(&path.entry_edge_id));
            assert_eq!(route.edge_ids.last(), Some(&path.exit_edge_id));
            chains.insert(path.id.as_str(), chain);
        }

        let obligations = requests.source_yield(&left.path.id).expect("source yield");
        assert_eq!(obligations.yield_to.len(), 3);
        let left_route = &chains[left.path.id.as_str()];
        let runtime_profiles = trial_profiles
            .iter()
            .map(|profile| {
                use laneflow_compiler::derive_canonical_stable_id_v1;
                use laneflow_static_contract::VehicleProfileId;
                let stable = derive_canonical_stable_id_v1(
                    EntityKind::VehicleProfile,
                    crate::output::emit::LUST_NAMESPACE,
                    &crate::output::emit::id_key(&profile.id),
                )
                .expect("canonical source vehicle identity");
                crate::output::emit::test_profiles(&artifact.profiles_lfps)
                    .ordinal(VehicleProfileId::from_untyped(stable))
                    .expect("read compiled vehicle profile by source identity")
            })
            .collect::<Vec<_>>();
        for foe in obligations.yield_to {
            let mut priority_route = chains[foe].clone();
            let source_path = topology
                .maneuver_paths
                .iter()
                .find(|path| path.id == foe)
                .expect("source priority maneuver");
            if let Some(continuation) = continuations
                .iter()
                .find(|path| path.entry_edge_id == source_path.exit_edge_id)
            {
                let tail = continuation
                    .internal_edge_ids
                    .iter()
                    .chain(std::iter::once(&continuation.exit_edge_id))
                    .map(|id| edge_ordinal(&revision, id).expect("compiled source continuation"));
                priority_route.extend(tail);
                let route = route_network
                    .catalog_route(foe.to_owned(), &priority_route, Vec::new())
                    .expect("bind priority route with the actual downstream continuation");
                assert_eq!(route.edge_ids.last(), Some(&continuation.exit_edge_id));
            }
            eprintln!("-158 runtime yield to {foe:?}");
            for &subject in &runtime_profiles {
                for &priority in &runtime_profiles {
                    crate::output::emit::assert_runtime_yield_with_profiles(
                        &revision,
                        &artifact.profiles_lfps,
                        left_route,
                        &priority_route,
                        [subject, priority],
                    );
                }
            }
        }
    }
    // 保留本例完整入口、出口、内部续链及请求行。这里的裁剪仅用于快速调查，
    // 全网读取、边界站位及编译回归仍走上面的固定来源整路口试验。
    fn slice_source_owners(network: &mut SumoNetwork, owners: &[&str]) {
        *network = network.for_junction_owners(owners);
    }
}
