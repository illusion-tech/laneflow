//! SUMO 内部结点的接近对手和实体占用证据。

use std::collections::{BTreeSet, HashMap};

use crate::sumo::net::SumoJunction;

use super::{
    ManeuverPath, NormalizedTopology, RequestBindings, SUMO_ID_PREFIX, SumoNetwork, request_bit,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceContinuationEvidence<'a> {
    /// 规范化机动无内部结点且来源未要求内部续行。
    Absent,
    /// 来源缺失或无法绑定到实际续行。
    Unbound,
    /// 依机动方向排列的来源内部结点。显式无对手的结点也保留。
    Complete(&'a [SourceContinuation]),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceContinuation {
    pub junction_id: String,
    pub preceding_lane_id: String,
    pub continuation_lane_id: String,
    pub approach_path_ids: Vec<String>,
    pub occupied_lanes: Vec<SourceOccupiedLane>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceOccupiedLane {
    pub path_id: String,
    pub lane_id: String,
}

#[derive(Clone, Debug)]
pub(super) enum BoundContinuations {
    Unbound,
    Complete(Vec<SourceContinuation>),
}

struct Link<'a> {
    via: Option<&'a str>,
    to: Option<&'a str>,
}

#[derive(Clone, Copy)]
struct SourcePath<'a> {
    path: &'a ManeuverPath,
    welded_stub: Option<&'a str>,
}

impl<'a> SourcePath<'a> {
    fn internal_lanes(self) -> impl Iterator<Item = &'a str> {
        self.path
            .internal_edge_ids
            .iter()
            .filter_map(|lane| raw_id(lane))
            .chain(self.welded_stub)
    }
}

struct SourceLinks<'a> {
    outgoing: HashMap<&'a str, Vec<Link<'a>>>,
    owners: HashMap<&'a str, Option<SourcePath<'a>>>,
}

pub(super) fn bind(
    network: &SumoNetwork,
    topology: &NormalizedTopology,
    requests: &RequestBindings,
) -> HashMap<String, BoundContinuations> {
    let helpers: HashMap<_, _> = network
        .junctions
        .iter()
        .filter(|junction| junction.junction_type == "internal")
        .map(|junction| (junction.id.as_str(), junction))
        .collect();
    if helpers.is_empty() {
        return HashMap::new();
    }
    let links = SourceLinks::new(network, topology, requests);
    let mut evidence = HashMap::new();
    for path in &topology.maneuver_paths {
        let mut stages = Vec::new();
        for (index, lane) in path.internal_edge_ids.iter().enumerate() {
            let Some(helper) = raw_id(lane).and_then(|lane| helpers.get(lane)) else {
                continue;
            };
            let preceding = index
                .checked_sub(1)
                .and_then(|i| raw_id(&path.internal_edge_ids[i]));
            let Some(stage) =
                preceding.and_then(|preceding| links.bind_stage(path, preceding, helper, requests))
            else {
                evidence.insert(path.id.clone(), BoundContinuations::Unbound);
                break;
            };
            stages.push(stage);
        }
        if !stages.is_empty() {
            evidence
                .entry(path.id.clone())
                .or_insert(BoundContinuations::Complete(stages));
        }
    }
    evidence
}

impl<'a> SourceLinks<'a> {
    fn new(
        network: &'a SumoNetwork,
        topology: &'a NormalizedTopology,
        requests: &'a RequestBindings,
    ) -> Self {
        let lanes: HashMap<_, _> = network
            .lanes
            .iter()
            .map(|lane| ((lane.edge_id.as_str(), lane.index), lane.id.as_str()))
            .collect();
        let mut outgoing: HashMap<_, Vec<_>> =
            lanes.values().map(|&lane| (lane, Vec::new())).collect();
        for connection in &network.connections {
            if let Some(from) = lanes.get(&(connection.from_edge_id.as_str(), connection.from_lane))
            {
                let via = connection.via_lane_ids.first().map(String::as_str);
                let to = lanes
                    .get(&(connection.to_edge_id.as_str(), connection.to_lane))
                    .copied();
                outgoing
                    .get_mut(from)
                    .expect("known lane in outgoing map")
                    .push(Link { via, to });
            }
        }

        let mut owners = HashMap::new();
        for path in &topology.maneuver_paths {
            // 对没有已发射内边的机动，只有通过原请求绑定核验的已焊接点状
            // stub 才能作为来源内边。它仍可出现在对手机动的内结点声明中。
            let welded_stub = if path.internal_edge_ids.is_empty() {
                requests
                    .binding(&path.id)
                    .and_then(|row| raw_id(&row.internal_lane_id))
            } else {
                None
            };
            let source = SourcePath { path, welded_stub };
            for lane in source.internal_lanes() {
                owners
                    .entry(lane)
                    .and_modify(|owner| *owner = None)
                    .or_insert(Some(source));
            }
        }
        Self { outgoing, owners }
    }

