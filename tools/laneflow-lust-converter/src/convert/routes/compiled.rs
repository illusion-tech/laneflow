//! 沿 DUE 的道路出现序列求解。路口和物理交接只读取同一份受检修订。

use crate::{
    Error, Result,
    convert::{arrival::Arrivals, population::PopulationRecord},
    output::{
        emit::{LUST_NAMESPACE, LaneCuts, edge_key, id_key},
        model::{Arrival, PopulationTableRecord, Route, RouteWindow},
    },
    sumo::{SUMO_ID_PREFIX, SumoLane, SumoNetwork},
};
use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_runtime::StableRouteHandoffWindow;
use laneflow_static_contract::{
    EntityKind, LaneEdgeId, LaneEdgeOrdinal, ParticipantClassOrdinal, VehicleProfileId,
};
use laneflow_static_network::{
    RouteStep, SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision,
    SpatialBuildOption, build_shared_network_revision, vehicle::HandoffTargetsError,
};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

pub(crate) fn checked_revision(bytes: &[u8]) -> Result<Arc<SharedNetworkRevision>> {
    checked_revision_with_spatial(bytes, SpatialBuildOption::Omit)
}

pub(crate) fn checked_revision_with_spatial(
    bytes: &[u8],
    spatial: SpatialBuildOption,
) -> Result<Arc<SharedNetworkRevision>> {
    let checked = check_canonical_network_input(bytes, FormatLimits::HARD)
        .map_err(|e| invalid(format!("invalid network.lfca: {e:?}")))?;
    let options =
        SharedNetworkBuildOptions::new(spatial, SharedNetworkBuildLimits::new(2 << 30, 512 << 20));
    build_shared_network_revision(checked, options)
        .map_err(|e| invalid(format!("cannot build shared network: {e:?}")))
}

