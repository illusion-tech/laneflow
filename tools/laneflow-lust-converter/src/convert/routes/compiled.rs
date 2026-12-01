//! 沿 DUE 的道路出现序列求解。路口和物理交接只读取同一份受检修订。

use super::{BoundPopulationRecord, RoutePopulationBundle};
use crate::{
    Error, Result,
    convert::population::PopulationRecord,
    output::{
        emit::{LUST_NAMESPACE, edge_key, id_key},
        model::{Route, RouteWindow},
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
    let checked = check_canonical_network_input(bytes, FormatLimits::HARD)
        .map_err(|e| invalid(format!("invalid network.lfca: {e:?}")))?;
    let options = SharedNetworkBuildOptions::new(
        SpatialBuildOption::Omit,
        SharedNetworkBuildLimits::new(2 << 30, 512 << 20),
    );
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

struct Network<'a> {
    revision: &'a SharedNetworkRevision,
    lanes: HashMap<LaneEdgeOrdinal, &'a SumoLane>,
    roads: HashMap<&'a str, Vec<LaneEdgeOrdinal>>,
    connections: HashSet<(&'a str, &'a str)>,
}
impl<'a> Network<'a> {
    fn new(revision: &'a SharedNetworkRevision, source: &'a SumoNetwork) -> Result<Self> {
        let mut lanes = HashMap::new();
        let mut roads = HashMap::<&str, Vec<_>>::new();
        for lane in &source.lanes {
            let Some(edge) = edge_ordinal(revision, &lane.laneflow_id()) else {
                // 归一化可焊除点状内部边。
                if lane.function_internal {
                    continue;
                }
                return Err(invalid(format!("missing compiled lane {:?}", lane.id)));
            };
            if lanes.insert(edge, lane).is_some() {
                return Err(invalid(format!("ambiguous compiled lane {:?}", lane.id)));
            }
            if !lane.function_internal {
                roads.entry(&lane.edge_id).or_default().push(edge);
            }
        }
        Ok(Self {
            revision,
            lanes,
            roads,
            connections: source
                .connections
                .iter()
                .map(|c| (c.from_edge_id.as_str(), c.to_edge_id.as_str()))
                .collect(),
        })
    }

    fn expand(&self, record: &PopulationRecord, class: ParticipantClassOrdinal) -> Result<Path> {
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
                        indices: vec![self.lanes[&edge].index],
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
            while let Some((edge, earliest, path)) = work.pop_front() {
                if next_road.is_none() && can_end_on_external_lane(self.revision, edge) {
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
                if let Some(next_road) = next_road {
                    for step in self
                        .revision
                        .traffic()
                        .route_steps(edge, Some(class))
                        .map_err(|e| fail(occurrence, &e.to_string()))?
                    {
                        let suffix = match &step {
                            RouteStep::Ordinary(to) => std::slice::from_ref(to),
                            RouteStep::Maneuver { append_edges, .. } => append_edges,
                        };
                        let Some(&exit) = suffix.last() else {
                            continue;
                        };
                        let dest = self
                            .lanes
                            .get(&exit)
                            .ok_or_else(|| fail(occurrence, "unknown compiled exit"))?;
                        if dest.edge_id != *next_road || dest.function_internal {
                            continue;
                        }
                        let mut candidate = path.clone();
                        candidate.edges.extend_from_slice(suffix);
                        candidate.indices.push(dest.index);
                        candidate.keep_best(exit, &mut next, self.revision);
                    }
                }
                let lane = self.lanes[&edge];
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
                        let Some(dest) = self.lanes.get(&to) else {
                            continue;
                        };
                        if lane.edge_id != dest.edge_id || dest.function_internal {
                            continue;
                        }
                        found.push(to);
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
                    let adjacent = self.lanes[to];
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
                    missing_material |= permits == Crossing::Allowed && !found.contains(to);
                }
            }
            if next.is_empty() {
                let reason = if unrepresented_rule {
                    "class-specific crossing permission cannot be represented"
                } else if missing_material {
                    "missing verified lane geometry or station mapping"
                } else if next_road.is_none() {
                    "no reachable destination lane without a stop line"
                } else {
                    "no permitted transition to the next road"
                };
                return Err(fail(occurrence, reason));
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
) -> Result<RoutePopulationBundle> {
    let network = Network::new(revision, source)?;
    let mut routes = Vec::new();
    let mut catalog = HashMap::new();
    let mut demand = HashMap::new();
    let mut records = Vec::with_capacity(population.len());
    for record in population {
        let profile = format!("{SUMO_ID_PREFIX}{}", record.type_id);
        let class = profile_class(revision, &profile)
            .ok_or_else(|| invalid(format!("unknown vehicle profile {profile:?}")))?;
        let demand_key = (record.road_edge_ids.as_slice(), class);
        let index = if let Some(&index) = demand.get(&demand_key) {
            index
        } else {
            let path = network.expand(record, class)?;
            let key = (path.edges, path.windows);
            let index = *catalog.entry(key.clone()).or_insert_with(|| {
                let index = routes.len();
                routes.push(Route {
                    id: format!("{SUMO_ID_PREFIX}route-{index}"),
                    edge_ids: key
                        .0
                        .iter()
                        .map(|e| network.lanes[e].laneflow_id())
                        .collect(),
                    handoffs: key.1,
                });
                index
            });
            demand.insert(demand_key, index);
            index
        };
        records.push(BoundPopulationRecord {
            population_rank: record.population_rank,
            vehicle_id: record.vehicle_id.clone(),
            vehicle_profile_id: profile,
            depart: record.depart,
            route_id: routes[index].id.clone(),
            road_edge_ids: record.road_edge_ids.clone(),
            source_file_ordinal: record.source_file_ordinal,
            source_vehicle_ordinal: record.source_vehicle_ordinal,
        });
    }
    Ok(RoutePopulationBundle { routes, records })
}