    fn bind_stage(
        &self,
        path: &ManeuverPath,
        preceding: &str,
        helper: &SumoJunction,
        requests: &RequestBindings,
    ) -> Option<SourceContinuation> {
        let (entry, opponents) = helper.inc_lane_ids.split_first()?;
        let [link] = self.outgoing.get(preceding)?.as_slice() else {
            return None;
        };
        let owner = (*self.owners.get(helper.id.as_str())?)?;
        if !helper.int_lanes_declared
            || entry != preceding
            || link.via != Some(helper.id.as_str())
            || owner.path.id != path.id
            || !link.connects(owner, preceding)
        {
            return None;
        }

        let row = requests.binding(&path.id)?;
        let listed: BTreeSet<_> = helper.int_lane_ids.iter().map(String::as_str).collect();
        let mut approach = BTreeSet::new();
        let mut occupancy = BTreeSet::new();
        for opponent in opponents {
            for link in self.outgoing.get(opponent.as_str())? {
                let Some(via) = link.via.filter(|via| listed.contains(via)) else {
                    continue;
                };
                let foe = (*self.owners.get(via)?)?;
                if !link.connects(foe, opponent) || foe.path.id == path.id {
                    return None;
                }
                if requests.binding(&foe.path.id)?.junction_id != row.junction_id {
                    return None;
                }
                approach.insert(foe.path.id.as_str());
            }
        }
        for lane in listed {
            let foe = (*self.owners.get(lane)?)?;
            let foe_row = requests.binding(&foe.path.id)?;
            if foe.path.id == path.id || foe_row.junction_id != row.junction_id {
                return None;
            }
            let outgoing = self.outgoing.get(lane)?;
            if outgoing.is_empty() {
                return None;
            }
            // SUMO 0.27 保留对手的续行后段。对手在其续行前段时，仍须有
            // 主请求的优先声明才计入占用。该条件不参与接近对手的筛选。
            for link in outgoing {
                if !link.connects(foe, lane) {
                    return None;
                }
                occupancy.insert((foe.path.id.as_str(), link.via.unwrap_or(lane)));
                if link.via.is_some() && request_bit(&row.response, foe_row.index) {
                    occupancy.insert((foe.path.id.as_str(), lane));
                }
            }
        }
        Some(SourceContinuation {
            junction_id: format!("{SUMO_ID_PREFIX}{}", helper.id),
            preceding_lane_id: format!("{SUMO_ID_PREFIX}{preceding}"),
            continuation_lane_id: format!("{SUMO_ID_PREFIX}{}", helper.id),
            approach_path_ids: approach.into_iter().map(str::to_owned).collect(),
            occupied_lanes: occupancy
                .into_iter()
                .map(|(path_id, lane)| SourceOccupiedLane {
                    path_id: path_id.to_owned(),
                    lane_id: format!("{SUMO_ID_PREFIX}{lane}"),
                })
                .collect(),
        })
    }
}

impl Link<'_> {
    fn connects(&self, source: SourcePath<'_>, from: &str) -> bool {
        if self.to != raw_id(&source.path.exit_edge_id) {
            return false;
        }
        let mut lanes = source.internal_lanes();
        if raw_id(&source.path.entry_edge_id) == Some(from) || lanes.any(|lane| lane == from) {
            self.via == lanes.next()
        } else {
            false
        }
    }
}

