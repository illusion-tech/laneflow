//! 沿 DUE 的道路出现序列求解。路口和物理交接只读取同一份受检修订。

use crate::{
    CheckFault, Result,
    convert::{arrival::Arrivals, population::PopulationRecord},
    output::{
        emit::{LUST_NAMESPACE, LaneCuts, edge_key, id_key, junction_regeneration::JunctionSplice},
        model::{Arrival, PopulationTableRecord, Route, RouteWindow},
    },
    sumo::{SUMO_ID_PREFIX, SumoLane, SumoNetwork},
};
use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_runtime::StableRouteHandoffWindow;
use laneflow_static_contract::{
    EntityKind, LaneEdgeId, LaneEdgeOrdinal, ManeuverPathOrdinal, ParticipantClassOrdinal,
    VehicleDimensions, VehicleProfileId,
};
use laneflow_static_network::{
    CheckedVehicleProfile, ConflictPathAnchor, RouteStep, SharedNetworkBuildLimits,
    SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision, vehicle::HandoffTargetsError,
};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque, hash_map::Entry},
    sync::Arc,
};

pub(crate) fn checked_revision(bytes: &[u8]) -> Result<Arc<SharedNetworkRevision>> {
    checked_revision_with_spatial(bytes, SpatialBuildOption::Omit)
}

pub(crate) fn checked_revision_with_spatial(
    bytes: &[u8],
    spatial: SpatialBuildOption,
) -> Result<Arc<SharedNetworkRevision>> {
    let checked = check_canonical_network_input(bytes, FormatLimits::HARD).map_err(|e| {
        CheckFault::NetworkUnreadable.because(format!("invalid network.lfca: {e:?}"))
    })?;
    let options =
        SharedNetworkBuildOptions::new(spatial, SharedNetworkBuildLimits::new(2 << 30, 512 << 20));
    build_shared_network_revision(checked, options).map_err(|e| {
        CheckFault::NetworkUnreadable.because(format!("cannot build shared network: {e:?}"))
    })
}

/// 统一成沿行驶方向递增的站位，以最早可达值保留后续全部可选站位。
pub(crate) fn reachable_station(
    earliest: u64,
    stations: [u64; 2],
    increasing: bool,
) -> Option<u64> {
    let [low, high] = if increasing {
        stations
    } else {
        [u64::MAX - stations[1], u64::MAX - stations[0]]
    };
    let reach = earliest.max(low);
    (reach <= high).then_some(reach)
}

pub(crate) fn edge_ordinal(
    revision: &SharedNetworkRevision,
    source: &str,
) -> Option<LaneEdgeOrdinal> {
    edge_ordinal_by_key(revision, &edge_key(source))
}

/// 按编制键查找发布的车道边。切分得到的片段有各自的键。
pub(crate) fn edge_ordinal_by_key(
    revision: &SharedNetworkRevision,
    key: &str,
) -> Option<LaneEdgeOrdinal> {
    let id = derive_canonical_stable_id_v1(EntityKind::LaneEdge, LUST_NAMESPACE, key).ok()?;
    revision.identity().ordinal(LaneEdgeId::from_untyped(id))
}

/// Runtime 登记允许从带停止线的外部边继续机动或横移，完整路线须在无停止线的边结束。
pub(crate) fn can_end_on_external_lane(
    revision: &SharedNetworkRevision,
    edge: LaneEdgeOrdinal,
) -> bool {
    revision
        .traffic()
        .relations()
        .stop_line_for_edge(edge)
        .is_none()
}

pub(crate) fn checked_profiles(
    revision: &SharedNetworkRevision,
    bytes: &[u8],
) -> Result<laneflow_static_network::ResolvedVehicleProfiles> {
    let data =
        laneflow_static_network::CheckedParticipantProfileSet::read(bytes, FormatLimits::HARD)
            .map_err(|e| CheckFault::NetworkUnreadable.because(e.to_string()))?;
    laneflow_static_network::ResolvedVehicleProfiles::bind(revision, Arc::new(data))
        .map_err(|e| CheckFault::NetworkUnreadable.because(e.to_string()))
}

/// LuST 来源车型统一引用该类别。几何编制窗口只需要道路声明的类别。
pub(crate) fn passenger_class(revision: &SharedNetworkRevision) -> Option<ParticipantClassOrdinal> {
    let id = derive_canonical_stable_id_v1(
        EntityKind::ParticipantClass,
        LUST_NAMESPACE,
        crate::output::emit::PARTICIPANT_CLASS_KEY,
    )
    .ok()?;
    revision
        .identity()
        .ordinal(laneflow_static_contract::ParticipantClassId::from_untyped(
            id,
        ))
}

