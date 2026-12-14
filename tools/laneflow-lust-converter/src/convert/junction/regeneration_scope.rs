//! 路口重生成的来源使用方与联合编制范围。

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    CheckFault, Result,
    convert::arrival::Arrivals,
    output::model::Signals,
    sumo::{SUMO_ID_PREFIX, SumoLane, SumoNetwork, net::Crossing},
};

use super::NormalizedTopology;

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct OwnerScope {
    pub(crate) path_ids: BTreeSet<String>,
    pub(crate) lane_ids: BTreeSet<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct AttachmentScope {
    pub(crate) owner_id: String,
    pub(crate) path_ids: BTreeSet<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct LaneScope {
    pub(crate) road_id: String,
    /// 在车道起点一侧接入该车道的机动。所有使用方须共用一个接点。
    pub(crate) arrivals: Option<AttachmentScope>,
    /// 在车道终点一侧离开该车道的机动。所有使用方须共用一个接点。
    pub(crate) departures: Option<AttachmentScope>,
}

impl LaneScope {
    fn owners(&self) -> impl Iterator<Item = &str> {
        self.arrivals
            .iter()
            .chain(&self.departures)
            .map(|scope| scope.owner_id.as_str())
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct RoadScope {
    /// 包含未直接进入机动路径的兄弟车道。
    pub(crate) lane_ids: BTreeSet<String>,
    /// 距来源道路起点的绝对站位，不使用裁切后的相对站位。
    pub(crate) arrival_stations_mm: BTreeSet<u32>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct ComponentScope {
    pub(crate) owner_ids: BTreeSet<String>,
    pub(crate) path_ids: BTreeSet<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct StopScope {
    pub(crate) lane_id: String,
    pub(crate) owner_id: String,
    pub(crate) path_ids: BTreeSet<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum PendingDependency {
    /// 只有两端选定接点压缩同一保留片段时才需要联合选择。
    OppositeLaneEnds(String),
    /// 只有选定接点影响共同换道窗口时才需要联合选择。
    LaneChange { low_lane: String, high_lane: String },
    /// 来源道路的绝对到达站位须能在保留车道上发布并到达。
    RoadArrivals(String),
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct RegenerationScope {
    pub(crate) owners: BTreeMap<String, OwnerScope>,
    pub(crate) lanes: BTreeMap<String, LaneScope>,
    pub(crate) roads: BTreeMap<String, RoadScope>,
    pub(crate) controllers: BTreeMap<String, ComponentScope>,
    pub(crate) stop_lines: BTreeMap<String, StopScope>,
    pub(crate) pending: BTreeMap<PendingDependency, BTreeSet<String>>,
    required_links: BTreeMap<String, BTreeSet<String>>,
}

impl RegenerationScope {
    /// 从完整归一化拓扑收齐每次来源连接及其使用方。道路两端仅登记待核验关联。
    ///
    /// # Errors
    /// 来源连接未被完整索引、车道端与机动归属不符或控制绑定失配时拒绝。
    pub(crate) fn from_normalized(
        network: &SumoNetwork,
        topology: &NormalizedTopology,
        signals: &Signals,
        arrivals: &Arrivals,
    ) -> Result<Self> {
        let (mut scope, path_owners) = index_paths(network, topology, arrivals)?;
        scope.index_controls(signals, &path_owners)?;
        scope.index_pending(network);
        Ok(scope)
    }

    /// 按最小来源路口身份返回确定性分组。只有核验后确认的待验关联进入联合组。
    ///
    /// # Errors
    /// 确认项不属于本次来源索引时拒绝。
    pub(crate) fn components(
        &self,
        confirmed: &BTreeSet<PendingDependency>,
    ) -> Result<BTreeMap<String, ComponentScope>> {
        let mut links = self.required_links.clone();
        for dependency in confirmed {
            let owners = self.pending.get(dependency).ok_or_else(|| {
                CheckFault::RegenerationScopeInconsistent
                    .because(format!("unknown confirmed dependency {dependency:?}"))
            })?;
            link_owners(&mut links, owners);
        }
        let mut remaining: BTreeSet<_> = self.owners.keys().cloned().collect();
        let mut components = BTreeMap::new();
        while let Some(first) = remaining.pop_first() {
            let mut members = vec![first.clone()];
            let mut component = ComponentScope::default();
            while let Some(owner) = members.pop() {
                component
                    .path_ids
                    .extend(self.owners[&owner].path_ids.iter().cloned());
                if let Some(peers) = links.get(&owner) {
                    members.extend(peers.iter().filter(|id| remaining.remove(*id)).cloned());
                }
                component.owner_ids.insert(owner);
            }
            components.insert(first, component);
        }
        Ok(components)
    }

    fn index_controls(
        &mut self,
        signals: &Signals,
        path_owners: &BTreeMap<&str, &str>,
    ) -> Result<()> {
        let mut group_controllers = BTreeMap::new();
        for controller in &signals.controllers {
            for group in &controller.group_ids {
                if group_controllers
                    .insert(group.as_str(), controller.id.as_str())
                    .is_some()
                {
                    return Err(CheckFault::RegenerationScopeInconsistent.at(
                        [&group],
                        format!("signal group {group:?} has multiple controllers"),
                    ));
                }
            }
        }
        let stop_lanes: BTreeMap<_, _> = signals
            .stop_lines
            .iter()
            .map(|stop| (stop.id.as_str(), stop.edge_id.as_str()))
            .collect();
        if stop_lanes.len() != signals.stop_lines.len() {
            return Err(
                CheckFault::RegenerationScopeInconsistent.because("duplicate source stop line")
            );
        }
        for gate in &signals.maneuver_gates {
            let path = gate.maneuver_path_id.as_str();
            let owner = path_owners.get(path).ok_or_else(|| {
                CheckFault::RegenerationScopeInconsistent
                    .at([&path], format!("missing gate path {path:?}"))
            })?;
            let lane = stop_lanes.get(gate.stop_line_id.as_str()).ok_or_else(|| {
                CheckFault::RegenerationScopeInconsistent.at(
                    [&gate.stop_line_id],
                    format!("missing gate stop {:?}", gate.stop_line_id),
                )
            })?;
            let departures = self
                .lanes
                .get(*lane)
                .and_then(|lane| lane.departures.as_ref())
                .ok_or_else(|| {
                    CheckFault::RegenerationScopeInconsistent
                        .at([&lane], format!("missing stop approach {lane:?}"))
                })?;
            if !departures.path_ids.contains(path) || departures.owner_id != *owner {
                return Err(CheckFault::RegenerationScopeInconsistent.at(
                    [path, lane],
                    format!("gate path {path:?} does not depart from stop lane {lane:?}"),
                ));
            }
            self.stop_lines
                .entry(gate.stop_line_id.clone())
                .or_insert_with(|| StopScope {
                    lane_id: (*lane).to_owned(),
                    owner_id: (*owner).to_owned(),
                    path_ids: departures.path_ids.clone(),
                });
            let Some(group) = gate.signal_control.group_id() else {
                continue;
            };
            let controller = group_controllers.get(group).ok_or_else(|| {
                CheckFault::RegenerationScopeInconsistent
                    .at([&group], format!("unknown controller for group {group:?}"))
            })?;
            let scope = self
                .controllers
                .entry((*controller).to_owned())
                .or_default();
            scope.owner_ids.insert((*owner).to_owned());
            scope.path_ids.extend(departures.path_ids.iter().cloned());
        }
        for scope in self.controllers.values() {
            link_owners(&mut self.required_links, &scope.owner_ids);
        }
        Ok(())
    }

    fn index_pending(&mut self, network: &SumoNetwork) {
        for (id, lane) in &self.lanes {
            let owners: BTreeSet<_> = lane.owners().map(str::to_owned).collect();
            if owners.len() > 1 {
                self.pending
                    .insert(PendingDependency::OppositeLaneEnds(id.clone()), owners);
            }
        }
        for (id, road) in &self.roads {
            if road.arrival_stations_mm.is_empty() {
                continue;
            }
            let owners: BTreeSet<_> = road
                .lane_ids
                .iter()
                .flat_map(|lane| self.lanes[lane].owners())
                .map(str::to_owned)
                .collect();
            if owners.len() > 1 {
                self.pending
                    .insert(PendingDependency::RoadArrivals(id.clone()), owners);
            }
        }
        let mut by_road: BTreeMap<&str, Vec<&SumoLane>> = BTreeMap::new();
        for lane in network
            .lanes
            .iter()
            .filter(|lane| !lane.function_internal && self.roads.contains_key(&lane.edge_id))
        {
            by_road.entry(&lane.edge_id).or_default().push(lane);
        }
        for lanes in by_road.values_mut() {
            lanes.sort_by_key(|lane| lane.index);
            for adjacent in lanes.windows(2) {
                let [low, high] = [adjacent[0], adjacent[1]];
                if low.index.checked_add(1) != Some(high.index)
                    || !low.passenger.allowed
                    || !high.passenger.allowed
                    || (low.passenger.change_left == Crossing::PassengerDenied
                        && high.passenger.change_right == Crossing::PassengerDenied)
                {
                    continue;
                }
                let low_lane = low.laneflow_id();
                let high_lane = high.laneflow_id();
                let owners: BTreeSet<_> = self.lanes[&low_lane]
                    .owners()
                    .chain(self.lanes[&high_lane].owners())
                    .map(str::to_owned)
                    .collect();
                if owners.len() > 1 {
                    self.pending.insert(
                        PendingDependency::LaneChange {
                            low_lane,
                            high_lane,
                        },
                        owners,
                    );
                }
            }
        }
    }
}

fn index_paths<'src>(
    network: &SumoNetwork,
    topology: &'src NormalizedTopology,
    arrivals: &Arrivals,
) -> Result<(RegenerationScope, BTreeMap<&'src str, &'src str>)> {
    let movements: BTreeMap<_, _> = topology
        .movements
        .iter()
        .map(|movement| (movement.id.as_str(), movement))
        .collect();
    let external: BTreeMap<_, _> = network
        .edges
        .iter()
        .filter(|edge| !edge.function_internal)
        .map(|edge| (edge.id.as_str(), edge))
        .collect();
    let source_lanes: BTreeMap<_, _> = network
        .lanes
        .iter()
        .filter(|lane| !lane.function_internal)
        .map(|lane| (lane.laneflow_id(), lane))
        .collect();
    let mut owners: BTreeMap<String, OwnerScope> = BTreeMap::new();
    let mut lanes = BTreeMap::new();
    let mut roads: BTreeMap<String, RoadScope> = BTreeMap::new();
    let mut path_owners = BTreeMap::new();
    let mut internal_users: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for path in &topology.maneuver_paths {
        let movement = movements.get(path.movement_id.as_str()).ok_or_else(|| {
            CheckFault::RegenerationScopeInconsistent.at(
                [&path.movement_id],
                format!("missing movement {:?}", path.movement_id),
            )
        })?;
        let owner = movement.junction_id.as_str();
        let raw_owner = owner.strip_prefix(SUMO_ID_PREFIX).ok_or_else(|| {
            CheckFault::RegenerationScopeInconsistent
                .at([&owner], format!("invalid source junction {owner:?}"))
        })?;
        if path_owners.insert(path.id.as_str(), owner).is_some() {
            return Err(CheckFault::RegenerationScopeInconsistent
                .at([&path.id], format!("duplicate source path {:?}", path.id)));
        }
        let entry = source_lanes.get(&path.entry_edge_id).ok_or_else(|| {
            CheckFault::RegenerationScopeInconsistent.at(
                [&path.entry_edge_id],
                format!("unknown approach {:?}", path.entry_edge_id),
            )
        })?;
        let exit = source_lanes.get(&path.exit_edge_id).ok_or_else(|| {
            CheckFault::RegenerationScopeInconsistent.at(
                [&path.exit_edge_id],
                format!("unknown exit {:?}", path.exit_edge_id),
            )
        })?;
        let key = (
            entry.edge_id.clone(),
            entry.index,
            exit.edge_id.clone(),
            exit.index,
        );
        if entry.edge_id != movement.from_road_edge_id
            || exit.edge_id != movement.to_road_edge_id
            || external
                .get(entry.edge_id.as_str())
                .and_then(|edge| edge.to_junction_id.as_deref())
                != Some(raw_owner)
            || external
                .get(exit.edge_id.as_str())
                .and_then(|edge| edge.from_junction_id.as_deref())
                != Some(raw_owner)
            || topology.path_by_connection.get(&key) != Some(&path.id)
        {
            return Err(CheckFault::RegenerationScopeInconsistent.at(
                [&path.id],
                format!(
                    "invalid source connection binding {key:?} for {:?}",
                    path.id
                ),
            ));
        }
        let owner_scope = owners.entry(owner.to_owned()).or_default();
        owner_scope.path_ids.insert(path.id.clone());
        for (id, source, departing) in [
            (&path.entry_edge_id, entry, true),
            (&path.exit_edge_id, exit, false),
        ] {
            owner_scope.lane_ids.insert(id.clone());
            roads.entry(source.edge_id.clone()).or_default();
            let scope = lanes
                .entry(id.clone())
                .or_insert_with(|| lane_scope(source));
            let ends = if departing {
                &mut scope.departures
            } else {
                &mut scope.arrivals
            };
            let ends = ends.get_or_insert_with(|| AttachmentScope {
                owner_id: owner.to_owned(),
                path_ids: BTreeSet::new(),
            });
            if ends.owner_id != owner {
                return Err(CheckFault::LaneEndSharedByJunctions.at(
                    [&id],
                    format!("one end of lane {id:?} belongs to multiple source junctions"),
                ));
            }
            ends.path_ids.insert(path.id.clone());
        }
        for id in &path.internal_edge_ids {
            internal_users
                .entry(id)
                .or_default()
                .insert(owner.to_owned());
        }
    }
    let mut source_count = 0;
    for connection in &network.connections {
        if external.contains_key(connection.from_edge_id.as_str())
            && external.contains_key(connection.to_edge_id.as_str())
        {
            let key = (
                connection.from_edge_id.clone(),
                connection.from_lane,
                connection.to_edge_id.clone(),
                connection.to_lane,
            );
            if !topology.path_by_connection.contains_key(&key) {
                return Err(CheckFault::SourceConnectionUncovered
                    .because(format!("missing normalized source connection {key:?}")));
            }
            source_count += 1;
        }
    }
    if source_count != path_owners.len() || path_owners.len() != topology.path_by_connection.len() {
        return Err(CheckFault::SourceConnectionUncovered.because(format!(
            "source coverage mismatch: {source_count} connections, {} normalized paths, {} connection bindings",
            path_owners.len(),
            topology.path_by_connection.len()
        )));
    }
    for (id, lane) in source_lanes {
        if let Some(road) = roads.get_mut(&lane.edge_id) {
            road.lane_ids.insert(id.clone());
            lanes.entry(id).or_insert_with(|| lane_scope(lane));
        }
    }
    for (id, request) in &arrivals.roads {
        if let Some(road) = roads.get_mut(id) {
            road.arrival_stations_mm
                .extend(request.vehicles_at.keys().copied());
        }
    }
    let mut required_links = BTreeMap::new();
    for users in internal_users.values() {
        link_owners(&mut required_links, users);
    }
    Ok((
        RegenerationScope {
            owners,
            lanes,
            roads,
            controllers: BTreeMap::new(),
            stop_lines: BTreeMap::new(),
            pending: BTreeMap::new(),
            required_links,
        },
        path_owners,
    ))
}

fn lane_scope(lane: &SumoLane) -> LaneScope {
    LaneScope {
        road_id: lane.edge_id.clone(),
        arrivals: None,
        departures: None,
    }
}

fn link_owners(links: &mut BTreeMap<String, BTreeSet<String>>, owners: &BTreeSet<String>) {
    let Some(first) = owners.first() else { return };
    for other in owners.iter().skip(1) {
        links
            .entry(first.clone())
            .or_default()
            .insert(other.clone());
        links
            .entry(other.clone())
            .or_default()
            .insert(first.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        convert::{
            arrival::DestinationRoad,
            junction::{StubWeldGate, normalize_junctions},
        },
        output::model::{ManeuverGate, SignalControl, SignalController, StopLine},
        sumo::parse_sumo_network_xml,
    };

    fn source() -> SumoNetwork {
        parse_sumo_network_xml(r#"<net version="0.27">
        <location netOffset="0.00,0.00" convBoundary="0.00,0.00,80.00,20.00"/>
        <edge id="in" from="X" to="A"><lane id="in_0" index="0" speed="5" length="20" shape="0,0 20,0"/></edge>
        <edge id="ab" from="A" to="B"><lane id="ab_0" index="0" speed="5" length="20" shape="20,0 40,0"/><lane id="ab_1" index="1" speed="5" length="20" shape="20,0 40,0"/></edge>
        <edge id="bc" from="B" to="C"><lane id="bc_0" index="0" speed="5" length="20" shape="40,0 60,0"/></edge>
        <edge id="out" from="C" to="Y"><lane id="out_0" index="0" speed="5" length="20" shape="60,0 80,0"/></edge>
        <junction id="X" type="dead_end" incLanes="" intLanes=""/>
        <junction id="A" type="priority" incLanes="in_0" intLanes=""/>
        <junction id="B" type="priority" incLanes="ab_0 ab_1" intLanes=""/>
        <junction id="C" type="priority" incLanes="bc_0" intLanes=""/>
        <junction id="Y" type="dead_end" incLanes="out_0" intLanes=""/>
        <connection from="in" to="ab" fromLane="0" toLane="0"/>
        <connection from="in" to="ab" fromLane="0" toLane="1"/>
        <connection from="ab" to="bc" fromLane="0" toLane="0"/>
        <connection from="ab" to="bc" fromLane="1" toLane="0"/>
        <connection from="bc" to="out" fromLane="0" toLane="0"/>
        </net>"#).unwrap()
    }

    fn signals() -> Signals {
        Signals {
            stop_lines: Vec::new(),
            maneuver_gates: Vec::new(),
            groups: Vec::new(),
            controllers: Vec::new(),
        }
    }

    #[test]
    fn source_lane_ends_and_arrival_leave_unconfirmed_owners_independent() {
        let network = source();
        let mut topology = normalize_junctions(&network, &StubWeldGate::BlockedDomain).unwrap();
        let arrivals = Arrivals {
            roads: BTreeMap::from([(
                "ab".to_owned(),
                DestinationRoad {
                    reference_lane: "ab_0".to_owned(),
                    length_mm: 20_000,
                    vehicles_at: BTreeMap::from([(3_965, vec!["vehicle".to_owned()])]),
                },
            )]),
            positions: vec![3_965],
        };
        let scope =
            RegenerationScope::from_normalized(&network, &topology, &signals(), &arrivals).unwrap();
        assert_eq!(
            scope.roads["ab"].arrival_stations_mm,
            BTreeSet::from([3_965])
        );
        assert_eq!(
            scope.roads["ab"].lane_ids,
            BTreeSet::from(["sumo:ab_0".to_owned(), "sumo:ab_1".to_owned()])
        );
        assert_eq!(
            scope.lanes["sumo:ab_0"].arrivals.as_ref().unwrap().owner_id,
            "sumo:A"
        );
        assert_eq!(
            scope.lanes["sumo:ab_0"]
                .departures
                .as_ref()
                .unwrap()
                .owner_id,
            "sumo:B"
        );
        assert_eq!(
            scope.lanes["sumo:bc_0"]
                .arrivals
                .as_ref()
                .unwrap()
                .path_ids
                .len(),
            2
        );
        assert_eq!(scope.components(&BTreeSet::new()).unwrap().len(), 3);
        assert_eq!(
            scope.pending[&PendingDependency::RoadArrivals("ab".to_owned())],
            BTreeSet::from(["sumo:A".to_owned(), "sumo:B".to_owned()])
        );
        let confirmed = PendingDependency::OppositeLaneEnds("sumo:ab_0".to_owned());
        let components = scope.components(&BTreeSet::from([confirmed])).unwrap();
        assert_eq!(components.len(), 2);
        assert_eq!(
            components["sumo:A"].owner_ids,
            BTreeSet::from(["sumo:A".to_owned(), "sumo:B".to_owned()])
        );
        assert_eq!(components["sumo:A"].path_ids.len(), 4);
        assert!(scope.pending.contains_key(&PendingDependency::LaneChange {
            low_lane: "sumo:ab_0".to_owned(),
            high_lane: "sumo:ab_1".to_owned()
        }));

        topology.maneuver_paths.reverse();
        let reordered =
            RegenerationScope::from_normalized(&network, &topology, &signals(), &arrivals).unwrap();
        assert_eq!(reordered, scope);
        let omitted = topology.maneuver_paths.pop().unwrap();
        topology
            .path_by_connection
            .retain(|_, id| *id != omitted.id);
        let error = RegenerationScope::from_normalized(&network, &topology, &signals(), &arrivals)
            .unwrap_err();
        assert_eq!(
            error.check_fault().map(|(fault, _)| fault),
            Some(CheckFault::SourceConnectionUncovered),
            "{error}"
        );
    }

    #[test]
    fn controller_closes_over_separate_owners_and_all_stop_users() {
        let network = source();
        let topology = normalize_junctions(&network, &StubWeldGate::BlockedDomain).unwrap();
        let mut signals = signals();
        signals.controllers.push(SignalController {
            id: "joined-controller".to_owned(),
            kind: "static",
            offset_ms: 0,
            group_ids: vec!["joined-group".to_owned()],
            phases: Vec::new(),
        });
        for (i, lane) in ["sumo:in_0", "sumo:bc_0"].into_iter().enumerate() {
            let path = topology
                .maneuver_paths
                .iter()
                .find(|path| path.entry_edge_id == lane)
                .unwrap();
            let stop = format!("stop-{i}");
            signals.stop_lines.push(StopLine {
                id: stop.clone(),
                edge_id: lane.to_owned(),
                location: "edgeEnd",
            });
            signals.maneuver_gates.push(ManeuverGate {
                id: format!("gate-{i}"),
                maneuver_path_id: path.id.clone(),
                transition_index: 0,
                stop_line_id: stop,
                signal_control: SignalControl::Group {
                    group_id: "joined-group".to_owned(),
                },
            });
        }
        let scope =
            RegenerationScope::from_normalized(&network, &topology, &signals, &Arrivals::default())
                .unwrap();
        assert_eq!(scope.stop_lines["stop-0"].path_ids.len(), 2);
        assert_eq!(scope.controllers["joined-controller"].path_ids.len(), 3);
        let components = scope.components(&BTreeSet::new()).unwrap();
        assert_eq!(components.len(), 2);
        assert_eq!(
            components["sumo:A"].owner_ids,
            BTreeSet::from(["sumo:A".to_owned(), "sumo:C".to_owned()])
        );
        assert_eq!(components["sumo:B"].path_ids.len(), 2);
    }
}