pub(crate) fn invalid(message: String) -> Error {
    Error::Validation {
        stage: "routes",
        message,
    }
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
    let id = derive_canonical_stable_id_v1(EntityKind::LaneEdge, LUST_NAMESPACE, &edge_key(source))
        .ok()?;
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

pub(crate) fn profile_class(
    revision: &SharedNetworkRevision,
    source: &str,
) -> Option<ParticipantClassOrdinal> {
    let id =
        derive_canonical_stable_id_v1(EntityKind::VehicleProfile, LUST_NAMESPACE, &id_key(source))
            .ok()?;
    let ordinal = revision
        .identity()
        .ordinal(VehicleProfileId::from_untyped(id))?;
    Some(
        revision
            .traffic()
            .relations()
            .vehicle_profile(ordinal)?
            .class(),
    )
}

#[derive(Clone, Default)]
struct Path {
    edges: Vec<LaneEdgeOrdinal>,
    indices: Vec<u32>,
    windows: Vec<RouteWindow>,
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
        candidates: &mut HashMap<LaneEdgeOrdinal, Self>,
        revision: &SharedNetworkRevision,
    ) {
        if candidates
            .get(&edge)
            .is_none_or(|prev| self.compare(prev, revision).is_lt())
        {
            candidates.insert(edge, self);
        }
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
                return Err(invalid(format!("missing compiled lane {:?}", lane.id)));
            };
            let mut head = tail;
            for cut in cuts.lane(&source_id).iter().rev() {
                let id = format!("{SUMO_ID_PREFIX}{}", cut.key);
                let edge = edge_ordinal(revision, &id)
                    .ok_or_else(|| invalid(format!("missing compiled cut {id:?}")))?;
                if cut.is_arrival {
                    mapped.insert((lane.id.as_str(), cut.position_mm));
                }
                let fragment = Fragment {
                    lane,
                    id,
                    cut: Some((cut.position_mm, head)),
                };
                if fragments.insert(edge, fragment).is_some() {
                    return Err(invalid(format!("ambiguous compiled cut on {source_id:?}")));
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
                return Err(invalid(format!("ambiguous compiled lane {:?}", lane.id)));
            }
            if !lane.function_internal {
                roads.entry(&lane.edge_id).or_default().push(head);
            }
        }
        Ok(Self {
            revision,
            fragments,
            mapped,
            roads,
            connections: source
                .connections
                .iter()
                .map(|c| (c.from_edge_id.as_str(), c.to_edge_id.as_str()))
                .collect(),
        })
    }

    fn profile(&self, record: &PopulationRecord) -> Result<(String, ParticipantClassOrdinal)> {
        let profile = format!("{SUMO_ID_PREFIX}{}", record.type_id);
        let class = profile_class(self.revision, &profile)
            .ok_or_else(|| invalid(format!("unknown vehicle profile {profile:?}")))?;
        Ok((profile, class))
    }

    fn catalog_route(
        &self,
        id: String,
        edges: &[LaneEdgeOrdinal],
        handoffs: Vec<RouteWindow>,
    ) -> Route {
        Route {
            id,
            edge_ids: edges.iter().map(|e| self.fragments[e].id.clone()).collect(),
            handoffs,
        }
    }

    pub(crate) fn expand_record(
        &self,
        record: &PopulationRecord,
        position: u32,
    ) -> Result<(Route, ParticipantClassOrdinal)> {
        let (_, class) = self.profile(record)?;
        let path = self.expand(record, class, position)?;
        Ok((
            self.catalog_route(record.vehicle_id.clone(), &path.edges, path.windows),
            class,
        ))
    }

    fn expand(
        &self,
        record: &PopulationRecord,
        class: ParticipantClassOrdinal,
        position: u32,
    ) -> Result<Path> {
        let roads = &record.road_edge_ids;
        let fail = |index: usize, reason: &str| {
            invalid(format!(
                "vehicle {:?}, road occurrence {index} {:?}: {reason}",
                record.vehicle_id,
                roads.get(index)
            ))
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
            {
                arrived.insert(
                    edge,
                    Path {
                        edges: vec![edge],
                        indices: vec![self.fragments[&edge].lane.index],
                        windows: Vec::new(),
                    },
                );
            }
        }
        if arrived.is_empty() {
            return Err(fail(0, "no permitted departure lane"));
        }
        for (occurrence, road) in roads.iter().enumerate() {
            let next_road = roads.get(occurrence + 1);
            if let Some(dest) = next_road
                && !self.connections.contains(&(road.as_str(), dest.as_str()))
            {
                return Err(fail(
                    occurrence,
                    &format!("missing source connection to {dest:?}"),
                ));
            }
            let mut next = HashMap::<LaneEdgeOrdinal, Path>::new();
            let mut seen = HashMap::<LaneEdgeOrdinal, Vec<(u64, Path)>>::new();
            let mut work: VecDeque<_> = arrived
                .into_iter()
                .map(|(edge, path)| (edge, 0u64, path))
                .collect();
            let mut missing_material = false;
            let mut unrepresented_rule = false;
            let mut missing_arrival = false;
            while let Some((edge, earliest, path)) = work.pop_front() {
                let fragment = &self.fragments[&edge];
                let lane = fragment.lane;
                if next_road.is_none()
                    && self.mapped.contains(&(lane.id.as_str(), position))
                    && fragment.cut.is_some_and(|(p, _)| p == position)
                    && can_end_on_external_lane(self.revision, edge)
                {
                    // 对这个前缀，继续横移只会增加次数。其他前缀仍可换到合法终点。
                    path.keep_best(edge, &mut next, self.revision);
                    continue;
                }
                let at = seen.entry(edge).or_default();
                // 同到达边上，代价和可达站位都不劣的前缀可替代另一前缀。
                if at.iter().any(|(s, p)| {
                    *s <= earliest && p.compare(&path, self.revision) != Ordering::Greater
                }) {
                    continue;
                }
                at.retain(|(s, p)| {
                    *s < earliest || path.compare(p, self.revision) == Ordering::Greater
                });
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
                    .route_steps(edge, Some(class))
                    .map_err(|e| fail(occurrence, &e.to_string()))?
                {
                    if let RouteStep::Ordinary(to) = &step
                        && fragment.cut.is_some_and(|(_, next)| next == *to)
                    {
                        let mut candidate = path.clone();
                        candidate.edges.push(*to);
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
                    candidate.edges.extend_from_slice(suffix);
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
                            let mut candidate = path.clone();
                            candidate.edges.push(to);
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
                let reason = if missing_arrival {
                    "missing verified arrival station mapping"
                } else if unrepresented_rule {
                    "class-specific crossing permission cannot be represented"
                } else if missing_material {
                    "missing verified lane geometry or station mapping"
                } else if next_road.is_none() {
                    "no permitted path to the requested arrival cut"
                } else {
                    "no permitted transition to the next road"
                };
                return Err(fail(
                    occurrence,
                    &format!("{reason} (arrival {position} mm)"),
                ));
            }
            arrived = next;
        }
        arrived
            .into_values()
            .min_by(|a, b| a.compare(b, self.revision))
            .ok_or_else(|| fail(0, "no complete route"))
    }
}

pub(crate) fn build(
    source: &SumoNetwork,
    revision: &SharedNetworkRevision,
    population: &[PopulationRecord],
    arrivals: &Arrivals,
    cuts: &LaneCuts,
) -> Result<(Vec<Route>, Vec<PopulationTableRecord>)> {
    let network = Network::new(revision, source, cuts)?;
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
        let (profile, class) = network.profile(record)?;
        let demand_key = (record.road_edge_ids.as_slice(), class, position);
        let (index, terminal) = if let Some(&bound) = demand.get(&demand_key) {
            bound
        } else {
            let path = network.expand(record, class, position)?;
            let terminal = *path.edges.last().expect("completed route");
            let key = (path.edges, path.windows);
            let index = *catalog.entry(key.clone()).or_insert_with(|| {
                let index = routes.len();
                routes.push(network.catalog_route(
                    format!("{SUMO_ID_PREFIX}route-{index}"),
                    &key.0,
                    key.1,
                ));
                index
            });
            demand.insert(demand_key, (index, terminal));
            (index, terminal)
        };
        records.push(PopulationTableRecord {
            population_rank: record.population_rank,
            vehicle_id: record.vehicle_id.clone(),
            vehicle_profile_id: profile,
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