/// 该路网中的类别和配置集中的受检车体，展开和登记共同使用。
#[derive(Clone, Copy, Debug)]
pub(crate) struct RouteVehicle<'a> {
    class: ParticipantClassOrdinal,
    pub(crate) profile: &'a CheckedVehicleProfile,
}
impl RouteVehicle<'_> {
    pub(crate) fn registration(self) -> (ParticipantClassOrdinal, Option<VehicleDimensions>) {
        (self.class, Some(self.profile.dimensions()))
    }
}
pub(crate) fn route_vehicle<'a>(
    profiles: &'a laneflow_static_network::ResolvedVehicleProfiles,
    source: &str,
) -> Option<RouteVehicle<'a>> {
    let id =
        derive_canonical_stable_id_v1(EntityKind::VehicleProfile, LUST_NAMESPACE, &id_key(source))
            .ok()?;
    let ordinal = profiles
        .profile_set()
        .ordinal(VehicleProfileId::from_untyped(id))?;
    Some(RouteVehicle {
        class: *profiles.classes().get(ordinal.index())?,
        profile: profiles.profile_set().get(ordinal)?,
    })
}

/// 冲突清空目标相对当前片段末端的纵向位置，单位毫米。`None` 表示没有待清空的目标。
/// 正值是驶到当前片段末端后还欠的距离，零或负值表示末端已经到达或越过目标。
/// 保留负值是因为横移到更早结束的平行片段时，目标可能重新落到末端之后。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Clearance(Option<i64>);

impl Clearance {
    fn owed_mm(self) -> u64 {
        self.0.map_or(0, |target| target.max(0).unsigned_abs())
    }

    fn is_met(self) -> bool {
        self.owed_mm() == 0
    }

    /// 片段末端沿行驶方向前移 `mm`。横移到更早结束的片段时为负。
    fn advance(&mut self, mm: i64) {
        if let Some(target) = &mut self.0 {
            *target = target.saturating_sub(mm);
        }
    }
}

#[derive(Clone, Default)]
struct Path {
    edges: Vec<LaneEdgeOrdinal>,
    indices: Vec<u32>,
    windows: Vec<RouteWindow>,
    clearance: Clearance,
}
impl Path {
    fn compare(&self, other: &Self, revision: &SharedNetworkRevision) -> Ordering {
        let id = |edge: &LaneEdgeOrdinal| revision.identity().stable_id(*edge);
        self.windows
            .len()
            .cmp(&other.windows.len())
            .then_with(|| self.indices.cmp(&other.indices))
            .then_with(|| self.edges.iter().map(id).cmp(other.edges.iter().map(id)))
            .then_with(|| self.windows.cmp(&other.windows))
    }

    fn keep_best(
        self,
        edge: LaneEdgeOrdinal,
        candidates: &mut HashMap<LaneEdgeOrdinal, Vec<Self>>,
        revision: &SharedNetworkRevision,
    ) {
        let at = candidates.entry(edge).or_default();
        if at.iter().any(|prev| prev.dominates(&self, revision)) {
            return;
        }
        at.retain(|prev| !self.dominates(prev, revision));
        at.push(self);
    }

    fn dominates(&self, other: &Self, revision: &SharedNetworkRevision) -> bool {
        self.clearance <= other.clearance && self.compare(other, revision) != Ordering::Greater
    }

    /// 沿普通后继或机动接续行驶：每条新边的全长都是新增的纵向距离。
    fn append_edges(&mut self, edges: &[LaneEdgeOrdinal], lengths: &[u32]) {
        let available: i64 = edges
            .iter()
            .map(|edge| i64::from(lengths[edge.index()]))
            .sum();
        self.clearance.advance(available);
        self.edges.extend_from_slice(edges);
    }

    /// 横移到同一走廊的平行片段：纵向位置不变，只有两条片段末端站位之差算作新增距离。
    fn append_handoff(&mut self, to: LaneEdgeOrdinal, end_advance_mm: i64) {
        self.clearance.advance(end_advance_mm);
        self.edges.push(to);
    }
}

struct Fragment<'a> {
    lane: &'a SumoLane,
    id: String,
    /// 内部切点的来源位置和该车道的下一片段。原车道链尾没有内部切点。
    cut: Option<(u32, LaneEdgeOrdinal)>,
}

pub(crate) struct Network<'a> {
    revision: &'a SharedNetworkRevision,
    fragments: HashMap<LaneEdgeOrdinal, Fragment<'a>>,
    generated_ids: HashMap<LaneEdgeOrdinal, String>,
    mapped: HashSet<(&'a str, u32)>,
    roads: HashMap<&'a str, Vec<LaneEdgeOrdinal>>,
    connections: HashSet<(&'a str, &'a str)>,
}
impl<'a> Network<'a> {
    pub(crate) fn new(
        revision: &'a SharedNetworkRevision,
        source: &'a SumoNetwork,
        cuts: &LaneCuts,
    ) -> Result<Self> {
        Self::new_with_splice(revision, source, cuts, None)
    }