fn raw_id(id: &str) -> Option<&str> {
    id.strip_prefix(SUMO_ID_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        convert::junction::{StubWeldGate, normalize_junctions},
        sumo::parse_sumo_network_xml,
    };

    #[test]
    fn binds_only_links_with_listed_via_and_requires_the_ordered_predecessor() {
        let fixture = include_str!("../../../../tests/fixtures/minimal/t-junction.net.xml")
            .replace(
                r#"<edge id=":J_1" function="internal">"#,
                r#"<edge id=":J_2" function="internal"><lane id=":J_2_0" index="0" speed="13.89" length="5" shape="6811.88,5727.52 6816.88,5727.52"/></edge>
    <edge id=":J_1" function="internal">"#,
            )
            .replace(r#"intLanes=":J_0_0 :J_1_0""#, r#"intLanes=":J_2_0 :J_1_0""#)
            .replace(
                r#"<request index="0" response="00" foes="00" cont="0"/>"#,
                r#"<request index="0" response="00" foes="00" cont="1"/>"#,
            )
            .replace(
                r#"<connection from=":J_0" to="east" fromLane="0" toLane="0" dir="s" state="M"/>"#,
                r#"<connection from=":J_0" to="east" fromLane="0" toLane="0" via=":J_2_0"/>
    <connection from=":J_2" to="east" fromLane="0" toLane="0"/>"#,
            )
            .replace(
                r#"<connection from="west" to="east""#,
                r#"<junction id=":J_2_0" type="internal" incLanes=":J_0_0 west_0" intLanes=":J_1_0"/>
    <connection from="west" to="east""#,
            );
        let check = |xml: &str| {
            let network = parse_sumo_network_xml(xml).unwrap();
            let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted).unwrap();
            let east =
                topology.path_by_connection[&("west".to_owned(), 0, "east".to_owned(), 0)].clone();
            let south =
                topology.path_by_connection[&("west".to_owned(), 0, "south".to_owned(), 0)].clone();
            (
                RequestBindings::new(&network, &topology),
                east,
                south,
                topology.dropped_stub_lane_ids.contains(":J_1_0"),
            )
        };
        let (bindings, east, south, welded) = check(&fixture);
        assert!(!welded);
        assert_eq!(
            bindings.source_continuation(&south),
            SourceContinuationEvidence::Absent
        );
        assert_eq!(
            bindings.source_yield(&east).unwrap().yield_to,
            Vec::<&str>::new()
        );
        let expected = SourceContinuation {
            junction_id: "sumo::J_2_0".to_owned(),
            preceding_lane_id: "sumo::J_0_0".to_owned(),
            continuation_lane_id: "sumo::J_2_0".to_owned(),
            approach_path_ids: vec![south.clone()],
            occupied_lanes: vec![SourceOccupiedLane {
                path_id: south.clone(),
                lane_id: "sumo::J_1_0".to_owned(),
            }],
        };
        assert_eq!(
            bindings.source_continuation(&east),
            SourceContinuationEvidence::Complete(std::slice::from_ref(&expected))
        );
        let (bindings, east, _, _) =
            check(&fixture.replace(r#"incLanes=":J_0_0 west_0""#, r#"incLanes="west_0 :J_0_0""#));
        assert_eq!(
            bindings.source_continuation(&east),
            SourceContinuationEvidence::Unbound
        );

        let (bindings, east, _, _) = check(&fixture.replace(
            r#"incLanes=":J_0_0 west_0" intLanes=":J_1_0""#,
            r#"incLanes=":J_0_0" intLanes="""#,
        ));
        let SourceContinuationEvidence::Complete([stage]) = bindings.source_continuation(&east)
        else {
            panic!("explicit stage with no opponents was not bound");
        };
        assert!(stage.approach_path_ids.is_empty());
        assert!(stage.occupied_lanes.is_empty());

        let (bindings, east, _, _) = check(&fixture.replace(
            r#"incLanes=":J_0_0 west_0" intLanes=":J_1_0""#,
            r#"incLanes=":J_0_0""#,
        ));
        assert_eq!(
            bindings.source_continuation(&east),
            SourceContinuationEvidence::Unbound
        );

        // 焊接后南向机动没有已发射内边，其原始点状车道仍是续行来源对手。
        let mut weld_fixture = fixture.replace(
            r#"shape="6816.88,5717.52 6816.88,5697.52""#,
            r#"shape="6806.88,5727.52 6816.88,5697.52""#,
        );
        let lane_attributes = weld_fixture.find(r#"length="15.71" shape="#).unwrap();
        let lane_end = lane_attributes + weld_fixture[lane_attributes..].find("/>").unwrap();
        weld_fixture.replace_range(
            lane_attributes..lane_end,
            r#"length="0.10" shape="6806.88,5727.52 6806.89,5727.52""#,
        );
        let (bindings, east, welded_south, welded) = check(&weld_fixture);
        assert!(welded);
        let welded_expected = SourceContinuation {
            approach_path_ids: vec![welded_south.clone()],
            occupied_lanes: vec![SourceOccupiedLane {
                path_id: welded_south,
                lane_id: "sumo::J_1_0".to_owned(),
            }],
            ..expected
        };
        assert_eq!(
            bindings.source_continuation(&east),
            SourceContinuationEvidence::Complete(&[welded_expected])
        );
    }

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3"]
    fn pinned_lust_continuations_distinguish_approach_and_occupancy() {
        let source = std::env::var_os("LUST_SOURCE_DIR").expect("LUST_SOURCE_DIR");
        let fixed =
            crate::source::verify::prepare_verified_lust_inputs(&std::path::PathBuf::from(source))
                .expect("verify fixed LuST source");
        let network = parse_sumo_network_xml(fixed.net_xml()).expect("parse fixed LuST network");
        let topology = normalize_junctions(
            &network,
            &StubWeldGate::VerifiedDomain {
                net_digest: fixed.report_source().net_digest().map(str::to_owned),
            },
        )
        .expect("normalize fixed LuST junctions");
        let bindings = RequestBindings::new(&network, &topology);
        let mut staged = 0;
        let mut unbound = Vec::new();
        for (id, row) in &bindings.by_path {
            if row.cont == Some(true) {
                if !matches!(
                    bindings.source_continuation(id),
                    SourceContinuationEvidence::Complete([_])
                ) {
                    unbound.push(id.as_str());
                }
                staged += 1;
            }
        }
        assert_eq!(staged, 1_855);
        unbound.sort_unstable();
        assert!(
            unbound.is_empty(),
            "{} unbound fixed LuST continuations: {:?}",
            unbound.len(),
            &unbound[..unbound.len().min(20)]
        );

        let assert_stage = |junction: &str,
                            index,
                            preceding: &str,
                            helper: &str,
                            approach: &[usize],
                            occupied: &[(usize, &str)]| {
            let (id, _) = bindings
                .by_path
                .iter()
                .find(|(_, row)| row.junction_id == junction && row.index == index)
                .unwrap();
            let SourceContinuationEvidence::Complete([stage]) = bindings.source_continuation(id)
            else {
                panic!(
                    "missing interior stage for {junction}/{index}: {:?}",
                    bindings.source_continuation(id)
                );
            };
            assert_eq!(stage.preceding_lane_id, preceding);
            assert_eq!(stage.junction_id, helper);
            assert_eq!(stage.continuation_lane_id, helper);

            let request_index = |id: &str| {
                let row = bindings.binding(id).unwrap();
                assert_eq!(row.junction_id, junction);
                row.index
            };
            let mut actual_approach: Vec<_> = stage
                .approach_path_ids
                .iter()
                .map(|id| request_index(id))
                .collect();
            actual_approach.sort_unstable();
            assert_eq!(actual_approach, approach);
            let mut actual_occupied: Vec<_> = stage
                .occupied_lanes
                .iter()
                .map(|lane| (request_index(&lane.path_id), lane.lane_id.as_str()))
                .collect();
            actual_occupied.sort_unstable();
            assert_eq!(actual_occupied, occupied);
        };
        assert_stage(
            "sumo:-158",
            3,
            "sumo::-158_3_0",
            "sumo::-158_8_0",
            &[5, 6, 7],
            &[
                (5, "sumo::-158_5_0"),
                (6, "sumo::-158_5_1"),
                (7, "sumo::-158_5_2"),
            ],
        );
        assert_stage(
            "sumo:-5540",
            1,
            "sumo::-5540_1_0",
            "sumo::-5540_3_0",
            &[2],
            &[(2, "sumo::-5540_2_0")],
        );
        assert_stage(
            "sumo:-16142",
            5,
            "sumo::-16142_5_0",
            "sumo::-16142_11_0",
            &[0, 1, 2, 3],
            &[
                (0, "sumo::-16142_0_0"),
                (1, "sumo::-16142_1_0"),
                (2, "sumo::-16142_1_1"),
                (3, "sumo::-16142_1_2"),
                (7, "sumo::-16142_7_0"),
                (8, "sumo::-16142_7_1"),
                (9, "sumo::-16142_7_2"),
                (10, "sumo::-16142_10_0"),
            ],
        );
        assert_stage(
            "sumo:-5704",
            7,
            "sumo::-5704_7_0",
            "sumo::-5704_11_0",
            &[1, 2, 3],
            &[
                (1, "sumo::-5704_1_0"),
                (2, "sumo::-5704_1_1"),
                (3, "sumo::-5704_1_2"),
                (9, "sumo::-5704_9_0"),
                (10, "sumo::-5704_9_1"),
            ],
        );
        assert_stage(
            "sumo:-10130",
            12,
            "sumo::-10130_12_0",
            "sumo::-10130_18_0",
            &[0, 1, 2, 3],
            &[
                (0, "sumo::-10130_0_0"),
                (1, "sumo::-10130_1_0"),
                (2, "sumo::-10130_1_1"),
                (3, "sumo::-10130_1_2"),
                (6, "sumo::-10130_6_0"),
                (7, "sumo::-10130_17_0"),
                (14, "sumo::-10130_14_0"),
                (15, "sumo::-10130_19_0"),
            ],
        );
        assert_stage(
            "sumo:-10130",
            7,
            "sumo::-10130_7_0",
            "sumo::-10130_17_0",
            &[13, 14],
            &[
                (1, "sumo::-10130_1_0"),
                (2, "sumo::-10130_1_1"),
                (3, "sumo::-10130_1_2"),
                (4, "sumo::-10130_16_0"),
                (4, "sumo::-10130_4_0"),
                (9, "sumo::-10130_9_0"),
                (10, "sumo::-10130_9_1"),
                (11, "sumo::-10130_9_2"),
                (12, "sumo::-10130_12_0"),
                (12, "sumo::-10130_18_0"),
                (13, "sumo::-10130_13_0"),
                (14, "sumo::-10130_14_0"),
            ],
        );
    }
}
