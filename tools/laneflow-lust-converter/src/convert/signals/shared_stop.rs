use super::*;
use crate::{
    convert::{
        junction::{StubWeldGate, normalize_junctions},
        profiles::VehicleProfiles,
        routes::compiled::{checked_revision, edge_ordinal},
        topology::{TopologyConvertOptions, convert_static_from_inputs},
    },
    output::{geom::ReportSource, report::build_static_report},
    sumo::{parse_sumo_network_xml, parse_tll_static_xml},
};
use laneflow_static_contract::{EntityKind, ManeuverGateOrdinal};
use serde_json::json;

const NET: &str = include_str!("../../../tests/fixtures/minimal/t-junction.net.xml");
const TLL: &str = include_str!("../../../tests/fixtures/minimal/t-junction.tll.xml");
const PROFILES: &str = include_str!("../../../tests/fixtures/minimal/vtypes.add.xml");

fn mixed_net() -> String {
    NET.replace(
        r#"tl="J" linkIndex="0" dir="s" state="o""#,
        r#"dir="s" state="m""#,
    )
}

#[test]
fn shared_stop_preserves_source_signals_in_lfca_and_report() {
    let xml = mixed_net();
    let network = parse_sumo_network_xml(&xml).unwrap();
    let artifacts = convert_static_from_inputs(
        &xml,
        TLL,
        &VehicleProfiles::explicit_xml(PROFILES).unwrap(),
        ["<routes/>"; 3],
        &TopologyConvertOptions::default(),
        ReportSource::unverified_unknown(),
    )
    .unwrap();
    let revision = checked_revision(&artifacts.topology.network_lfca).unwrap();
    let identity = revision.identity();
    let traffic = revision.traffic();
    let signals = traffic.relations();
    assert_eq!(identity.entity_count(EntityKind::ManeuverGate), 2);
    assert_eq!(identity.entity_count(EntityKind::StopLine), 1);
    assert_eq!(identity.entity_count(EntityKind::SignalGroup), 1);
    let entry = edge_ordinal(&revision, "sumo:west_0").unwrap();
    let through = edge_ordinal(&revision, "sumo::J_0_0").unwrap();
    let turn = edge_ordinal(&revision, "sumo::J_1_0").unwrap();
    let mut seen = Vec::new();
    for i in 0..2 {
        let ordinal = ManeuverGateOrdinal::from_raw(i);
        let gate = signals.maneuver_gate(ordinal).unwrap();
        let stop = signals.stop_line(gate.stop_line()).unwrap();
        let path = traffic.maneuvers().maneuver_path(gate.path()).unwrap();
        assert_eq!(gate.transition_index(), 0);
        assert_eq!(stop.edge(), entry);
        assert_eq!(stop.gates().len(), 2);
        assert!(stop.gates().contains(&ordinal));
        assert_eq!(path.edges()[0], entry);
        seen.push(path.edges()[1]);
        if path.edges()[1] == turn {
            let group = signals.signal_group(gate.signal_group().unwrap()).unwrap();
            assert_eq!(group.gates(), &[ordinal]);
        } else {
            assert_eq!(path.edges()[1], through);
            assert_eq!(gate.signal_group(), None);
        }
    }
    assert!(seen.contains(&through) && seen.contains(&turn));
    let bytes = build_static_report(&artifacts, &network, b"", 0, false).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(report["normalization"]["maneuverGateCount"], 2);
    assert_eq!(report["normalization"]["signalUncontrolledGateCount"], 1);
    assert_eq!(
        report["health"]["signalUncontrolledPaths"],
        json!(["sumo:J:west_0-to-east_0::J_0_0"])
    );
    assert_eq!(
        report["health"]["unclaimedSignalArms"][0]["missingLinkIndices"],
        json!([0])
    );
    assert_eq!(
        report["warningBoundaries"]["uncontrolledGateRightOfWayNotImported"],
        true
    );
}

#[test]
fn shared_stop_requires_the_exact_source_lane_and_normalized_path() {
    let mut network = parse_sumo_network_xml(&mixed_net()).unwrap();
    let tll = parse_tll_static_xml(TLL).unwrap();
    let mut paths = normalize_junctions(&network, &StubWeldGate::Unrestricted)
        .unwrap()
        .path_by_connection;
    let through = ("west".to_owned(), 0, "east".to_owned(), 0);
    let expected = convert_signals(&network, &tll, &paths).unwrap();
    network.connections.reverse();
    let permuted = convert_signals(&network, &tll, &paths).unwrap();
    assert_eq!(
        serde_json::to_value(permuted.signals).unwrap(),
        serde_json::to_value(expected.signals).unwrap()
    );
    assert_eq!(permuted.phase_authority, expected.phase_authority);
    paths.remove(&through).unwrap();
    let error = convert_signals(&network, &tll, &paths).unwrap_err();
    assert_eq!(
        error.model_fault().map(|(fault, _)| fault),
        Some(crate::ModelFault::StopLineConnectionWithoutManeuver),
        "{error}"
    );

    let mut neighbor = network.lane("west_0").unwrap().clone();
    neighbor.id = "neighbor".into();
    neighbor.index = 1;
    network.lanes.push(neighbor);
    network
        .connections
        .iter_mut()
        .find(|c| c.from_edge_id == "west" && c.to_edge_id == "east")
        .unwrap()
        .from_lane = 1;
    let paths = normalize_junctions(&network, &StubWeldGate::Unrestricted)
        .unwrap()
        .path_by_connection;
    let signals = convert_signals(&network, &tll, &paths).unwrap().signals;
    assert_eq!(signals.stop_lines.len(), 1);
    assert_eq!(signals.maneuver_gates.len(), 1);
    assert!(
        signals.maneuver_gates[0]
            .signal_control
            .group_id()
            .is_some()
    );
}

#[test]
fn phase_green_authority_stays_with_normalized_maneuvers() {
    use SignalGreenAuthority::{Permissive, Protected};

    let network = parse_sumo_network_xml(NET).unwrap();
    let programs = parse_tll_static_xml(&TLL.replace(r#"state="Gr""#, r#"state="Gg""#)).unwrap();
    let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted).unwrap();
    let converted = convert_signals(&network, &programs, &topology.path_by_connection).unwrap();
    assert_eq!(converted.phase_authority.len(), 2);
    let controlled = |link_index| {
        converted
            .phase_authority
            .iter()
            .find(|arm| arm.link_index == link_index)
            .expect("source link has a normalized arm")
    };
    let through = controlled(0);
    let turn = controlled(1);
    assert_eq!(turn.controller_id, "J");
    assert_eq!(turn.maneuver_path_id, "sumo:J:west_0-to-south_0::J_1_0");
    assert_ne!(through.signal_group_id, turn.signal_group_id);
    assert_eq!(
        through.phase_green_authority,
        [Some(Protected), None, None, None]
    );
    assert_eq!(
        turn.phase_green_authority,
        [Some(Permissive), None, Some(Protected), None]
    );

    let controller = &converted.signals.controllers[0];
    let turn_aspects: Vec<_> = controller
        .phases
        .iter()
        .map(|phase| {
            phase
                .states
                .iter()
                .find(|state| state.group_id == turn.signal_group_id)
                .expect("turn group in every phase")
                .aspect
        })
        .collect();
    assert_eq!(turn_aspects, ["green", "red", "green", "yellow"]);
}