    /// 新连接只从已编译的机动步骤进入路线目录。道路出现的起终点仍由原车道派生。
    pub(crate) fn new_with_splice(
        revision: &'a SharedNetworkRevision,
        source: &'a SumoNetwork,
        cuts: &LaneCuts,
        splice: Option<&JunctionSplice>,
    ) -> Result<Self> {
        let mut fragments = HashMap::new();
        let mut mapped = HashSet::new();
        let mut roads = HashMap::<&str, Vec<_>>::new();
        for lane in &source.lanes {
            let source_id = lane.laneflow_id();
            let Some(tail) = edge_ordinal(revision, &source_id) else {
                // 归一化可焊除点状内部边。
                if lane.function_internal {
                    continue;
                }
                return Err(CheckFault::CompiledRouteBindingInconsistent
                    .at([&lane.id], format!("missing compiled lane {:?}", lane.id)));
            };
            let mut head = tail;
            for cut in cuts.lane(&source_id).iter().rev() {
                if let Some(part) = splice.and_then(|plan| plan.source_parts.get(&source_id)) {
                    let station_m = f64::from(cut.position_mm) / 1_000.0;
                    if station_m <= part.from_m || station_m >= part.to_m {
                        return Err(CheckFault::CompiledRouteBindingInconsistent.at(
                            [&source_id],
                            format!(
                                "source cut {station_m} m is outside retained lane {source_id:?} interval"
                            ),
                        ));
                    }
                }
                let id = format!("{SUMO_ID_PREFIX}{}", cut.key);
                let edge = edge_ordinal(revision, &id).ok_or_else(|| {
                    CheckFault::CompiledRouteBindingInconsistent
                        .at([&id], format!("missing compiled cut {id:?}"))
                })?;
                if cut.is_arrival {
                    mapped.insert((lane.id.as_str(), cut.position_mm));
                }
                let fragment = Fragment {
                    lane,
                    id,
                    cut: Some((cut.position_mm, head)),
                };
                if fragments.insert(edge, fragment).is_some() {
                    return Err(CheckFault::CompiledRouteBindingInconsistent.at(
                        [&source_id],
                        format!("ambiguous compiled cut on {source_id:?}"),
                    ));
                }
                head = edge;
            }
            if fragments
                .insert(
                    tail,
                    Fragment {
                        lane,
                        id: source_id,
                        cut: None,
                    },
                )
                .is_some()
            {
                return Err(CheckFault::CompiledRouteBindingInconsistent
                    .at([&lane.id], format!("ambiguous compiled lane {:?}", lane.id)));
            }
            if !lane.function_internal {
                roads.entry(&lane.edge_id).or_default().push(head);
            }
        }
        let generated_ids = splice.map_or_else(
            || Ok(HashMap::new()),
            |plan| generated_route_ids(revision, &fragments, source, plan),
        )?;
        Ok(Self {
            revision,
            fragments,
            generated_ids,
            mapped,
            roads,
            connections: source
                .connections
                .iter()
                .map(|c| (c.from_edge_id.as_str(), c.to_edge_id.as_str()))
                .collect(),
        })
    }

    fn profile<'p>(
        &self,
        profiles: &'p laneflow_static_network::ResolvedVehicleProfiles,
        record: &PopulationRecord,
    ) -> Result<(String, RouteVehicle<'p>)> {
        let id = format!("{SUMO_ID_PREFIX}{}", record.type_id);
        let profile = route_vehicle(profiles, &id)
            .filter(|_| profiles.network_revision() == self.revision.network_revision())
            .ok_or_else(|| {
                CheckFault::CompiledRouteBindingInconsistent
                    .at([&id], format!("unknown vehicle profile {id:?}"))
            })?;
        Ok((id, profile))
    }

    /// 按路线 occurrence 复核清空锚加实际车长能否落在下一道门之前，
    /// 并返回驶过该机动后尚需的距离。
    fn clearance_after_maneuver(
        &self,
        path: ManeuverPathOrdinal,
        preceding: Clearance,
        vehicle_length_mm: u32,
    ) -> Result<Option<Clearance>> {
        let conflict = self.revision.conflict();
        let streams = conflict
            .maneuver_path_participant_streams(path)
            .unwrap_or_default();
        if streams.is_empty() && preceding.0.is_none() {
            return Ok(Some(Clearance(None)));
        }
        let preceding_clearance_mm = preceding.owed_mm();
        let traffic = self.revision.traffic();
        let maneuver = traffic.maneuvers().maneuver_path(path).ok_or_else(|| {
            CheckFault::CompiledRouteBindingInconsistent
                .at([&path], format!("missing published maneuver {path:?}"))
        })?;
        let lengths = traffic.lane_lengths_millimetres();
        let mut bounds = vec![0];
        for edge in maneuver.edges() {
            bounds.push(bounds.last().unwrap() + u64::from(lengths[edge.index()]));
        }
        let bad_anchor = || {
            CheckFault::CompiledRouteBindingInconsistent.at(
                [&path],
                format!("invalid published clearance anchor on {path:?}"),
            )
        };
        let gate_station = |gate| {
            let gate = traffic
                .relations()
                .maneuver_gate(gate)
                .ok_or_else(bad_anchor)?;
            bounds
                .get(gate.transition_index() as usize + 1)
                .copied()
                .ok_or_else(bad_anchor)
        };
        let mut gates = maneuver
            .maneuver_gates()
            .iter()
            .map(|&gate| gate_station(gate))
            .collect::<Result<Vec<_>>>()?;
        gates.sort_unstable();
        if gates
            .first()
            .is_some_and(|station| bounds[1] + preceding_clearance_mm > *station)
        {
            return Ok(None);
        }
        let end = *bounds.last().unwrap();
        let signed = |station: u64| i64::try_from(station).map_err(|_| bad_anchor());
        let end_mm = signed(end)?;
        // 先前的目标以机动首边末端为基准，换到机动末端。
        let mut clearance = match preceding.0 {
            Some(target) => Some(signed(bounds[1])?.saturating_add(target) - end_mm),
            None => None,
        };
        for &stream in streams {
            let stream = conflict.participant_stream(stream).ok_or_else(|| {
                CheckFault::CompiledRouteBindingInconsistent
                    .at([&stream], format!("missing published stream {stream:?}"))
            })?;
            for passage in stream.passages() {
                let station = |index| bounds.get(index).copied().ok_or_else(bad_anchor);
                let exit = match passage.exit() {
                    ConflictPathAnchor::Gate(gate) => gate_station(gate)?,
                    ConflictPathAnchor::EdgeBoundary(boundary) => station(boundary as usize)?,
                    ConflictPathAnchor::Interior {
                        path_edge_index,
                        progress_millimetres,
                    } => station(path_edge_index as usize)? + u64::from(progress_millimetres),
                };
                let target = exit + u64::from(vehicle_length_mm);
                let admission = gate_station(passage.admission_gate())?;
                let next = gates.partition_point(|&station| station <= admission);
                if gates.get(next).is_some_and(|&station| target > station) {
                    return Ok(None);
                }
                let target = signed(target)? - end_mm;
                clearance = Some(clearance.map_or(target, |previous| previous.max(target)));
            }
        }
        Ok(Some(Clearance(clearance)))
    }

    pub(crate) fn catalog_route(
        &self,
        id: String,
        edges: &[LaneEdgeOrdinal],
        handoffs: Vec<RouteWindow>,
    ) -> Result<Route> {
        let edge_ids = edges
            .iter()
            .map(|edge| {
                self.fragments
                    .get(edge)
                    .map(|fragment| &fragment.id)
                    .or_else(|| self.generated_ids.get(edge))
                    .cloned()
                    .ok_or_else(|| {
                        CheckFault::CompiledRouteBindingInconsistent
                            .at([&edge], format!("unknown compiled route edge {edge:?}"))
                    })
            })
            .collect::<Result<_>>()?;
        Ok(Route {
            id,
            edge_ids,
            handoffs,
        })
    }

    pub(crate) fn expand_record<'p>(
        &self,
        profiles: &'p laneflow_static_network::ResolvedVehicleProfiles,
        record: &PopulationRecord,
        position: u32,
    ) -> Result<(Route, RouteVehicle<'p>)> {
        let (_, profile) = self.profile(profiles, record)?;
        let path = self.expand(record, profile, position)?;
        Ok((
            self.catalog_route(record.vehicle_id.clone(), &path.edges, path.windows)?,
            profile,
        ))
    }

    fn expand(
        &self,
        record: &PopulationRecord,
        vehicle: RouteVehicle<'_>,
        position: u32,
    ) -> Result<Path> {
        let RouteVehicle { class, profile } = vehicle;
        let lengths = self.revision.traffic().lane_lengths_millimetres();
        let roads = &record.road_edge_ids;
        let fail_as = |fault: CheckFault, index: usize, reason: &str| {
            fault.at(
                [&record.vehicle_id],
                format!(
                    "vehicle {:?}, road occurrence {index} {:?}: {reason}",
                    record.vehicle_id,
                    roads.get(index)
                ),
            )
        };
        let fail = |index, reason: &str| fail_as(CheckFault::VehicleRouteUnresolved, index, reason);
        let body = profile.dimensions();
        let traffic = self.revision.traffic();
        let fits = |edge| {
            traffic
                .lane_design(edge)
                .is_some_and(|design| design.admit(traffic.vehicle_minimums(), body).is_ok())
        };
        let first = roads.first().ok_or_else(|| fail(0, "empty road route"))?;
        let mut arrived = HashMap::new();
        for &edge in self.roads.get(first.as_str()).into_iter().flatten() {
            if self
                .revision
                .traffic()
                .relations()
                .edge_access(edge, class)
                .is_some_and(|access| access.permits())
                && fits(edge)
            {
                arrived.insert(
                    edge,
                    vec![Path {
                        edges: vec![edge],
                        indices: vec![self.fragments[&edge].lane.index],
                        ..Path::default()
                    }],
                );
            }
        }
        if arrived.is_empty() {
            return Err(fail_as(
                CheckFault::DepartureLaneForbidden,
                0,
                "no permitted departure lane",
            ));
        }
        for (occurrence, road) in roads.iter().enumerate() {
            let next_road = roads.get(occurrence + 1);
            if let Some(dest) = next_road
                && !self.connections.contains(&(road.as_str(), dest.as_str()))
            {
                return Err(fail_as(
                    CheckFault::RouteConnectionMissing,
                    occurrence,
                    &format!("missing source connection to {dest:?}"),
                ));
            }
            let mut next = HashMap::new();
            let mut seen = HashMap::<LaneEdgeOrdinal, Vec<(u64, Path)>>::new();
            let mut work: VecDeque<_> = arrived
                .into_iter()
                .flat_map(|(edge, paths)| paths.into_iter().map(move |path| (edge, 0u64, path)))
                .collect();
            let mut missing_material = false;
            let mut unrepresented_rule = false;
            let mut missing_arrival = false;
            let mut arrival_before_clearance = false;
            let mut gate_before_clearance = false;
            while let Some((edge, earliest, path)) = work.pop_front() {
                let fragment = &self.fragments[&edge];
                let lane = fragment.lane;
                if next_road.is_none()
                    && self.mapped.contains(&(lane.id.as_str(), position))
                    && fragment.cut.is_some_and(|(p, _)| p == position)
                    && can_end_on_external_lane(self.revision, edge)
                {
                    if path.clearance.is_met() {
                        // 对这个前缀，继续横移只会增加次数。其他前缀仍可换到合法终点。
                        path.keep_best(edge, &mut next, self.revision);
                        continue;
                    }
                    arrival_before_clearance = true;
                }
                let at = seen.entry(edge).or_default();
                // 同到达边上，代价和可达站位都不劣的前缀可替代另一前缀。
                if at
                    .iter()
                    .any(|(s, p)| *s <= earliest && p.dominates(&path, self.revision))
                {
                    continue;
                }
                at.retain(|(s, p)| *s < earliest || !path.dominates(p, self.revision));
                at.push((earliest, path.clone()));
                if next_road.is_none()
                    && !self.mapped.contains(&(lane.id.as_str(), position))
                    && f64::from(position) / 1_000.0 < lane.length.to_f64()?
                {
                    missing_arrival = true;
                }
                for step in self
                    .revision
                    .traffic()
                    .route_steps(edge, Some(class), Some(body))
                    .map_err(|e| fail(occurrence, &e.to_string()))?
                {
                    if let RouteStep::Ordinary(to) = &step
                        && fragment.cut.is_some_and(|(_, next)| next == *to)
                    {
                        let mut candidate = path.clone();
                        candidate.append_edges(std::slice::from_ref(to), lengths);
                        work.push_back((*to, earliest, candidate));
                        continue;
                    }
                    let Some(next_road) = next_road else {
                        continue;
                    };
                    let suffix = match &step {
                        RouteStep::Ordinary(to) => std::slice::from_ref(to),
                        RouteStep::Maneuver { append_edges, .. } => append_edges,
                    };
                    let Some(&exit) = suffix.last() else {
                        continue;
                    };
                    let dest = self
                        .fragments
                        .get(&exit)
                        .map(|fragment| fragment.lane)
                        .ok_or_else(|| fail(occurrence, "unknown compiled exit"))?;
                    if dest.edge_id != *next_road || dest.function_internal {
                        continue;
                    }
                    let mut candidate = path.clone();
                    candidate.append_edges(suffix, lengths);
                    if let RouteStep::Maneuver { path: maneuver, .. } = step {
                        let Some(remaining) = self.clearance_after_maneuver(
                            maneuver,
                            path.clearance,
                            profile.length_mm(),
                        )?
                        else {
                            gate_before_clearance = true;
                            continue;
                        };
                        candidate.clearance = remaining;
                    }
                    candidate.indices.push(dest.index);
                    candidate.keep_best(exit, &mut next, self.revision);
                }
                let road_lanes = &self.roads[road.as_str()];
                if road_lanes.len() < 2 {
                    continue;
                }
                let mut found = Vec::new();
                let targets = match self.revision.handoff_targets(edge, Some(class)) {
                    Ok(targets) => Some(targets),
                    Err(HandoffTargetsError::Unavailable) => None,
                    Err(error) => {
                        return Err(fail(
                            occurrence,
                            &format!("invalid handoff query: {error:?}"),
                        ));
                    }
                };
                if let Some(targets) = targets {
                    for target in targets {
                        let to = target.edges()[1];
                        if !target.edges().iter().copied().all(fits) {
                            continue;
                        }
                        let Some(dest) = self.fragments.get(&to).map(|fragment| fragment.lane)
                        else {
                            continue;
                        };
                        if lane.edge_id != dest.edge_id || dest.function_internal {
                            continue;
                        }
                        found.push(dest.index);
                        for stations in target.allowed_stations_mm() {
                            let binding = self
                                .revision
                                .bind_handoff_window(
                                    self.revision.network_revision(),
                                    target.window(stations),
                                )
                                .map_err(|e| {
                                    fail(occurrence, &format!("invalid published window: {e:?}"))
                                })?;
                            let Some(reach) =
                                reachable_station(earliest, stations, binding.increasing())
                            else {
                                continue;
                            };
                            let source_index = u32::try_from(path.edges.len() - 1)
                                .map_err(|_| fail(occurrence, "route too long"))?;
                            let window = StableRouteHandoffWindow::from_binding(
                                self.revision,
                                source_index,
                                binding,
                            )
                            .ok_or_else(|| fail(occurrence, "missing stable boundary identity"))?;
                            // 两条片段在同一走廊上，末端站位可以直接比较。
                            let end_advance_mm = if path.clearance.0.is_some() {
                                let map = self.revision.station_mapping();
                                let end = |edge| {
                                    map.edge_end_station_mm(edge)
                                        .and_then(|station| i64::try_from(station).ok())
                                        .ok_or_else(|| {
                                            fail(occurrence, "missing lane end station at a window")
                                        })
                                };
                                let advance = end(to)? - end(edge)?;
                                if binding.increasing() {
                                    advance
                                } else {
                                    -advance
                                }
                            } else {
                                0
                            };
                            let mut candidate = path.clone();
                            candidate.append_handoff(to, end_advance_mm);
                            candidate.indices.push(dest.index);
                            candidate.windows.push(window.into());
                            work.push_back((to, reach, candidate));
                        }
                    }
                }
                for to in road_lanes {
                    let adjacent = self.fragments[to].lane;
                    if adjacent.index.abs_diff(lane.index) != 1 || !adjacent.passenger.allowed {
                        continue;
                    }
                    let permits = if adjacent.index > lane.index {
                        lane.passenger.change_left
                    } else {
                        lane.passenger.change_right
                    };
                    use crate::sumo::net::Crossing;
                    unrepresented_rule |= permits == Crossing::ClassRestricted;
                    missing_material |=
                        permits == Crossing::Allowed && !found.contains(&adjacent.index);
                }
            }
            if next.is_empty() {
                let (fault, reason) = if arrival_before_clearance {
                    (
                        CheckFault::ArrivalBeforeClearance,
                        "requested arrival ends before there is enough room for conflict clearance",
                    )
                } else if gate_before_clearance {
                    (
                        CheckFault::NextGateBeforeClearance,
                        "next gate is too close to clear the preceding conflict",
                    )
                } else if missing_arrival {
                    (
                        CheckFault::ArrivalStationUnmapped,
                        "missing verified arrival station mapping",
                    )
                } else if unrepresented_rule {
                    (
                        CheckFault::CrossingRuleUnrepresented,
                        "class-specific crossing permission cannot be represented",
                    )
                } else if missing_material {
                    (
                        CheckFault::LaneChangeUnmapped,
                        "missing verified lane geometry or station mapping",
                    )
                } else if next_road.is_none() {
                    (
                        CheckFault::ArrivalLaneUnreachable,
                        "no permitted path to the requested arrival cut",
                    )
                } else {
                    (
                        CheckFault::RoadTransitionForbidden,
                        "no permitted transition to the next road",
                    )
                };
                return Err(fail_as(
                    fault,
                    occurrence,
                    &format!("{reason} (arrival {position} mm)"),
                ));
            }
            arrived = next;
        }
        arrived
            .into_values()
            .flatten()
            .min_by(|a, b| a.compare(b, self.revision))
            .ok_or_else(|| fail(0, "no complete route"))
    }
}

fn generated_route_ids(
    revision: &SharedNetworkRevision,
    fragments: &HashMap<LaneEdgeOrdinal, Fragment<'_>>,
    source: &SumoNetwork,
    splice: &JunctionSplice,
) -> Result<HashMap<LaneEdgeOrdinal, String>> {
    let source_lanes: HashMap<_, _> = source
        .lanes
        .iter()
        .filter(|lane| !lane.function_internal)
        .map(|lane| (lane.id.as_str(), lane))
        .collect();
    let internal = |edge| {
        revision
            .traffic()
            .relations()
            .lane_edge_junction(edge)
            .is_some()
    };
    let mut generated = HashMap::new();
    let mut insert = |id: &str, edge| {
        if !internal(edge) || fragments.contains_key(&edge) {
            return Err(CheckFault::GeneratedEdgeMismatch.at(
                [&id],
                format!("generated interior edge {id:?} has the wrong role or identity"),
            ));
        }
        // 路线目录要求 sumo: 命名空间。LFRE 边键已独立于此前缀。
        let catalog_id = if id.starts_with(SUMO_ID_PREFIX) {
            id.to_owned()
        } else {
            format!("{SUMO_ID_PREFIX}{id}")
        };
        if generated.insert(edge, catalog_id).is_some() {
            return Err(CheckFault::CompiledRouteBindingInconsistent
                .at([&id], format!("duplicate generated route identity {id:?}")));
        }
        Ok(())
    };
    for (id, part) in &splice.source_parts {
        let lane = part
            .lane
            .strip_prefix(SUMO_ID_PREFIX)
            .and_then(|id| source_lanes.get(id))
            .ok_or_else(|| {
                CheckFault::CompiledRouteBindingInconsistent.at(
                    [&part.lane],
                    format!("unknown fragment source lane {:?}", part.lane),
                )
            })?;
        let length = lane.length.to_f64()?;
        if !part.from_m.is_finite()
            || !part.to_m.is_finite()
            || part.from_m < 0.0
            || part.to_m <= part.from_m
            || part.to_m > length
        {
            return Err(CheckFault::SourceFragmentInvalid
                .at([&id], format!("invalid source station interval for {id:?}")));
        }
        let edge = edge_ordinal(revision, id).ok_or_else(|| {
            CheckFault::CompiledRouteBindingInconsistent
                .at([&id], format!("missing compiled source fragment {id:?}"))
        })?;
        if id == &part.lane {
            if internal(edge)
                || fragments
                    .get(&edge)
                    .is_none_or(|fragment| fragment.lane.id != lane.id)
            {
                return Err(CheckFault::CompiledRouteBindingInconsistent
                    .at([&id], format!("invalid retained source lane {id:?}")));
            }
        } else {
            insert(id, edge)?;
        }
    }
    for id in splice.connectors.values().flatten() {
        let edge = edge_ordinal(revision, id).ok_or_else(|| {
            CheckFault::CompiledRouteBindingInconsistent
                .at([&id], format!("missing compiled connector {id:?}"))
        })?;
        insert(id, edge)?;
    }
    Ok(generated)
}

pub(crate) fn build(
    source: &SumoNetwork,
    revision: &SharedNetworkRevision,
    profiles: &laneflow_static_network::ResolvedVehicleProfiles,
    population: &[PopulationRecord],
    arrivals: &Arrivals,
    cuts: &LaneCuts,
    splice: Option<&JunctionSplice>,
) -> Result<(Vec<Route>, Vec<PopulationTableRecord>)> {
    let network = Network::new_with_splice(revision, source, cuts, splice)?;
    let mut routes = Vec::new();
    let mut catalog = HashMap::new();
    let mut demand = HashMap::new();
    let mut records = Vec::with_capacity(population.len());
    for (rank, record) in population.iter().enumerate() {
        let position = arrivals.positions[rank];
        let road = &arrivals.roads[record
            .road_edge_ids
            .last()
            .expect("validated destination road")];
        let (profile_id, profile) = network.profile(profiles, record)?;
        // 车型相同才能复用尺寸和净空相关的寻路结果。缓存只活在当前配置集和路网内。
        let demand_key = (
            record.road_edge_ids.as_slice(),
            record.type_id.as_str(),
            position,
        );
        let (index, terminal) = if let Some(&bound) = demand.get(&demand_key) {
            bound
        } else {
            let path = network.expand(record, profile, position)?;
            let terminal = *path.edges.last().expect("completed route");
            let index = match catalog.entry((path.edges, path.windows)) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let index = routes.len();
                    let key = entry.key();
                    routes.push(network.catalog_route(
                        format!("{SUMO_ID_PREFIX}route-{index}"),
                        &key.0,
                        key.1.clone(),
                    )?);
                    *entry.insert(index)
                }
            };
            demand.insert(demand_key, (index, terminal));
            (index, terminal)
        };
        records.push(PopulationTableRecord {
            population_rank: record.population_rank,
            vehicle_id: record.vehicle_id.clone(),
            vehicle_profile_id: profile_id,
            depart_seconds: record.depart.to_string(),
            route_id: routes[index].id.clone(),
            road_edge_ids: record.road_edge_ids.clone(),
            source_file_ordinal: record.source_file_ordinal,
            source_vehicle_ordinal: record.source_vehicle_ordinal,
            arrival: Arrival {
                reference_lane_id: road.reference_lane.clone(),
                reference_length_mm: road.length_mm,
                lane_id: network.fragments[&terminal].lane.id.clone(),
                position_mm: position,
            },
        });
    }
    Ok((routes, records))
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::{
        catalog::registration_input,
        convert::{
            profiles::VehicleProfiles,
            routes::test_support::{RouteFixture, RouteFixtureKind, expected_final_chain},
            topology::{TopologyConvertOptions, convert_network_topology_with_tll_and_profiles},
        },
        output::{
            digest::sha256_digest, emit::junction_regeneration::SourcePart, geom::ReportSource,
        },
    };

    #[test]
    fn lateral_handoff_advances_clearance_only_by_the_end_station_difference() {
        let edge = LaneEdgeOrdinal::from_raw(0);
        // 清空目标在 11 m，当前片段在 10 m 结束，还欠 1 m。
        let mut path = Path {
            clearance: Clearance(Some(1_000)),
            ..Path::default()
        };
        // 横移到同样在 10 m 结束的平行片段，没有新增纵向距离。
        path.append_handoff(edge, 0);
        assert_eq!(path.clearance.owed_mm(), 1_000);
        assert!(!path.clearance.is_met());

        // 目标片段晚 2 m 结束时才算清空；再横移回早结束的片段，目标重新落到末端之后。
        let mut later = path.clone();
        later.append_handoff(edge, 2_000);
        assert!(later.clearance.is_met());
        later.append_handoff(edge, -2_000);
        assert_eq!(later.clearance.owed_mm(), 1_000);

        // 普通后继按全长推进。
        path.append_edges(&[edge], &[10_000]);
        assert!(path.clearance.is_met());

        // 没有待清空的目标时，横移不会凭空产生目标。
        let mut free = Path::default();
        free.append_handoff(edge, -5_000);
        assert_eq!(free.clearance, Clearance(None));
        assert!(free.clearance.is_met());
        assert!(Clearance(None) < Clearance(Some(-1)));
    }

    #[test]
    fn catalog_binds_generated_and_replayed_interiors_to_the_checked_revision() {
        let mut source = RouteFixture::new(RouteFixtureKind::Continuous).network();
        source
            .lanes
            .retain(|lane| lane.id != "B_1" && lane.id != ":J2_0_0");
        source.edges.retain(|edge| edge.id != ":J2_0");
        source.connections.retain(|connection| {
            connection.from_edge_id != ":J2_0"
                && !(connection.from_edge_id == "B" && connection.from_lane == 1)
        });
        for junction in &mut source.junctions {
            junction.int_lane_ids.retain(|lane| lane != ":J2_0_0");
        }
        let profiles = VehicleProfiles::explicit_xml(include_str!(
            "../../../tests/fixtures/minimal/vtypes.add.xml"
        ))
        .expect("vehicle profiles");
        let artifacts = convert_network_topology_with_tll_and_profiles(
            &source,
            &[],
            profiles.rows(),
            &TopologyConvertOptions::default(),
            ReportSource::xml_unverified(sha256_digest(b"route fixture")),
        )
        .expect("compile fixture");
        let revision = checked_revision(&artifacts.network_lfca).expect("checked fixture");

        // 在同一 LFCA 上区分已经脱离源车道列表的延续片段与新连接。
        source
            .lanes
            .retain(|lane| lane.id != ":J1_0_0" && lane.id != ":J2_1_0");
        let cuts = LaneCuts::default();
        let mut splice = JunctionSplice::default();
        splice
            .connectors
            .insert("turn".to_owned(), vec![":J2_1_0".to_owned()]);
        splice.source_parts.insert(
            ":J1_0_0".to_owned(),
            SourcePart {
                lane: "sumo:A_0".to_owned(),
                from_m: 10.0,
                to_m: 20.0,
            },
        );
        let network =
            Network::new_with_splice(&revision, &source, &cuts, Some(&splice)).expect("source map");
        let start = edge_ordinal(&revision, "sumo:A_0").expect("entry");
        let b = edge_ordinal(&revision, "sumo:B_0").expect("intermediate");
        let c = edge_ordinal(&revision, "sumo:C_0").expect("exit");
        let append = |from, exit| {
            revision
                .traffic()
                .route_steps(from, None, None)
                .expect("external entry")
                .find_map(|step| match step {
                    RouteStep::Maneuver { append_edges, .. }
                        if append_edges.last() == Some(&exit) =>
                    {
                        Some(append_edges)
                    }
                    _ => None,
                })
                .expect("compiled maneuver")
        };
        let mut edges = vec![start];
        edges.extend_from_slice(append(start, b));
        edges.extend_from_slice(append(b, c));
        let route = network
            .catalog_route("sumo:route-test".to_owned(), &edges, Vec::new())
            .expect("catalog all maneuver edges");
        assert_eq!(route.edge_ids, expected_final_chain());
        let class = passenger_class(&revision).expect("passenger class");
        registration_input(&revision, &route, [(class, None)])
            .expect("register catalog edge identities");
        assert_eq!(network.generated_ids.len(), 2);
        assert!(!network.fragments.contains_key(&edges[1]));
        assert!(!network.fragments.contains_key(&edges[3]));

        splice.source_parts.get_mut(":J1_0_0").expect("replay").to_m = 21.0;
        let error = match Network::new_with_splice(&revision, &source, &cuts, Some(&splice)) {
            Ok(_) => panic!("replay must stay within the authored station domain"),
            Err(error) => error,
        };
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::SourceFragmentInvalid),
            "{error}"
        );

        splice.source_parts.get_mut(":J1_0_0").expect("replay").to_m = 20.0;
        splice
            .connectors
            .insert("turn".to_owned(), vec!["C_0".to_owned()]);
        let error = match Network::new_with_splice(&revision, &source, &cuts, Some(&splice)) {
            Ok(_) => panic!("an exterior edge cannot become a connector alias"),
            Err(error) => error,
        };
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::GeneratedEdgeMismatch),
            "{error}"
        );
    }
}
